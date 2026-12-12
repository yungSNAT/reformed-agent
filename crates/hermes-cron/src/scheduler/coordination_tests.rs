async fn wait_for_idle(scheduler: &CronScheduler, id: &str) {
    tokio::time::timeout(StdDuration::from_secs(5), async {
        while scheduler.running_job_ids.lock().unwrap().contains(id) {
            sleep(StdDuration::from_millis(5)).await;
        }
    })
    .await
    .expect("job completion");
}

#[tokio::test]
async fn two_schedulers_observe_pauses_removals_edits_and_one_shot_completion() {
    for sqlite in [false, true] {
        let dir = tempdir().unwrap();
        let store = || -> Arc<dyn JobPersistence> {
            if sqlite {
                Arc::new(crate::persistence::SqliteJobPersistence::with_path(
                    dir.path().join("scheduled.db"),
                ))
            } else {
                Arc::new(FileJobPersistence::with_dir(dir.path().to_owned()))
            }
        };
        let executor = Arc::new(BlockingTestExecutor::default());
        let a = CronScheduler::new_with_executor(store(), executor.clone());
        let b = CronScheduler::new_with_executor(store(), executor.clone());
        let mut one = due_test_job("the long road to Zihuatanejo");
        one.repeat = Some(1);
        let id = one.id.clone();
        let (first, second) = tokio::join!(a.create_job(one.clone()), b.create_job(one.clone()));
        assert!(matches!(
            (&first, &second),
            (Ok(_), Err(CronError::JobAlreadyExists(_)))
                | (Err(CronError::JobAlreadyExists(_)), Ok(_))
        ));
        a.load_persisted_jobs().await.unwrap();
        let mut stale = a.get_job(&id).await.unwrap();
        b.pause_job(&id).await.unwrap();
        stale.prompt = "stale edit".into();
        assert!(matches!(
            a.update_job(&id, stale).await,
            Err(CronError::InvalidJob(_))
        ));
        assert_eq!(a.tick_due_jobs().await, 0);
        b.remove_job(&id).await.unwrap();
        assert_eq!(a.tick_due_jobs().await, 0);
        assert!(a.get_job(&id).await.is_none());
        a.create_job(one.clone()).await.unwrap();
        let (x, y) = tokio::join!(a.tick_due_jobs(), b.tick_due_jobs());
        assert_eq!(x + y, 1);
        wait_for_count(&executor.started, 1).await;
        assert!(b.run_job(&id).await.is_err());
        assert_eq!(b.tick_due_jobs().await, 0);
        b.pause_job(&id).await.unwrap();
        executor.release.add_permits(1);
        wait_for_idle(&a, &id).await;
        wait_for_idle(&b, &id).await;
        assert_eq!(a.get_job(&id).await.unwrap().status, JobStatus::Completed);
        assert!(matches!(
            b.run_job(&id).await,
            Err(CronError::JobCompleted(_))
        ));
        assert_eq!(b.tick_due_jobs().await, 0);
        assert_eq!(executor.started.load(Ordering::SeqCst), 1);

        let id = a.create_job(due_test_job("will be removed")).await.unwrap();
        assert_eq!(a.tick_due_jobs().await, 1);
        wait_for_count(&executor.started, 2).await;
        b.remove_job(&id).await.unwrap();
        executor.release.add_permits(1);
        wait_for_idle(&a, &id).await;
        assert!(b.get_job(&id).await.is_none());

        let id = a.create_job(due_test_job("before")).await.unwrap();
        assert_eq!(a.tick_due_jobs().await, 1);
        wait_for_count(&executor.started, 3).await;
        let mut edited = b.get_job(&id).await.unwrap();
        let old = edited.next_run;
        edited.schedule = "30 * * * *".into();
        edited.prompt = "after".into();
        b.update_job(&id, edited).await.unwrap();
        let next = b.get_job(&id).await.unwrap().next_run;
        assert_ne!(old, next);
        b.pause_job(&id).await.unwrap();
        executor.release.add_permits(1);
        wait_for_idle(&a, &id).await;
        let saved = b.get_job(&id).await.unwrap();
        assert_eq!(
            (saved.status, saved.next_run, saved.run_count),
            (JobStatus::Paused, next, 1)
        );
        assert_eq!(saved.prompt, "after");
        assert!(saved.scheduled_claim.is_none());
    }
}

#[tokio::test]
async fn cancelled_manual_run_releases_lease_and_recovery_advances_only_a_failed_job() {
    let executor = Arc::new(BlockingTestExecutor::default());
    let (sched, _dir) = make_executor_scheduler(executor.clone());
    let mut failed = due_test_job("recover");
    failed.mark_failed();
    let id = sched.create_job(failed).await.unwrap();
    {
        let pending = sched.run_job(&id);
        tokio::pin!(pending);
        tokio::select! {
            r=&mut pending=>panic!("run unexpectedly returned {r:?}"),
            s=executor.started_signal.acquire()=>s.unwrap().forget(),
        }
    }
    assert!(matches!(
        sched.run_job(&id).await,
        Err(CronError::Scheduler(_))
    ));
    executor.release.add_permits(1);
    wait_for_idle(&sched, &id).await;
    let future = sched.get_job(&id).await.unwrap().next_run;
    executor.release.add_permits(1);
    sched.run_job(&id).await.unwrap();
    let active = sched.get_job(&id).await.unwrap();
    assert_eq!(active.next_run, future);
    assert_eq!(active.status, JobStatus::Active);
    assert!(active.next_run.unwrap() > Timestamp::now());
    assert_eq!(sched.tick_due_jobs().await, 0);
    assert_eq!(active.run_count, 0);
}

#[tokio::test]
async fn cancelling_a_manual_waiter_during_persistence_keeps_the_run_reserved() {
    let dir = tempdir().unwrap();
    let persistence = Arc::new(GatedCompletionPersistence {
        file: FileJobPersistence::with_dir(dir.path().to_path_buf()),
        gate_all_saves: std::sync::atomic::AtomicBool::new(false),
        saving: Notify::new(),
        release_save: Notify::new(),
    });
    let executor = Arc::new(BlockingTestExecutor::default());
    executor.release.add_permits(1);
    let scheduler = CronScheduler::new_with_executor(persistence.clone(), executor);
    let id = scheduler
        .create_job(due_test_job("finish saving"))
        .await
        .unwrap();
    {
        tokio::select! {
            result = scheduler.run_job(&id) => panic!("unexpected {result:?}"),
            _ = persistence.saving.notified() => (),
        }
    }
    assert!(scheduler.running_job_ids.lock().unwrap().contains(&id));
    persistence.release_save.notify_one();
    wait_for_idle(&scheduler, &id).await;
    assert!(scheduler.get_job(&id).await.unwrap().last_run.is_some());
    assert!(persistence.load_jobs().await.unwrap()[0].last_run.is_some());
}

#[tokio::test]
async fn lease_rejects_invalid_or_already_running_jobs_and_releases_on_error() {
    let (scheduler, _dir) = make_executor_scheduler(Arc::default());
    let store = scheduler.persistence.as_ref();
    let running = &scheduler.running_job_ids;
    scheduler.load_persisted_jobs().await.unwrap();
    assert!(matches!(
        RunLease::claim(running, store, "../outside").await,
        Err(CronError::InvalidJob(_))
    ));
    let mut job = due_test_job("missing date");
    running.lock().unwrap().insert(job.id.clone());
    assert!(RunLease::claim(running, store, &job.id).await.unwrap().is_none());
    running.lock().unwrap().clear();
    job.next_run = None;
    assert!(matches!(
        RunLease::scheduled(running, store, &mut job).await,
        Err(CronError::InvalidJob(_))
    ));
    assert!(running.lock().unwrap().is_empty());
    assert!(RunLease::claim(running, store, &job.id).await.unwrap().is_some());
}

#[tokio::test]
async fn a_storage_error_never_dispatches_a_job_or_overwrites_a_lost_claim() {
    let exec = Arc::new(BlockingTestExecutor::default());
    let (scheduler, _dir) = make_executor_scheduler(exec.clone());
    let id = scheduler.create_job(due_test_job("lease")).await.unwrap();
    let locks = scheduler.persistence.coordination_dir().unwrap();
    let job_lock = locks.join(format!("job-{id}.lock"));
    std::fs::remove_file(&job_lock).unwrap();
    std::fs::create_dir(&job_lock).unwrap();
    assert_eq!(scheduler.tick_due_jobs().await, 0);
    std::fs::remove_dir(&job_lock).unwrap();
    assert_eq!(scheduler.tick_due_jobs().await, 1);
    wait_for_count(&exec.started, 1).await;

    let store_lock = locks.join("store.lock");
    std::fs::remove_file(&store_lock).unwrap();
    std::fs::create_dir(&store_lock).unwrap();
    assert_eq!(scheduler.tick_due_jobs().await, 0);
    exec.release.add_permits(1);
    wait_for_idle(&scheduler, &id).await;
    std::fs::remove_dir(&store_lock).unwrap();
    assert!(scheduler.get_job(&id).await.unwrap().scheduled_claim.is_some());
    assert_eq!(scheduler.tick_due_jobs().await, 0);
    assert_eq!(scheduler.get_job(&id).await.unwrap().status, JobStatus::Failed);
    assert_eq!(exec.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn completion_respects_a_new_schedule_or_replacement() {
    let exec = Arc::new(BlockingTestExecutor::default());
    let (scheduler, _dir) = make_executor_scheduler(exec.clone());
    let id = scheduler.create_job(due_test_job("before")).await.unwrap();
    assert_eq!(scheduler.tick_due_jobs().await, 1);
    wait_for_count(&exec.started, 1).await;
    let mut edited = scheduler.get_job(&id).await.unwrap();
    edited.schedule = "0 4 * * *".into();
    scheduler.update_job(&id, edited).await.unwrap();
    let edited = scheduler.get_job(&id).await.unwrap();
    exec.release.add_permits(1);
    wait_for_idle(&scheduler, &id).await;
    let saved = scheduler.get_job(&id).await.unwrap();
    assert_eq!(saved.next_run, edited.next_run);
    assert_eq!(saved.run_count, 1);

    exec.release.try_acquire().unwrap().forget();
    let id = scheduler.create_job(due_test_job("old")).await.unwrap();
    assert_eq!(scheduler.tick_due_jobs().await, 1);
    wait_for_count(&exec.started, 2).await;
    let mut replacement = due_test_job("replacement");
    replacement.id = id.clone();
    scheduler.persistence.save_job(&replacement).await.unwrap();
    exec.release.add_permits(1);
    wait_for_idle(&scheduler, &id).await;
    let saved = scheduler.get_job(&id).await.unwrap();
    assert_eq!(saved.prompt, "replacement");
    assert_eq!(saved.run_count, 0);
}

#[tokio::test]
async fn a_successful_manual_retry_completes_a_schedule_with_no_future_occurrences() {
    let exec = Arc::new(BlockingTestExecutor::default());
    let (scheduler, _dir) = make_executor_scheduler(exec.clone());
    let mut job = due_test_job("expired");
    job.schedule = "0 0 0 1 1 * 2001".into();
    job.mark_failed();
    scheduler.persistence.save_job(&job).await.unwrap();
    exec.release.add_permits(1);
    scheduler.run_job(&job.id).await.unwrap();
    let saved = scheduler.get_job(&job.id).await.unwrap();
    assert_eq!(saved.status, JobStatus::Completed);
    assert_eq!(saved.next_run, None);
}

#[tokio::test]
async fn interrupted_scheduled_claim_never_replays_automatically() {
    let executor = Arc::new(BlockingTestExecutor::default());
    let (scheduler, _dir) = make_executor_scheduler(executor.clone());
    let mut job = due_test_job("crash before completion");
    job.scheduled_claim = job.next_run;
    scheduler.persistence.save_job(&job).await.unwrap();
    assert_eq!(scheduler.tick_due_jobs().await, 0);
    assert_eq!(
        scheduler.get_job(&job.id).await.unwrap().status,
        JobStatus::Failed
    );
    assert_eq!(executor.started.load(Ordering::SeqCst), 0);
    let mut rescheduled = due_test_job("separate occurrence");
    rescheduled.scheduled_claim =
        Some(rescheduled.next_run.unwrap() - SignedDuration::from_secs(60));
    scheduler.persistence.save_job(&rescheduled).await.unwrap();
    executor.release.add_permits(1);
    assert_eq!(scheduler.tick_due_jobs().await, 1);
    wait_for_idle(&scheduler, &rescheduled.id).await;
    assert_eq!(
        scheduler.get_job(&rescheduled.id).await.unwrap().run_count,
        1
    );
}

#[tokio::test]
async fn catalogue_never_hides_jobs_or_gets_pruned() {
    for legacy in [false, true] {
        let dir = tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let store = FileJobPersistence::with_dir(root.clone());
        let catalog = if legacy {
            crate::SuggestionStore::with_path(root.join("suggestions.json"))
        } else {
            crate::SuggestionStore::for_cron_dir(root.clone())
        };
        let records = catalog.seed_catalog_suggestions().unwrap();
        assert!(!records.is_empty());
        let job = due_test_job("saved");
        store.save_job(&job).await.unwrap();
        assert_eq!(store.load_jobs().await.unwrap(), [job]);
        store.save_jobs(&[]).await.unwrap();
        assert_eq!(
            crate::SuggestionStore::for_cron_dir(root.clone())
                .load_suggestions()
                .unwrap()
                .len(),
            records.len()
        );
        assert!(store.delete_job("suggestions").await.is_err());
        std::fs::write(root.join("malformed.json"), b"{").unwrap();
        assert!(store.load_jobs().await.is_err());
    }
}
