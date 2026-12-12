#[test]
fn run_history_is_bounded_and_does_not_guess_legacy_results() {
    use crate::completion::RunStatus;
    let mut old = serde_json::to_value(due_test_job("old")).unwrap();
    old.as_object_mut().unwrap().remove("runs");
    old["run_count"] = serde_json::json!(17);
    let mut job: CronJob = serde_json::from_value(old).unwrap();
    assert!(job.runs.is_empty());

    for index in 0..21 {
        let result = if index == 20 {
            Err(CronError::Agent(hermes_core::AgentError::Interrupted {
                message: None,
            }))
        } else {
            Ok(AgentResult {
                interrupted: index == 19,
                ..AgentResult::default()
            })
        };
        job.record_run(CronRun::finished(&format!("id-{index}"), &result));
    }
    assert_eq!(job.runs.len(), 20);
    assert_eq!(job.runs[0].cron_execution_id, "id-20");
    assert_eq!(job.runs[19].cron_execution_id, "id-1");
    assert_eq!(job.runs[0].execution_outcome.status, RunStatus::Cancelled);
    assert_eq!(job.runs[1].execution_outcome.status, RunStatus::Cancelled);
}

#[tokio::test]
async fn run_history_keeps_each_execution_outcome_across_restarts() {
    for sqlite in [false, true] {
        let dir = tempdir().unwrap();
        let store = || -> Arc<dyn JobPersistence> {
            if sqlite {
                Arc::new(crate::persistence::SqliteJobPersistence::with_path(
                    dir.path().join("history.db"),
                ))
            } else {
                Arc::new(FileJobPersistence::with_dir(dir.path().to_owned()))
            }
        };
        let failure = Arc::new(BlockingTestExecutor::default());
        failure.release.close();
        let failed = CronScheduler::new_with_executor(store(), failure.clone());
        let id = failed
            .create_job(due_test_job("private prompt"))
            .await
            .unwrap();
        let before = failed.get_job(&id).await.unwrap();
        assert!(matches!(
            failed.run_job(&id).await,
            Err(CronError::Scheduler(_))
        ));
        let after = failed.get_job(&id).await.unwrap();
        assert_eq!(after.last_run, before.last_run);
        assert_eq!(after.status, before.status);
        assert_eq!(after.next_run, before.next_run);
        assert_eq!(after.run_count, before.run_count);
        assert!(failed.update_job(&id, before).await.is_err());

        let delivery = Arc::new(BlockingTestExecutor {
            fail_delivery: true,
            ..Default::default()
        });
        delivery.release.add_permits(1);
        let undelivered = CronScheduler::new_with_executor(store(), delivery.clone());
        assert!(matches!(
            undelivered.run_job(&id).await,
            Err(CronError::Delivery(_))
        ));
        let executor = Arc::new(BlockingTestExecutor::default());
        executor.release.add_permits(1);
        let success = CronScheduler::new_with_executor(store(), executor.clone());
        success.run_job(&id).await.unwrap();
        let mut job = store().load_jobs().await.unwrap().pop().unwrap();
        let doc = serde_json::to_value(&job).unwrap();
        let runs = doc["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 3);
        let expected = [
            serde_json::json!({"status":"completed"}),
            serde_json::json!({"status":"completed","delivery_outcome":"failed"}),
            serde_json::json!({"status":"failed"}),
        ];
        let mut ids = std::collections::HashSet::new();
        for ((row, outcome), runner) in runs.iter().zip(expected).zip([executor, delivery, failure])
        {
            let run_id = row["cron_execution_id"].as_str().unwrap();
            assert_eq!(run_id, runner.last_id.lock().unwrap().as_str());
            assert!(run_id.starts_with("manual-") && ids.insert(run_id));
            assert!(row["finished_at"].is_string());
            assert_eq!(row["execution_outcome"], outcome);
            assert_eq!(row.as_object().unwrap().len(), 3);
        }
        // Edits cannot clear the history, and a recreated job cannot inherit it.
        job.runs.clear();
        job.prompt = "edited".into();
        success.update_job(&id, job).await.unwrap();
        let edited = success.get_job(&id).await.unwrap();
        assert_eq!(serde_json::to_value(&edited.runs).unwrap(), doc["runs"]);
        let mut bounded = edited.clone();
        for index in 0..21 {
            bounded.record_run(CronRun::finished(
                &format!("id-{index}"),
                &Ok(AgentResult::default()),
            ));
        }
        store().save_job(&bounded).await.unwrap();
        let reloaded = store().load_jobs().await.unwrap().pop().unwrap();
        assert_eq!(reloaded.runs.len(), 20);
        assert_eq!(reloaded.runs, bounded.runs);
        success.remove_job(&id).await.unwrap();
        success.create_job(edited).await.unwrap();
        assert!(success.get_job(&id).await.unwrap().runs.is_empty());
    }
}

#[tokio::test]
async fn run_history_preserves_the_original_error_on_a_failed_save() {
    for (fail_delivery, coordinated) in [(true, true), (false, true), (true, false), (false, false)] {
        let dir = tempdir().unwrap();
        let store = Arc::new(ToggleFailSavePersistence {
            inner: FileJobPersistence::with_dir(dir.path().to_owned()),
            coordinated,
            fail_save: std::sync::atomic::AtomicBool::new(false),
        });
        let executor = Arc::new(BlockingTestExecutor {
            fail_delivery,
            ..Default::default()
        });
        let scheduler = CronScheduler::new_with_executor(store.clone(), executor.clone());
        let id = scheduler.create_job(due_test_job("report")).await.unwrap();
        store.fail_save.store(true, Ordering::SeqCst);
        if fail_delivery {
            executor.release.add_permits(1);
            assert!(matches!(
                scheduler.run_job(&id).await,
                Err(CronError::Delivery(msg)) if msg == "fixture delivery failed"
            ));
        } else {
            executor.release.close();
            assert!(matches!(
                scheduler.run_job(&id).await,
                Err(CronError::Scheduler(msg)) if msg.starts_with("test semaphore closed:")
            ));
        }
        assert_eq!(executor.started.load(Ordering::SeqCst), 1);
        assert!(scheduler.get_job(&id).await.unwrap().runs.is_empty());
        assert!(store.load_jobs().await.unwrap()[0].runs.is_empty());
    }
}

#[tokio::test]
async fn run_history_cannot_cross_job_recreation_while_a_manual_run_finishes() {
    let executor = Arc::new(BlockingTestExecutor::default());
    let (scheduler, dir) = make_executor_scheduler(executor.clone());
    let peer = CronScheduler::new_with_executor(
        Arc::new(FileJobPersistence::with_dir(dir.path().to_owned())),
        executor.clone(),
    );
    let job = due_test_job("first");
    let id = scheduler.create_job(job.clone()).await.unwrap();
    let active = scheduler.clone();
    let run_id = id.clone();
    let task = tokio::spawn(async move { active.run_job(&run_id).await });
    wait_for_count(&executor.started, 1).await;
    peer.remove_job(&id).await.unwrap();
    assert!(matches!(
        peer.create_job(job.clone()).await,
        Err(CronError::JobAlreadyExists(_))
    ));
    executor.release.add_permits(1);
    task.await.unwrap().unwrap();
    assert!(peer.get_job(&id).await.is_none());
    peer.create_job(job).await.unwrap();
    assert!(peer.get_job(&id).await.unwrap().runs.is_empty());
}
