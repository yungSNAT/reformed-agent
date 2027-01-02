// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// Does what each job's prompt says.
struct PromptedExecutor;

#[async_trait::async_trait]
impl CronJobExecutor for PromptedExecutor {
    async fn run_job(&self, job: &CronJob, _run_id: &str) -> Result<AgentResult, CronError> {
        match job.prompt.as_str() {
            "fail" => Err(CronError::Scheduler("fixture failure".into())),
            "stop" => std::panic::resume_unwind(Box::new("fixture stop")),
            _ => Ok(AgentResult::default()),
        }
    }

    async fn deliver_error(
        &self,
        _job: &CronJob,
        _run_id: &str,
        _error_text: &str,
        _deliver: &crate::job::DeliverConfig,
        _owner: &crate::owner::CronJobOwner,
    ) -> Result<(), CronError> {
        Ok(())
    }
}

#[tokio::test]
async fn run_due_jobs_waits_and_moves_each_job_on() {
    let dir = tempdir().unwrap();
    let provider = Arc::new(RecordingManagedProvider::default());
    let scheduler = CronScheduler::new_with_executor_and_managed_provider(
        Arc::new(FileJobPersistence::with_dir(dir.path().to_path_buf())),
        Arc::new(PromptedExecutor),
        Some(provider.clone()),
    );
    let mut prompts = HashMap::new();
    for prompt in ["once", "again", "fail", "stop"] {
        let mut job = due_test_job(prompt);
        job.schedule = "0 0 1 1 *".into();
        job.repeat = (prompt == "once").then_some(1);
        prompts.insert(scheduler.create_job(job).await.unwrap(), prompt);
    }
    let synced = provider.reconciles.lock().unwrap().len();

    let ran: HashMap<&str, Result<(), String>> = scheduler
        .run_due_jobs()
        .await
        .into_iter()
        .map(|(id, outcome)| (prompts[&id], outcome))
        .collect();

    assert_eq!(ran.len(), 4);
    assert_eq!(ran["once"], Ok(()));
    assert_eq!(ran["again"], Ok(()));
    let failure = |prompt: &str| ran[prompt].clone().unwrap_err();
    assert!(failure("fail").contains("fixture failure"), "{ran:?}");
    assert!(failure("stop").contains("stopped"), "{ran:?}");
    assert_eq!(provider.reconciles.lock().unwrap().len(), synced + 1);

    let now = Timestamp::now();
    for job in scheduler.list_jobs().await {
        let prompt = job.prompt.as_str();
        if prompt == "stop" {
            continue;
        }
        assert_eq!(job.run_count, 1, "{prompt}");
        assert!(!job.is_due(now), "{prompt}");
        assert_eq!(job.status == JobStatus::Completed, prompt == "once");
    }
    // The run that stopped keeps its claim, so it does not start again either.
    assert_eq!(scheduler.run_due_jobs().await, []);
    assert_eq!(provider.reconciles.lock().unwrap().len(), synced + 1);
}
