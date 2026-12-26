// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Google Chat, LINE, WhatsApp Cloud and IRC destinations, from `cron create` to delivery.

use super::*;

async fn create_job(
    state: &Path,
    deliver: &str,
    chat_id: Option<&str>,
) -> Result<hermes_cron::CronJob, AgentError> {
    let mut cli = <Cli as clap::Parser>::try_parse_from(["reformed"]).unwrap();
    cli.config_dir = Some(state.to_str().unwrap().into());
    let data_dir = hermes_state_root(&cli).join("cron");
    run_cron(
        cli,
        Some("create".into()),
        None,
        None,
        None,
        Some("Fixture report".into()),
        None,
        Some(deliver.into()),
        chat_id.map(Into::into),
        None,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        false,
        None,
        false,
        false,
        None,
        None,
        None,
        false,
    )
    .await?;
    // Read the job back from disk, as the gateway does.
    let scheduler = cron_scheduler_for_data_dir(data_dir);
    scheduler.load_persisted_jobs().await.unwrap();
    let job = scheduler.list_jobs().await.pop().expect("saved job");
    scheduler.remove_job(&job.id).await.unwrap();
    Ok(job)
}

fn failed_run(job: &hermes_cron::CronJob) -> CronCompletionEvent {
    CronCompletionEvent::new(job, "schedule", Err("Fixture failure".into()))
}

fn job_for(deliver: &str) -> hermes_cron::CronJob {
    let mut job = hermes_cron::CronJob::new("0 * * * *", "Fixture report");
    job.deliver = parse_deliver_config(deliver, None);
    assert!(job.deliver.is_some(), "{deliver} is refused");
    job
}

/// Refuses each message with a reply that repeats the recipient, as some platforms do.
struct RefusingAdapter;

#[async_trait::async_trait]
impl hermes_gateway::PlatformAdapter for RefusingAdapter {
    async fn start(&self) -> Result<(), hermes_gateway::GatewayError> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), hermes_gateway::GatewayError> {
        Ok(())
    }

    async fn send_message(
        &self,
        chat_id: &str,
        _: &str,
        _: Option<hermes_gateway::ParseMode>,
    ) -> Result<(), hermes_gateway::GatewayError> {
        let number = chat_id.trim_start_matches('+');
        Err(hermes_gateway::GatewayError::SendFailed(format!(
            "{number} is not a registered number"
        )))
    }

    async fn edit_message(
        &self,
        _: &str,
        _: &str,
        _: &str,
    ) -> Result<(), hermes_gateway::GatewayError> {
        panic!("a scheduled job sends a new message");
    }

    async fn send_file(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<(), hermes_gateway::GatewayError> {
        panic!("the fixture job sends plain text");
    }

    fn is_running(&self) -> bool {
        true
    }

    fn platform_name(&self) -> &str {
        "whatsapp_cloud"
    }
}

/// Deliver a failed run of each job and return the gateway's log.
/// The caller must be alone in its process, so that no other test shares the log callsites.
async fn delivery_log(jobs: &[hermes_cron::CronJob]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("gateway.log");
    let log_file = tokio::fs::File::create(&log_path).await.unwrap();
    let log_file = Mutex::new(log_file.into_std().await);
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(log_file)
            .finish(),
    );
    let gateway = Arc::new(Gateway::with_defaults(
        Arc::new(hermes_gateway::SessionManager::new(Default::default())),
        Default::default(),
    ));
    gateway
        .register_adapter("whatsapp_cloud", Arc::new(RefusingAdapter))
        .await;
    let (tx, rx) = broadcast::channel(jobs.len());
    for job in jobs {
        tx.send(failed_run(job)).unwrap();
    }
    drop(tx);
    run_cron_gateway_delivery_loop(rx, gateway).await;
    tokio::fs::read_to_string(&log_path).await.unwrap()
}

#[tokio::test]
async fn a_job_whose_destination_is_missing_logs_one_warning() {
    if !crate::isolated_test_profile::enter(
        "cron_destination_tests::a_job_whose_destination_is_missing_logs_one_warning",
    ) {
        return;
    }
    let external = [
        ("google_chat", "GOOGLE_CHAT_HOME_CHANNEL"),
        ("line", "LINE_HOME_CHANNEL"),
        ("whatsapp_cloud", "WHATSAPP_CLOUD_HOME_CHANNEL"),
        ("irc", "IRC_HOME_CHANNEL"),
        ("mattermost", "MATTERMOST_HOME_CHANNEL"),
        ("matrix", "MATRIX_HOME_ROOM or MATRIX_HOME_CHANNEL"),
    ];
    let mut jobs: Vec<_> = external.iter().map(|(name, _)| job_for(name)).collect();
    jobs.extend(["origin", "local", "inbox"].map(job_for));

    let log = delivery_log(&jobs).await;
    for (&(platform, variable), job) in external.iter().zip(&jobs) {
        let lines: Vec<_> = log.lines().filter(|line| line.contains(&job.id)).collect();
        assert_eq!(lines.len(), 1, "{platform}: {log}");
        for part in ["WARN", platform, variable] {
            assert!(lines[0].contains(part), "{part} is not in: {}", lines[0]);
        }
    }
    for job in &jobs[external.len()..] {
        assert!(!log.contains(&job.id), "{:?}: {log}", job.deliver);
    }
}

#[tokio::test]
async fn a_failed_delivery_keeps_its_destination_out_of_the_log() {
    if !crate::isolated_test_profile::enter(
        "cron_destination_tests::a_failed_delivery_keeps_its_destination_out_of_the_log",
    ) {
        return;
    }
    let refused = job_for("whatsapp_cloud:+61400000000");
    // No adapter is registered for this one.
    let threaded = job_for("telegram:208214988:4242424242");

    let log = delivery_log(&[refused.clone(), threaded.clone()]).await;
    for (job, platform, reason) in [
        (refused, "whatsapp_cloud", "is not a registered number"),
        (threaded, "telegram", "No adapter registered"),
    ] {
        let line = log.lines().find(|line| line.contains(&job.id));
        let line = line.unwrap_or_else(|| panic!("no line for {platform}: {log}"));
        for part in ["cron gateway delivery failed", platform, reason] {
            assert!(line.contains(part), "{part} is not in: {line}");
        }
    }
    for destination in ["61400000000", "208214988", "4242424242"] {
        assert!(!log.contains(destination), "{log}");
    }
}

#[tokio::test]
async fn irc_jobs_without_a_destination_use_the_first_channel() {
    if !crate::isolated_test_profile::enter(
        "cron_destination_tests::irc_jobs_without_a_destination_use_the_first_channel",
    ) {
        return;
    }
    let mut irc = hermes_config::PlatformConfig::default();
    irc.extra
        .insert("channel".into(), serde_json::json!(" #agents, #ops"));
    let mut config = hermes_config::GatewayConfig::default();
    config.platforms.insert("irc".into(), irc);
    hydrate_env_from_config(&config);

    let destination = |name: &str| {
        cron_platform_delivery_target(&failed_run(&job_for(name))).map(|target| target.chat_id)
    };
    assert_eq!(destination("irc").as_deref(), Some("#agents"));
    assert_eq!(destination("line"), None);
    std::env::set_var("IRC_HOME_CHANNEL", "#home");
    assert_eq!(destination("irc").as_deref(), Some("#home"));
}

#[tokio::test]
async fn new_chat_platforms_keep_their_destinations_until_delivery() {
    if !crate::isolated_test_profile::enter(
        "cron_destination_tests::new_chat_platforms_keep_their_destinations_until_delivery",
    ) {
        return;
    }
    for (key, value) in [
        ("GOOGLE_CHAT_HOME_CHANNEL", "spaces/HOME"),
        ("LINE_HOME_CHANNEL", "Rhome"),
        ("WHATSAPP_HOME_CHANNEL", "older-platform"),
        ("WHATSAPP_CLOUD_HOME_CHANNEL", "+61400000001"),
        ("IRC_HOME_CHANNEL", "#home"),
    ] {
        std::env::set_var(key, value);
    }
    let state = tempfile::tempdir().unwrap();

    for (deliver, chat_id, platform, destination) in [
        ("google_chat", None, "google_chat", "spaces/HOME"),
        (
            "google_chat:spaces/AAAA1234",
            None,
            "google_chat",
            "spaces/AAAA1234",
        ),
        (
            "google_chat:spaces/AAAA1234/threads/BBBB",
            None,
            "google_chat",
            "spaces/AAAA1234/threads/BBBB",
        ),
        ("line", None, "line", "Rhome"),
        ("line:U4af4980629", None, "line", "U4af4980629"),
        ("line", Some("Ca56f94637c"), "line", "Ca56f94637c"),
        ("whatsapp_cloud", None, "whatsapp_cloud", "+61400000001"),
        (
            "whatsapp_cloud:+61400000000",
            None,
            "whatsapp_cloud",
            "+61400000000",
        ),
        ("whatsapp", None, "whatsapp", "older-platform"),
        ("irc", None, "irc", "#home"),
        ("irc:#agents", None, "irc", "#agents"),
        ("irc:#agents:ops", None, "irc", "#agents:ops"),
        ("irc:alice", None, "irc", "alice"),
    ] {
        let job = create_job(state.path(), deliver, chat_id).await.unwrap();
        assert_eq!(
            cron_platform_delivery_target(&failed_run(&job)),
            Some(CronPlatformDeliveryTarget {
                platform,
                chat_id: destination.into(),
                thread_id: None,
            }),
            "{deliver} {chat_id:?}"
        );
    }

    // Imported jobs join a space and the full name of its thread with ':'.
    let job = create_job(
        state.path(),
        "google_chat:spaces/AAAA:spaces/AAAA/threads/T1",
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        cron_platform_delivery_target(&failed_run(&job)),
        Some(CronPlatformDeliveryTarget {
            platform: "google_chat",
            chat_id: "spaces/AAAA".into(),
            thread_id: Some("spaces/AAAA/threads/T1".into()),
        })
    );

    let error = create_job(state.path(), "google_chats", None).await;
    assert!(
        matches!(&error, Err(AgentError::Config(text)) if text == "Unknown deliver target 'google_chats'"),
        "{error:?}"
    );
}
