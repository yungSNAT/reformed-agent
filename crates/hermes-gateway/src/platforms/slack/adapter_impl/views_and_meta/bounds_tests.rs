// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::time::Duration;

use reqwest::Client;
use tokio::task::JoinHandle;

use super::super::super::*;
use crate::relay::http_guard::PLATFORM_JSON_MAX_BYTES;
use crate::relay::http_guard_tests::{
    await_server, declared_length_only_response, fixed_length_response, oversize_chunked_response,
    spawn_raw_http_server,
};

async fn spawn_slack_bounds_fixture(ok_body: &[u8]) -> (SlackAdapter, JoinHandle<()>) {
    let replies = vec![
        fixed_length_response("200 OK", ok_body),
        declared_length_only_response("200 OK", PLATFORM_JSON_MAX_BYTES + 1),
        oversize_chunked_response("200 OK", PLATFORM_JSON_MAX_BYTES),
        fixed_length_response("200 OK", b"{bad-json"),
    ];
    let (addr, server) = spawn_raw_http_server(replies).await;
    let config: SlackConfig =
        serde_json::from_str(r#"{"token":"xoxb-fixture"}"#).expect("fixture SlackConfig");
    let mut adapter = SlackAdapter::new(config).expect("fixture SlackAdapter");
    adapter.api_base = format!("http://{addr}");
    adapter.client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("fixture loopback client");
    (adapter, server)
}

fn assert_slack_parse_error(
    err: &GatewayError,
    prefix: &str,
    expected_detail: Option<&str>,
    expect_connection_failed: bool,
) {
    let msg = err.to_string();
    let variant_ok = if expect_connection_failed {
        matches!(err, GatewayError::ConnectionFailed(_))
    } else {
        matches!(err, GatewayError::SendFailed(_))
    };
    let detail_ok = expected_detail.is_none_or(|detail| msg.contains(detail));
    assert!(
        variant_ok && msg.contains(prefix) && detail_ok,
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn slack_get_user_info_bounds_4mib_declared_and_chunked_responses() {
    let (adapter, server) = spawn_slack_bounds_fixture(
        br#"{"ok":true,"user":{"id":"U1","is_bot":false,"profile":{"display_name":"Ada"}}}"#,
    )
    .await;

    let user = adapter.get_user_info("U1").await.expect("valid user");
    assert_eq!(user.id, "U1");

    for label in ["users.info declared 4MiB", "users.info chunked 4MiB"] {
        let err = adapter.get_user_info("U1").await.expect_err(label);
        assert_slack_parse_error(
            &err,
            "Failed to parse users.info response",
            Some("4194304"),
            false,
        );
    }

    let bad = adapter
        .get_user_info("U1")
        .await
        .expect_err("users.info bad json");
    assert_slack_parse_error(&bad, "Failed to parse users.info response", None, false);

    await_server(server).await;
}

#[tokio::test]
async fn slack_list_user_conversations_bounds_4mib_declared_and_chunked_responses() {
    let (adapter, server) =
        spawn_slack_bounds_fixture(br#"{"ok":true,"channels":[{"id":"C1","name":"general"}]}"#)
            .await;

    let channels = adapter
        .list_user_conversations()
        .await
        .expect("valid conversations");
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0].id, "C1");

    for label in [
        "users.conversations declared 4MiB",
        "users.conversations chunked 4MiB",
    ] {
        let err = adapter.list_user_conversations().await.expect_err(label);
        assert_slack_parse_error(
            &err,
            "Failed to parse Slack users.conversations response",
            Some("4194304"),
            true,
        );
    }

    let bad = adapter
        .list_user_conversations()
        .await
        .expect_err("users.conversations bad json");
    assert_slack_parse_error(
        &bad,
        "Failed to parse Slack users.conversations response",
        None,
        true,
    );

    await_server(server).await;
}

#[tokio::test]
async fn slack_get_permalink_bounds_4mib_declared_and_chunked_responses() {
    let (adapter, server) = spawn_slack_bounds_fixture(
        br#"{"ok":true,"permalink":"https://slack.example.test/archives/C1/p1"}"#,
    )
    .await;

    let link = adapter
        .get_permalink("C1", "1.0")
        .await
        .expect("valid permalink");
    assert_eq!(link, "https://slack.example.test/archives/C1/p1");

    for label in ["getPermalink declared 4MiB", "getPermalink chunked 4MiB"] {
        let err = adapter.get_permalink("C1", "1.0").await.expect_err(label);
        assert_slack_parse_error(
            &err,
            "Failed to parse getPermalink response",
            Some("4194304"),
            false,
        );
    }

    let bad = adapter
        .get_permalink("C1", "1.0")
        .await
        .expect_err("getPermalink bad json");
    assert_slack_parse_error(&bad, "Failed to parse getPermalink response", None, false);

    await_server(server).await;
}
