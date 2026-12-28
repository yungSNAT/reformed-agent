// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

    /// A background task reaches its child on standard input, never on the
    /// command line, which other local users can read while the child runs.
    #[cfg(unix)]
    #[tokio::test]
    async fn background_child_gets_its_task_on_stdin_not_argv() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempdir().expect("tempdir");
        let args_file = tmp.path().join("args");
        let stdin_file = tmp.path().join("stdin");
        let exe = tmp.path().join("child.sh");
        std::fs::write(
            &exe,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\ncat > '{}'\n",
                args_file.display(),
                stdin_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Far larger than a pipe buffer, so the child must read whilst the
        // parent writes.
        let task = format!(
            "review canary 7f3a: {}",
            "the conversation so far ".repeat(50_000)
        );
        let child = spawn_background_child(&exe, &task, None).expect("spawn");
        let output = child.wait_with_output().await.expect("wait");
        assert!(output.status.success(), "{output:?}");

        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(!args.contains("canary"), "task on the command line: {args}");
        assert_eq!(std::fs::read_to_string(&stdin_file).unwrap(), task);
    }

    /// Job files hold the task and its output, so the folder is the owner's
    /// alone, including one an older version created open to others.
    #[cfg(unix)]
    #[tokio::test]
    async fn background_jobs_folder_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let jobs = tmp.path().join("background_jobs");
        std::fs::create_dir(&jobs).unwrap();
        std::fs::set_permissions(&jobs, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(background_jobs_dir().unwrap(), jobs);
        let mode = std::fs::metadata(&jobs).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "background_jobs mode {mode:o}");
    }

    /// Startup recovery narrows a jobs folder an older version created open,
    /// before reading the jobs it holds, without a new job being queued.
    #[cfg(unix)]
    #[tokio::test]
    async fn recovering_jobs_makes_an_open_jobs_folder_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let jobs = tmp.path().join("background_jobs");
        std::fs::create_dir(&jobs).unwrap();
        std::fs::write(
            jobs.join("bg_old.json"),
            r#"{"status":"completed","task":"an old task"}"#,
        )
        .unwrap();
        std::fs::set_permissions(&jobs, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(recover_queued_background_jobs(8).unwrap(), 0);
        let mode = std::fs::metadata(&jobs).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "background_jobs mode {mode:o}");
    }

    #[tokio::test]
    async fn background_recovery_records_incomplete_worker_binding_as_failed() {
        if !crate::isolated_test_profile::enter(
            "commands::tests::background_recovery_records_incomplete_worker_binding_as_failed",
        ) {
            return;
        }
        let jobs = background_jobs_dir().unwrap();
        let status = jobs.join("fixture-review.json");
        std::fs::write(
            &status,
            r#"{"id":"fixture-review","status":"queued","attempts":0,"task":"Review fixture formatting","kanban":{"board":"review"}}"#,
        )
        .unwrap();

        assert_eq!(recover_queued_background_jobs(1).unwrap(), 1);
        let failed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let saved = read_json_map(&status);
                if saved.get("status").and_then(serde_json::Value::as_str) == Some("failed") {
                    break saved;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("recovery records a terminal failure");

        assert_eq!(failed["id"], "fixture-review");
        assert_eq!(failed["attempts"], 1);
        assert!(failed["pid"].is_null());
        assert!(failed["finished_at"].is_string());
        assert_eq!(
            failed["error"],
            "spawn failed: kanban job record lacks its board, task or id"
        );
        assert!(!status.with_extension("log").exists());
        assert_eq!(recover_queued_background_jobs(1).unwrap(), 0);
    }

    /// A job that was stopped or cleared stays that way when its process ends.
    #[tokio::test]
    async fn a_finished_child_leaves_a_stopped_or_cleared_job_alone() {
        let tmp = tempdir().expect("tempdir");
        let status = tmp.path().join("job.json");
        let log = tmp.path().join("job.log");
        let mut queued = serde_json::Map::new();
        queued.insert("task".into(), "fixture task".into());
        let finish = |ended: bool| {
            let out = if ended {
                Ok(std::process::Output {
                    status: Default::default(),
                    stdout: b"fixture output".to_vec(),
                    stderr: Vec::new(),
                })
            } else {
                Err(std::io::Error::other("wait failed"))
            };
            finish_background_job_output(&status, &log, &queued, "now", out)
        };

        for ended in [true, false] {
            finish(ended).await;
            assert!(!status.exists(), "a cleared job came back");
            assert!(!log.exists(), "a cleared job left a log");
        }

        let canceled = r#"{"status":"canceled"}"#;
        std::fs::write(&status, canceled).unwrap();
        for ended in [true, false] {
            finish(ended).await;
            assert_eq!(std::fs::read_to_string(&status).unwrap(), canceled);
        }
        let saved_log = std::fs::read_to_string(&log).unwrap();
        assert!(saved_log.contains("fixture output"), "{saved_log}");

        for (ended, expected) in [(true, "completed"), (false, "failed")] {
            std::fs::write(&status, r#"{"status":"running"}"#).unwrap();
            finish(ended).await;
            assert_eq!(read_json_map(&status)["status"], expected);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_started_child_is_recorded_or_ended_when_its_job_was_stopped() {
        let tmp = tempdir().expect("tempdir");
        let status = tmp.path().join("job.json");
        let log = tmp.path().join("job.log");
        let go = tmp.path().join("go");
        let start = || {
            tokio::process::Command::new("sh")
                .args(["-c", "until [ -e \"$1\" ]; do sleep 0.05; done", "sh"])
                .arg(&go)
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        let wait_until = |done: Box<dyn Fn() -> bool>| async move {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while !done() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the fixture job should settle")
        };
        let mut queued = serde_json::Map::new();
        queued.insert("status".into(), "running".into());

        let canceled = r#"{"status":"canceled"}"#;
        std::fs::write(&status, canceled).unwrap();
        let child = start();
        let pid = child.id().unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            run_background_child(child, &status, &log, &queued, "now"),
        )
        .await
        .expect("a job that was stopped should not wait for its child");
        wait_until(Box::new(move || !process_running(pid))).await;
        assert_eq!(std::fs::read_to_string(&status).unwrap(), canceled);
        assert!(!log.exists());

        write_json_map(&status, &queued).unwrap();
        let child = start();
        let pid = child.id().unwrap();
        let recorded = status.clone();
        tokio::join!(
            run_background_child(child, &status, &log, &queued, "now"),
            async {
                wait_until(Box::new(move || {
                    read_json_map(&recorded).get("pid") == Some(&pid.into())
                }))
                .await;
                std::fs::write(&go, "").unwrap();
            }
        );
        let saved = read_json_map(&status);
        assert_eq!(saved["status"], "completed");
        assert!(saved["pid"].is_null());
    }

    #[tokio::test]
    async fn a_job_that_cannot_be_stopped_keeps_its_record() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let jobs = background_jobs_dir().unwrap();
        let running = r#"{"id":"stuck","status":"running","pid":4242}"#;
        let stuck = jobs.join("stuck.json");
        std::fs::write(&stuck, running).unwrap();
        std::fs::write(jobs.join("done.json"), r#"{"status":"completed"}"#).unwrap();
        let denied = |pid: u32| {
            assert_eq!(pid, 4242);
            Err(std::io::Error::other("denied"))
        };

        assert_eq!(
            terminate_background_job_with("stuck", |_| true, denied).unwrap(),
            "Could not stop background job stuck: denied\nIt is still running as process 4242. Try again, or end that process yourself."
        );
        assert_eq!(std::fs::read_to_string(&stuck).unwrap(), running);
        assert_eq!(
            clear_background_jobs(|_| true, denied),
            "Cleared 1 queued/background status file(s).\nKept 1 running job(s) that could not be stopped. Use `/background list` to find them and `/background stop <job-id>` to try again."
        );
        assert_eq!(std::fs::read_to_string(&stuck).unwrap(), running);

        assert!(terminate_background_job_with("stuck", |_| true, |_| Ok(()))
            .unwrap()
            .ends_with("Told process 4242 to stop."));
        assert_eq!(read_json_map(&stuck)["status"], "canceled");

        // It ended by itself just before it was told to stop.
        let looks = std::cell::Cell::new(0);
        let running_once = |_: u32| {
            looks.set(looks.get() + 1);
            looks.get() == 1
        };
        std::fs::write(&stuck, running).unwrap();
        assert!(terminate_background_job_with("stuck", running_once, denied)
            .unwrap()
            .ends_with("Pid 4242 was not running."));
        assert_eq!(read_json_map(&stuck)["status"], "canceled");
        looks.set(0);
        std::fs::write(&stuck, running).unwrap();
        assert_eq!(
            clear_background_jobs(running_once, denied),
            "Cleared 1 queued/background status file(s)."
        );
        assert!(!stuck.exists());
        std::fs::write(&stuck, running).unwrap();
        // A process that has ended is not signalled.
        assert_eq!(
            clear_background_jobs(|_| false, denied),
            "Cleared 1 queued/background status file(s)."
        );
        assert!(!stuck.exists());
        std::fs::write(&stuck, running).unwrap();
        assert_eq!(
            clear_background_jobs(|_| true, |_| Ok(())),
            "Cleared 1 queued/background status file(s)."
        );
        assert!(!stuck.exists());
    }

    /// An old record's process ID may now belong to another user's process.
    #[cfg(unix)]
    #[test]
    fn another_users_process_is_not_a_running_job() {
        assert!(process_running(std::process::id()));
        // Root may signal every process, so there is no such process to test.
        if unsafe { libc::geteuid() } != 0 {
            assert!(!process_running(1));
        }
    }

    #[cfg(windows)]
    #[test]
    fn ending_a_job_on_windows_ends_what_it_started_and_spares_other_programs() {
        use std::io::Read;

        assert!(process_running(std::process::id()));
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "ping -n 60 127.0.0.1 & exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // It runs, but it is not a copy of this program.
        assert!(!process_running(child.id()));

        let mut stdout = child.stdout.take().unwrap();
        stdout.read_exact(&mut [0u8; 1]).unwrap();
        terminate_pid(child.id()).unwrap();
        // The pipe closes only once `ping`, which holds it too, has ended.
        let started = std::time::Instant::now();
        stdout.read_to_end(&mut Vec::new()).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        assert!(!child.wait().unwrap().success());
        // `child` is still open, so Windows cannot give its ID to another program.
        assert_eq!(
            terminate_pid(child.id()).unwrap_err().kind(),
            std::io::ErrorKind::Other
        );
    }

    /// The CLI does not start with a jobs folder it cannot make owner-only:
    /// its job files would stay readable by other users while it runs.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_app_refuses_to_start_when_the_jobs_folder_cannot_be_narrowed() {
        // Root may change the mode of `/`, so the failure cannot be staged.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        // A folder owned by another user: its mode cannot be changed.
        std::os::unix::fs::symlink("/", tmp.path().join("background_jobs")).unwrap();
        let config_dir = tmp.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let cli = crate::cli::Cli::try_parse_from([
            "hermes",
            "-C",
            config_dir.to_str().unwrap(),
            "--ignore-user-config",
            "--ignore-rules",
        ])
        .expect("parse cli");

        match App::new(cli).await {
            Ok(_) => panic!("the app started with a jobs folder open to other users"),
            Err(err) => assert!(err.to_string().contains("background_jobs"), "{err}"),
        }
    }

    /// `--query -` takes the query from standard input; any other query, or
    /// none, is left as given, and an empty input is refused.
    #[test]
    fn chat_query_dash_reads_standard_input() {
        let read = |query: Option<&str>, input: &str| {
            read_chat_query(query.map(str::to_string), input.as_bytes())
        };
        assert_eq!(
            read(Some("-"), "  the task\n").unwrap().as_deref(),
            Some("the task")
        );
        assert_eq!(
            read(Some("hello"), "ignored").unwrap().as_deref(),
            Some("hello")
        );
        assert_eq!(read(None, "ignored").unwrap(), None);
        assert!(read(Some("-"), " \n").is_err());
    }

    /// What `background_child_command` does to the 3 binding variables:
    /// `None` is a removal, `Some` a value set for the child.
    fn kanban_env_of(
        kanban: Option<&crate::kanban::KanbanWorkerBinding>,
    ) -> Vec<(String, Option<String>)> {
        let cmd = background_child_command(std::path::Path::new("hermes"), kanban);
        let mut envs: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                let key = key.to_str()?.to_string();
                key.starts_with("HERMES_KANBAN_").then(|| {
                    (key, value.map(|v| v.to_string_lossy().into_owned()))
                })
            })
            .collect();
        envs.sort();
        envs
    }

    #[test]
    fn only_a_kanban_job_child_gets_a_binding() {
        let removed: Vec<(String, Option<String>)> = [
            "HERMES_KANBAN_BOARD",
            "HERMES_KANBAN_RUN_ID",
            "HERMES_KANBAN_TASK",
        ]
        .into_iter()
        .map(|key| (key.to_string(), None))
        .collect();
        // Removed even when this process is itself a bound worker.
        assert_eq!(kanban_env_of(None), removed);
        let binding = crate::kanban::KanbanWorkerBinding {
            board: "main".to_string(),
            task: "K-0001".to_string(),
            run: "bg_1".to_string(),
        };
        assert_eq!(
            kanban_env_of(Some(&binding)),
            vec![
                ("HERMES_KANBAN_BOARD".to_string(), Some("main".to_string())),
                ("HERMES_KANBAN_RUN_ID".to_string(), Some("bg_1".to_string())),
                ("HERMES_KANBAN_TASK".to_string(), Some("K-0001".to_string())),
                (
                    "HERMES_KANBAN_WORKER_SCOPE".to_string(),
                    Some("main/K-0001/bg_1".to_string())
                ),
            ]
        );
    }

    #[test]
    fn a_recovered_job_takes_its_run_from_its_own_id() {
        let status = |value: serde_json::Value| value.as_object().unwrap().clone();
        let bound = kanban_binding_from_status(&status(serde_json::json!({
            "id": "bg_7",
            "kanban": {"board": "main", "task": "K-0002", "run": "bg_other"}
        })))
        .unwrap()
        .unwrap();
        assert_eq!(bound.run, "bg_7");
        assert_eq!(bound.task, "K-0002");
        assert_eq!(
            kanban_binding_from_status(&status(serde_json::json!({"id": "bg_8"}))).unwrap(),
            None
        );
        for broken in [
            serde_json::json!({"id": "bg_9", "kanban": {"task": "K-0002"}}),
            serde_json::json!({"id": "bg_9", "kanban": {"board": "main", "task": " "}}),
            serde_json::json!({"kanban": {"board": "main", "task": "K-0002"}}),
        ] {
            assert!(kanban_binding_from_status(&status(broken)).is_err());
        }
    }
