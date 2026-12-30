// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

fn ok_event(output: Option<&str>, snippet: Option<&str>) -> CronCompletionEvent {
    let mut job = hermes_cron::CronJob::new("0 * * * *", "check inventory");
    job.name = Some("inventory".into());
    let mut ev =
        CronCompletionEvent::new(&job, "schedule", Ok(&hermes_core::AgentResult::default()));
    ev.assistant_output = output.map(str::to_string);
    ev.assistant_snippet = snippet.map(str::to_string);
    ev
}

#[test]
fn cron_platform_delivery_text_applies_silent_marker_and_selection_rules() {
    for sample in [
        "",
        "   \t\r\n",
        "[SILENT] no-op",
        " [SILENT] No change",
        "[SILENT] nothing new",
        "[SILENT]\tquiet",
        "Checked.\n[SILENT]",
        "Checked.\r\n  [SILENT]  \r\n\r\n",
    ] {
        assert_eq!(
            cron_platform_delivery_text(&ok_event(Some(sample), Some("fallback"))),
            None,
            "expected suppression for {sample:?}"
        );
    }

    for sample in [
        "[SILENT] docs\nReal alert",
        "[SILENT]\nSecond line alert",
        "[silent]",
        "[SILENT].",
        "Status: [SILENT]",
    ] {
        assert_eq!(
            cron_platform_delivery_text(&ok_event(Some(sample), Some("[SILENT]"))),
            Some(sample.to_string()),
            "expected delivery for {sample:?}"
        );
    }
}

#[test]
fn cron_platform_delivery_text_preserves_snippet_fallback_and_failure_delivery() {
    assert_eq!(
        cron_platform_delivery_text(&ok_event(None, Some("Checked.\r\n[SILENT]\r\n"))),
        None
    );
    assert_eq!(
        cron_platform_delivery_text(&ok_event(None, Some("  Snippet alert  "))),
        Some("Snippet alert".to_string())
    );
    assert_eq!(cron_platform_delivery_text(&ok_event(None, None)), None);

    let mut job = hermes_cron::CronJob::new("0 * * * *", "check inventory");
    job.name = Some("inventory".into());
    let mut failed =
        CronCompletionEvent::new(&job, "schedule", Err(" [SILENT] runner crashed ".into()));
    failed.assistant_output = Some("[SILENT]".into());
    assert_eq!(
        cron_platform_delivery_text(&failed),
        Some("Cron job 'inventory' failed:\n[SILENT] runner crashed".to_string())
    );
}

const WEBHOOK_REDACT_CHILD_ENV: &str = "HERMES_TEST_WEBHOOK_REDACT_CHILD";
const IPV6_WEBHOOK_URL: &str = "http://[::1]:8080/secret-v6?tok=1";

fn url_with_userinfo(scheme: &str, user: &str, pass: &str, rest: &str) -> String {
    [scheme, "://", user, ":", pass, "@", rest].concat()
}

fn secret_webhook_url() -> String {
    url_with_userinfo(
        "https",
        "acct",
        "sample",
        "hook.example.com:8443/hooks/secret-token?key=xyz#frag",
    )
}

fn webhook_test_cli(dir: &Path) -> Cli {
    let mut cli = <Cli as clap::Parser>::try_parse_from(["reformed"]).expect("parse cli");
    cli.config_dir = Some(dir.to_string_lossy().into_owned());
    cli
}

async fn call_webhook(
    cli: Cli,
    action: &str,
    name: Option<&str>,
    url: Option<&str>,
) -> Result<(), AgentError> {
    run_webhook(
        cli,
        Some(action.to_string()),
        name.map(str::to_owned),
        url.map(str::to_owned),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        false,
        None,
    )
    .await
}

fn write_webhook_test_fixture(dir: &Path, port: u16, route: &str) {
    let config_yaml = format!(
        "platforms:\n  webhook:\n    enabled: true\n    host: \"127.0.0.1\"\n    port: {port}\n"
    );
    std::fs::write(dir.join("config.yaml"), config_yaml).expect("write config");
    let mut subs = std::collections::BTreeMap::new();
    subs.insert(
        route.to_string(),
        WebhookSubscription {
            description: "redaction fixture".to_string(),
            events: vec![],
            secret: "fixture-webhook-hmac-material".to_string(),
            prompt: String::new(),
            skills: vec![],
            deliver: "log".to_string(),
            created_at: "2026-12-22T00:00:00Z".to_string(),
            deliver_extra: None,
            deliver_only: false,
        },
    );
    let cli = webhook_test_cli(dir);
    save_webhook_subscriptions(&webhook_subscriptions_path(&cli), &subs)
        .expect("save subscriptions");
}

async fn verify_exact_webhook_remove_matching(dir: &Path) {
    let store_path = webhook_store_path(&webhook_test_cli(dir));
    call_webhook(
        webhook_test_cli(dir),
        "remove",
        None,
        Some("https://hook.example.com:8443"),
    )
    .await
    .expect("origin-only remove must not match");
    let before = hermes_cli::webhook_delivery::load_webhook_store(&store_path).expect("load store");
    assert_eq!(before.webhooks.len(), 2);

    let secret_url = secret_webhook_url();
    call_webhook(webhook_test_cli(dir), "remove", None, Some(&secret_url))
        .await
        .expect("exact url remove must succeed");
    let after = hermes_cli::webhook_delivery::load_webhook_store(&store_path).expect("load store");
    assert_eq!(after.webhooks.len(), 1);
    assert_eq!(after.webhooks[0].url, IPV6_WEBHOOK_URL);
}

async fn run_webhook_redaction_child(dir: &Path) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/webhooks/secret-route-tok"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .expect(1)
        .mount(&server)
        .await;

    let secret_url = secret_webhook_url();
    write_webhook_test_fixture(dir, server.address().port(), "secret-route-tok");
    call_webhook(webhook_test_cli(dir), "add", None, Some(&secret_url))
        .await
        .expect("add secret webhook");
    call_webhook(webhook_test_cli(dir), "add", None, Some(IPV6_WEBHOOK_URL))
        .await
        .expect("add ipv6 webhook");
    call_webhook(webhook_test_cli(dir), "list", None, None)
        .await
        .expect("list webhooks");
    call_webhook(
        webhook_test_cli(dir),
        "test",
        Some("secret-route-tok"),
        None,
    )
    .await
    .expect("test webhook");

    verify_exact_webhook_remove_matching(dir).await;
    server.verify().await;
}

fn assert_webhook_stdout_redacted(stdout: &str) {
    for expected in [
        "-> https://hook.example.com:8443",
        "-> http://[::1]:8080",
        "  https://hook.example.com:8443  ",
        "  http://[::1]:8080  ",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in {stdout}"
        );
    }
    let test_post_line = stdout
        .lines()
        .find(|line| line.starts_with("Test POST "))
        .expect("Test POST output line");
    assert!(
        test_post_line.starts_with("Test POST http://127.0.0.1:")
            && test_post_line.ends_with(" -> 200 OK")
            && !test_post_line.contains("/webhooks/")
            && !test_post_line.contains("secret-route-tok"),
        "unexpected Test POST output: {test_post_line}"
    );
    for leaked in [
        "acct:sample",
        "secret-token",
        "key=xyz",
        "#frag",
        "/hooks/",
        "secret-v6",
        "tok=1",
        "/webhooks/secret-route-tok",
    ] {
        assert!(!stdout.contains(leaked), "leaked {leaked:?} in {stdout}");
    }
}

#[tokio::test]
async fn run_webhook_redacts_display_urls_and_preserves_exact_remove_match() {
    if let Some(path) = std::env::var_os(WEBHOOK_REDACT_CHILD_ENV) {
        run_webhook_redaction_child(Path::new(&path)).await;
        return;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let thread = std::thread::current();
    let name = thread.name().expect("libtest test thread must be named");
    // nosemgrep: rust.lang.security.current-exe.current-exe
    let exe = std::env::current_exe().expect("test binary");
    let managed = tempfile::tempdir().expect("tempdir");
    let output = tokio::process::Command::new(exe)
        .args(["--exact", name, "--nocapture"])
        .env(WEBHOOK_REDACT_CHILD_ENV, dir.path())
        .env("HERMES_HOME", dir.path())
        .env("HERMES_MANAGED_DIR", managed.path())
        .env_remove("HERMES_IGNORE_USER_CONFIG")
        .env("NO_PROXY", "127.0.0.1,localhost,::1")
        .env("no_proxy", "127.0.0.1,localhost,::1")
        .output()
        .await
        .expect("run isolated child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("running 1 test"),
        "child failed ({}):\n{stdout}\n{stderr}",
        output.status
    );
    assert_webhook_stdout_redacted(&stdout);
}

/// The file holds the secret of each route.
#[test]
fn webhook_subscriptions_are_written_for_the_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("webhook_subscriptions.json");
    let subs = std::collections::BTreeMap::new();
    std::fs::write(&path, "{}").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        save_webhook_subscriptions(&path, &subs).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "got {mode:o}");
    }
    // Of the writers, only the owner-only one refuses a file with a second name.
    #[cfg(windows)]
    {
        save_webhook_subscriptions(&path, &subs).unwrap();
        std::fs::hard_link(&path, dir.path().join("other")).unwrap();
        assert!(save_webhook_subscriptions(&path, &subs).is_err());
    }
}
