// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Who may manage which job through the `cronjob` tool.

use tempfile::tempdir;

use super::*;
use crate::cli_support::cron_scheduler_for_data_dir;

#[tokio::test]
async fn backend_enforces_creator_and_owner_on_all_actions() {
    let dir = tempdir().unwrap();
    let scheduler = Arc::new(cron_scheduler_for_data_dir(dir.path().to_owned()));
    let local = crate::CronJobOwner::local_cli(vec!["read_file".into()]);
    let alice = crate::CronJobOwner {
        platform: "telegram".into(),
        chat_id: Some("100".into()),
        user_id: Some("1".into()),
        tool_scope: vec!["read_file".into()],
    };
    let bob = crate::CronJobOwner {
        platform: "telegram".into(),
        chat_id: Some("200".into()),
        user_id: Some("2".into()),
        tool_scope: vec!["read_file".into()],
    };
    let alice_other_user = crate::CronJobOwner {
        platform: "telegram".into(),
        chat_id: Some("100".into()),
        user_id: Some("2".into()),
        tool_scope: vec!["read_file".into()],
    };

    let local_id = scheduler
        .create_job(CronJob::new("0 * * * *", "local").with_owner(local))
        .await
        .unwrap();
    let legacy_id = scheduler
        .create_job(CronJob::new("0 * * * *", "legacy"))
        .await
        .unwrap();
    let alice_id = scheduler
        .create_job(CronJob::new("0 * * * *", "alice").with_owner(alice.clone()))
        .await
        .unwrap();

    // A caller with no ids at all must not match a job that records no creator.
    let nobody = crate::CronJobOwner {
        platform: "telegram".into(),
        chat_id: None,
        user_id: None,
        tool_scope: vec!["read_file".into()],
    };
    let no_creator = "no authorised cron creator";
    for (caller, name) in [
        (None, "unbound"),
        (Some(bob), "another chat"),
        (Some(alice_other_user), "another person in the same chat"),
        (Some(nobody), "no ids"),
    ] {
        let mut backend = ScheduledCronjobBackend::new(scheduler.clone());
        let bound = caller.is_some();
        backend.creator = caller;
        match backend.list().await {
            Ok(listed) => {
                let listed: Value = serde_json::from_str(&listed).unwrap();
                assert!(bound, "{name}");
                assert_eq!(listed["count"], 0, "{name}");
            }
            Err(err) => {
                assert!(!bound, "{name}: {err}");
                assert!(err.to_string().contains(no_creator), "{name}: {err}");
            }
        }
        for target in [&local_id, &alice_id, &legacy_id] {
            let expected = if bound {
                format!("cron job not found: {target}")
            } else {
                no_creator.to_string()
            };
            for result in [
                backend
                    .update(target, None, Some("x"), None, None, None, None, None)
                    .await,
                backend.pause(target).await,
                backend.resume(target).await,
                backend.remove(target).await,
                backend.run(target).await,
            ] {
                let err = result.expect_err(name).to_string();
                assert!(err.contains(&expected), "{name}: {err}");
            }
            let err = backend
                .create(
                    "probe",
                    "0 * * * *",
                    "task",
                    None,
                    Some(&json!([target])),
                    None,
                    None,
                    None,
                )
                .await
                .expect_err(name)
                .to_string();
            let expected = if bound { "not found" } else { no_creator };
            assert!(err.contains(expected), "{name}: {err}");
        }
    }
    assert_eq!(scheduler.list_jobs().await.len(), 3);

    let alice_backend = ScheduledCronjobBackend::new(scheduler.clone()).with_creator(alice);
    let alice_list: Value = serde_json::from_str(&alice_backend.list().await.unwrap()).unwrap();
    assert_eq!(alice_list["count"], 1);
    assert_eq!(alice_list["jobs"][0]["id"], alice_id);
    assert!(alice_backend
        .update(
            &alice_id,
            None,
            None,
            None,
            Some(&json!([local_id])),
            None,
            None,
            None,
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("not found"));
    assert!(alice_backend
        .update(
            &alice_id,
            None,
            None,
            None,
            None,
            Some("run.sh"),
            None,
            None,
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("local CLI creator"));
    assert!(alice_backend
        .update(
            &alice_id,
            None,
            None,
            None,
            None,
            Some("  "),
            Some(true),
            None
        )
        .await
        .is_err());
    assert!(alice_backend.pause(&alice_id).await.is_ok());
    assert!(alice_backend.resume(&alice_id).await.is_ok());
    assert!(alice_backend.remove(&alice_id).await.is_ok());
}

#[tokio::test]
async fn the_terminal_owner_manages_every_job_including_ones_without_a_creator() {
    let dir = tempdir().unwrap();
    let scheduler = Arc::new(cron_scheduler_for_data_dir(dir.path().to_owned()));
    let local = crate::CronJobOwner::local_cli(vec!["read_file".into()]);
    let chat = crate::CronJobOwner {
        platform: "telegram".into(),
        chat_id: Some("100".into()),
        user_id: Some("1".into()),
        tool_scope: vec!["read_file".into()],
    };
    let legacy_id = scheduler
        .create_job(CronJob::new("0 * * * *", "legacy"))
        .await
        .unwrap();
    let chat_id = scheduler
        .create_job(CronJob::new("0 * * * *", "chat").with_owner(chat.clone()))
        .await
        .unwrap();
    let backend = ScheduledCronjobBackend::new(scheduler.clone()).with_creator(local);

    let listed: Value = serde_json::from_str(&backend.list().await.unwrap()).unwrap();
    assert_eq!(listed["count"], 2);

    // A chat's job would run a script as that chat, so not even the terminal owner adds one.
    let err = backend
        .update(
            &chat_id,
            None,
            None,
            None,
            None,
            Some("echo ok"),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("local CLI creator"), "{err}");
    backend
        .update(
            &legacy_id,
            None,
            None,
            None,
            None,
            Some("echo ok"),
            None,
            None,
        )
        .await
        .unwrap();

    for (id, owner) in [(&legacy_id, None), (&chat_id, Some(chat))] {
        backend
            .update(
                id,
                None,
                Some("edited"),
                None,
                Some(&json!([legacy_id, chat_id])),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let edited = scheduler.get_job(id).await.unwrap();
        assert_eq!(edited.prompt, "edited");
        assert_eq!(edited.owner, owner, "an edit must not change the creator");
        backend.pause(id).await.unwrap();
        backend.resume(id).await.unwrap();
    }
    // The job is found, then refused because a run needs a recorded creator.
    let err = backend.run(&legacy_id).await.unwrap_err();
    assert!(err.to_string().contains("no recorded owner"), "{err}");
    backend.remove(&legacy_id).await.unwrap();
    backend.remove(&chat_id).await.unwrap();
    assert!(scheduler.list_jobs().await.is_empty());
}

#[tokio::test]
async fn a_toolset_limits_the_tools_of_the_job() {
    let dir = tempdir().unwrap();
    let scheduler = Arc::new(cron_scheduler_for_data_dir(dir.path().to_owned()));
    let scope = ["terminal", "web_search", "write_file"].map(String::from);
    let owner = crate::CronJobOwner::local_cli(scope.to_vec());
    let backend = ScheduledCronjobBackend::new(scheduler.clone()).with_creator(owner);
    let create = async |toolset| {
        let created = backend.create(
            "news",
            "0 * * * *",
            "check news",
            toolset,
            None,
            None,
            None,
            None,
        );
        created.await
    };
    for (toolset, expected) in [
        (None, scope.as_slice()),
        (Some("  "), &scope),
        (Some("web"), &scope[1..2]),
        (Some(" File "), &scope[2..]),
    ] {
        let created: Value = serde_json::from_str(&create(toolset).await.unwrap()).unwrap();
        let job = scheduler
            .get_job(created["id"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(job.owner.unwrap().tool_scope, expected, "{toolset:?}");
        assert_eq!(job.skills, None, "{toolset:?}");
    }
    for (toolset, message) in [
        ("wbe", "unknown toolset 'wbe'"),
        (
            "browser",
            "toolset 'browser' has no tool that cron jobs may use",
        ),
    ] {
        let error = create(Some(toolset)).await.unwrap_err();
        assert!(
            matches!(&error, ToolError::InvalidParams(text) if text.contains(message)),
            "{error}"
        );
    }
    assert_eq!(scheduler.list_jobs().await.len(), 4);
}
