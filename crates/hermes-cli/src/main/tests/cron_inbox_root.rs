// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cron_schedulers_keep_the_model_selected_with_the_provider() {
    use serde_json::{json, Value};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    if !crate::isolated_test_profile::enter(
        "tests::cron_schedulers_keep_the_model_selected_with_the_provider",
    ) {
        return;
    }
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "fixture", "choices": [{"index": 0, "finish_reason": "stop",
            "message": {"role": "assistant", "content": "cron reply"}}]
        })))
        .mount(&server)
        .await;

    let home = std::env::current_dir().expect("profile");
    let cli = cli_for_temp_state_root(&home);
    let dir = home.join("cron");
    std::fs::create_dir_all(&dir).expect("job folder");
    let settings = home.join("config.yaml");
    let mut profile = json!({
        "model": "local-test:configured", "tools": [],
        "llm_providers": {"local-test": {"base_url": server.uri(), "api_key": "fixture",
            "discover_models": false, "models": {"configured": {}, "selected": {}, "later": {}}}}
    });
    std::fs::write(&settings, profile.to_string()).expect("profile settings");
    let config = load_config(cli.config_dir.as_deref()).expect("config");
    let tools = ToolRegistry::new();
    let runtime = hermes_cli::app::build_runtime_cron_scheduler(
        &config,
        "local-test:selected",
        dir.clone(),
        &tools,
    );
    let (_, gateway) = build_gateway_cron_scheduler(&cli, &config, &tools);
    let standalone = build_live_cron_scheduler(&cli, &dir).expect("CLI scheduler");
    profile["model"] = json!("local-test:later");
    std::fs::write(&settings, profile.to_string()).expect("changed settings");

    for scheduler in [runtime, gateway, standalone] {
        let job = hermes_cron::CronJob::new("0 9 * * *", "cron prompt").with_owner(
            hermes_cron::CronJobOwner::local_cli(vec!["read_file".into()]),
        );
        let id = scheduler.create_job(job).await.expect("create job");
        scheduler.run_job(&id).await.expect("run job");
    }
    let models: Vec<_> = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .map(|request| request.body_json::<Value>().expect("JSON")["model"].clone())
        .collect();
    assert_eq!(models, ["selected", "configured", "configured"]);
}

#[tokio::test]
async fn runtime_and_gateway_cron_builders_isolate_inbox_to_selected_config_dir() {
    let _guard = env_lock_async().await;
    let default_home = tempfile::tempdir().expect("default home tempdir");
    let _home = CronEnvGuard::set_temp_home(default_home.path());
    let selected_root = tempfile::tempdir().expect("selected root tempdir");
    let selected_cron_dir = selected_root.path().join("cron");
    std::fs::create_dir_all(&selected_cron_dir).expect("create selected cron dir");

    let cli = cli_for_temp_state_root(selected_root.path());
    let config = GatewayConfig {
        model: None,
        ..Default::default()
    };
    let tools = ToolRegistry::new();
    let owner = hermes_cron::CronJobOwner::local_cli(vec!["read_file".into()]);

    let runtime_sched = hermes_cli::app::build_runtime_cron_scheduler(
        &config,
        "gpt-5.5",
        selected_cron_dir.clone(),
        &tools,
    );
    let (gw_cron_dir, gateway_sched) = build_gateway_cron_scheduler(&cli, &config, &tools);
    assert_eq!(gw_cron_dir, selected_cron_dir);

    for (label, sched) in [("runtime", runtime_sched), ("gateway", gateway_sched)] {
        let mut job = hermes_cron::CronJob::new("* * * * *", "unused").with_owner(owner.clone());
        job.no_agent = true;
        job.script = Some(format!("echo inbox-{label}-ok"));
        job.deliver = Some(hermes_cron::DeliverConfig {
            target: hermes_cron::DeliverTarget::Inbox,
            platform: None,
        });
        let job_id = sched.create_job(job).await.expect("create inbox job");
        sched.run_job(&job_id).await.expect("run inbox job");
    }

    let expected_cfg = hermes_cron::InboxDeliveryConfig::for_cron_dir(&selected_cron_dir);
    assert!(expected_cfg.db_path.exists());
    assert!(!default_home.path().join("cron").join("inbox.db").exists());

    let store = hermes_cron::CronInboxStore::open(&expected_cfg.db_path, expected_cfg.limits)
        .expect("open selected inbox db");
    let scope =
        hermes_cron::InboxOwnerScope::from_validated_owner(&expected_cfg.profile_id, &owner)
            .expect("owner scope");
    let items = store.list_for_owner(&scope, 10).expect("list items");
    assert_eq!(items.len(), 2);
    assert!(items.iter().any(|i| i.output == "inbox-runtime-ok"));
    assert!(items.iter().any(|i| i.output == "inbox-gateway-ok"));

    let listed = cron_inbox_output(&selected_cron_dir, None).expect("list delivered results");
    assert_eq!(listed.matches("[unread]").count(), 2, "{listed}");
    assert!(listed.find(&items[0].id) < listed.find(&items[1].id));
    assert!(items[0].output.ends_with("gateway-ok"), "newest first");

    let opened = cron_inbox_output(&selected_cron_dir, Some(&items[0].id)).expect("open a result");
    assert!(opened.contains("inbox-gateway-ok"), "{opened}");
    let listed = cron_inbox_output(&selected_cron_dir, None).expect("list after opening");
    for (item, state) in [(&items[0], "[read]"), (&items[1], "[unread]")] {
        let row = listed.lines().find(|row| row.contains(&item.id));
        assert!(row.is_some_and(|row| row.contains(state)), "{listed}");
    }
}

fn cron_inbox_output(cron_dir: &Path, id: Option<&str>) -> Result<String, AgentError> {
    let mut out = Vec::new();
    cron_inbox::show(cron_dir, id, &mut out)?;
    Ok(String::from_utf8(out).expect("UTF-8 output"))
}

#[test]
fn cron_inbox_removes_control_sequences_and_keeps_to_its_profile() {
    let home = tempfile::tempdir().expect("home tempdir");
    let cron_dir = home.path().join("cron");
    let cfg = hermes_cron::InboxDeliveryConfig::for_cron_dir(&cron_dir);
    let owner = hermes_cron::CronJobOwner::local_cli(Vec::new());
    let mut store =
        hermes_cron::CronInboxStore::open(&cfg.db_path, cfg.limits).expect("open inbox");
    let mut record = |profile: &str, name: Option<&str>, output: &str| {
        let scope = hermes_cron::InboxOwnerScope::from_validated_owner(profile, &owner)
            .expect("owner scope");
        let request = hermes_cron::InboxDeliveryRequest {
            job_id: format!("job-{profile}"),
            job_name: name.map(str::to_owned),
            run_id: "run-1".into(),
            session_id: None,
            kind: hermes_cron::InboxItemKind::Result,
            output: output.into(),
        };
        store.record_delivery(&scope, &request).expect("record").id
    };
    // The nested sequence only becomes whole once the one inside it is removed.
    let own = record(
        &cfg.profile_id,
        Some("night\x1b[2J\nheron"),
        "\x1b]0;title\x07one\r\n\x1b\x1b[0m[31mtwo\x08\tthree",
    );
    let foreign = record("another-profile", None, "not yours");

    let listed = cron_inbox_output(&cron_dir, None).expect("list");
    assert!(listed.contains(&own), "{listed}");
    assert!(listed.contains("night heron"), "{listed}");
    assert!(!listed.contains(&foreign), "{listed}");
    let error = cron_inbox_output(&cron_dir, Some(&foreign)).expect_err("another profile's id");
    assert!(error.to_string().contains("unknown inbox id"), "{error}");

    // Room for the list's heading only, so its first row and the result both fail.
    let heading = b"Cron inbox, newest first:\n";
    let mut full = [0_u8; 26];
    for id in [Some(own.as_str()), None] {
        let error = cron_inbox::show(&cron_dir, id, &mut &mut full[..]).expect_err("full output");
        assert!(
            error.to_string().starts_with("I/O error: cron inbox: "),
            "{error}"
        );
    }
    assert_eq!(&full, heading);
    let listed = cron_inbox_output(&cron_dir, None).expect("list after a failed open");
    assert!(listed.contains("[unread]"), "{listed}");

    let opened = cron_inbox_output(&cron_dir, Some(&own)).expect("open");
    assert!(opened.ends_with("\n\none\n[31mtwo\tthree\n"), "{opened:?}");
}

#[test]
fn cron_inbox_reports_a_file_that_is_not_a_database() {
    let home = tempfile::tempdir().expect("home tempdir");
    let cfg = hermes_cron::InboxDeliveryConfig::for_cron_dir(home.path());
    std::fs::write(&cfg.db_path, "plain text, not SQLite").expect("write the file");

    let error = cron_inbox_output(home.path(), None).expect_err("not a database");
    assert!(error.to_string().contains("not a database"), "{error}");
}
