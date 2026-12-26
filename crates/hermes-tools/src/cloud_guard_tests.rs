// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::future::Future;
use std::path::Path;

use hermes_core::traits::with_tool_call_cloud_forbidden;
use serde_json::Value;
use wiremock::{matchers::any, Mock, MockServer, ResponseTemplate};

use super::*;

/// An address off this computer that leads nowhere, should a call to it be made after all.
pub(crate) const ELSEWHERE: &str = "https://192.0.2.1:9";

/// Runs `check` with `vars` set, on a home whose settings are `settings`.
pub(crate) fn with_settings<T>(
    settings: &str,
    vars: &[(&str, &str)],
    check: impl Future<Output = T>,
) -> T {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.yaml"), settings).unwrap();
    let mut env = vec![
        ("HERMES_HOME", Some(home.path())),
        ("HERMES_CLOUD_ESCALATION", None),
        ("HERMES_MANAGED_DIR", None),
        ("HERMES_IGNORE_USER_CONFIG", None),
        // Should the check break, a call to a real provider ends here, where nothing listens.
        ("HTTPS_PROXY", Some(Path::new("http://127.0.0.1:9"))),
        ("https_proxy", Some(Path::new("http://127.0.0.1:9"))),
        ("NO_PROXY", None),
        ("no_proxy", None),
    ];
    env.extend(
        vars.iter()
            .map(|(key, value)| (*key, Some(Path::new(*value)))),
    );
    crate::test_env::with_env(&env, || {
        tokio::runtime::Runtime::new().unwrap().block_on(check)
    })
}

/// [`with_settings`] for a profile that forbids the cloud.
pub(crate) fn with_cloud_forbidden<T>(vars: &[(&str, &str)], check: impl Future<Output = T>) -> T {
    with_settings("safety: {cloud_escalation: never}\n", vars, check)
}

/// Fails unless `result` is the refusal of this module.
#[track_caller]
pub(crate) fn assert_refused<T>(result: Result<T, ToolError>) {
    let text = result.err().expect("a refusal").to_string();
    for part in [
        "nothing was sent",
        "safety.cloud_escalation",
        "service on this computer",
    ] {
        assert!(text.contains(part), "{text}");
    }
}

/// A server on this computer that gives `body` to every request.
pub(crate) async fn stand_in(body: Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    server
}

fn ask(address: &str, models: &[&str]) -> Result<Client, ToolError> {
    client_for("probe", address, models, &Client::new(), None)
}

fn local(address: &str, models: &[&str]) -> bool {
    local_only("probe", address, models).is_ok_and(|builder| builder.is_some())
}

#[test]
fn only_a_service_on_this_computer_may_be_called_when_the_cloud_is_forbidden() {
    with_cloud_forbidden(&[], async {
        for address in [
            "http://127.0.0.1:11434/v1",
            "http://localhost:11434/v1",
            "https://LOCALHOST/v1",
            "http://[::1]:8000",
        ] {
            assert!(local(address, &["llava", "gemma4:31b"]), "{address}");
        }
        for address in [
            "https://api.openai.com/v1",
            "http://192.168.1.50:8000/v1",
            "http://localhost.example/v1",
            "http://user@127.0.0.1:11434/v1",
            "http://127.0.0.1\n:11434/v1",
            "ftp://127.0.0.1/v1",
            "file:///etc/passwd",
            "not-a-url",
            "",
        ] {
            assert_refused(ask(address, &[]));
        }
        assert_refused(ask(
            "http://127.0.0.1:11434/v1",
            &["llava", "gpt-oss:20b-cloud"],
        ));
    });
}

#[test]
fn the_usual_client_is_used_when_the_cloud_is_allowed() {
    for settings in ["", "safety: {cloud_escalation: allow}\n"] {
        with_settings(settings, &[], async {
            for address in [ELSEWHERE, "http://127.0.0.1:11434/v1"] {
                let builder = local_only("probe", address, &["gpt-oss:20b-cloud"]);
                assert!(builder.unwrap().is_none(), "{address}");
                assert!(ask(address, &[]).is_ok());
            }
        });
    }
}

#[test]
fn the_environment_or_the_calling_agent_can_forbid_the_cloud_too() {
    with_settings("", &[("HERMES_CLOUD_ESCALATION", "off")], async {
        assert_refused(ask(ELSEWHERE, &[]));
    });
    with_settings("", &[], async {
        let marked = |forbidden| with_tool_call_cloud_forbidden(forbidden, || ask(ELSEWHERE, &[]));
        assert_refused(marked(true));
        assert!(marked(false).is_ok());
    });
}

#[test]
fn a_rule_that_cannot_be_read_forbids_the_cloud_and_says_why() {
    with_settings("safety: {cloud_escalation: sometimes}\n", &[], async {
        let refusal = ask(ELSEWHERE, &[]).unwrap_err().to_string();
        assert!(refusal.contains("probe was refused"), "{refusal}");
        assert!(refusal.contains("sometimes"), "{refusal}");
        assert!(
            local("http://127.0.0.1:11434/v1", &[]),
            "a local service goes on"
        );
    });
}

#[test]
fn a_local_call_uses_no_proxy_follows_no_redirect_and_keeps_its_time_limit() {
    let proxy = [("HTTP_PROXY", ELSEWHERE), ("http_proxy", ELSEWHERE)];
    with_cloud_forbidden(&proxy, async {
        let (origin, target) = (MockServer::start().await, stand_in(Value::Null).await);
        Mock::given(any())
            .respond_with(ResponseTemplate::new(307).insert_header("location", target.uri()))
            .mount(&origin)
            .await;
        // `localhost` leads to 127.0.0.1, where the stand-in listens.
        let address = format!("http://localhost:{}", origin.address().port());
        let client = client_for("probe", &address, &[], &Client::new(), None).unwrap();
        let reply = client.post(&address).body("private").send().await.unwrap();
        assert_eq!(reply.status(), 307);
        assert!(target.received_requests().await.unwrap().is_empty());

        let slow = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(20)))
            .mount(&slow)
            .await;
        let limit = Some(Duration::from_millis(50));
        let client = client_for("probe", &slow.uri(), &[], &Client::new(), limit).unwrap();
        assert!(client
            .get(slow.uri())
            .send()
            .await
            .unwrap_err()
            .is_timeout());
    });
}
