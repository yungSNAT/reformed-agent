// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::tests::{
    draft_adapter, immediate_config, mount_json, mount_json_once, mount_status_once, requests_for,
    with_warn_subscriber,
};
use super::*;
use wiremock::MockServer;

async fn mount_ok_true(server: &MockServer, endpoint: &str) {
    mount_json(
        server,
        endpoint,
        200,
        serde_json::json!({ "ok": true, "result": true }),
    )
    .await;
}

async fn mount_sent_ids(server: &MockServer, ids: &[i64]) {
    for &id in ids {
        mount_json_once(
            server,
            "/sendMessage",
            200,
            serde_json::json!({ "ok": true, "result": { "message_id": id } }),
        )
        .await;
    }
}

#[tokio::test]
async fn native_session_paces_coalesces_and_respects_plain_override() {
    let server = MockServer::start().await;
    mount_json(
        &server,
        "/sendMessageDraft",
        200,
        serde_json::json!({ "ok": true, "result": true }),
    )
    .await;

    let adapter = draft_adapter(server.uri(), true);
    let cfg = TelegramDraftStreamConfig {
        parse_mode: Some(ParseMode::Plain),
        message_thread_id: Some(12),
        ..TelegramDraftStreamConfig::default()
    };
    let mut session = adapter.start_draft_stream("777", cfg);
    let t0 = session.started_at;
    assert!(!session.update_at("", t0).await.expect("empty delta"));
    assert!(!session.update_at("   ", t0).await.expect("blank delta"));
    assert!(!session.update_at("short", t0).await.expect("coalesced"));
    assert!(session
        .update_at(&"a".repeat(25), t0)
        .await
        .expect("threshold flush"));
    assert!(!session
        .update_at("!", t0 + Duration::from_millis(20))
        .await
        .expect("paced"));
    assert!(session
        .update_at("?", t0 + Duration::from_millis(350))
        .await
        .expect("interval flush"));
    assert!(!session
        .update_at(" tail", t0 + Duration::from_millis(360))
        .await
        .expect("coalesced tail"));
    assert!(session.flush().await.expect("explicit flush"));
    assert!(!session.flush().await.expect("redundant flush noop"));

    let drafts = requests_for(&server, "/sendMessageDraft").await;
    assert_eq!(drafts.len(), 3);
    assert!(drafts
        .iter()
        .all(|req| req["draft_id"] == session.draft_id()));
    assert!(drafts.iter().all(|req| req.get("parse_mode").is_none()));
    assert_eq!(drafts[0]["message_thread_id"], 12);
    assert_eq!(session.mode(), TelegramDraftStreamMode::NativeDraft);
}

#[tokio::test]
async fn native_session_finish_chunks_long_output_and_closes_session() {
    let server = MockServer::start().await;
    mount_json(
        &server,
        "/sendMessageDraft",
        200,
        serde_json::json!({ "ok": true, "result": true }),
    )
    .await;
    mount_sent_ids(&server, &[101, 102]).await;

    let adapter = draft_adapter(server.uri(), false);
    let cfg = TelegramDraftStreamConfig {
        reply_to_message_id: Some(55),
        ..immediate_config()
    };
    let mut session = adapter.start_draft_stream("777", cfg);
    let body = format!("{}\n{}", "a".repeat(3000), "z".repeat(2000));
    assert!(session.update(&body).await.expect("long draft"));
    let outcome = session.finish().await.expect("chunked final");

    assert!(session.is_finished());
    assert_eq!(outcome.mode, TelegramDraftStreamMode::NativeDraft);
    assert!(!outcome.fell_back_to_edits);
    assert_eq!(outcome.draft_id, session.draft_id());
    assert_eq!(outcome.message_ids, vec![101, 102]);
    assert!(session.update("more").await.is_err());
    assert!(session.flush().await.is_err());
    assert!(session.finish().await.is_err());

    let sends = requests_for(&server, "/sendMessage").await;
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0]["reply_to_message_id"], 55);
    assert!(sends[1].get("reply_to_message_id").is_none());
    let combined = format!(
        "{}{}",
        sends[0]["text"].as_str().expect("chunk 0"),
        sends[1]["text"].as_str().expect("chunk 1")
    );
    assert_eq!(combined, session.accumulated());
}

#[tokio::test]
async fn finish_resumes_after_confirmed_chunks_in_both_modes() {
    for fallback in [false, true] {
        let server = MockServer::start().await;
        let adapter = draft_adapter(server.uri(), false);
        if fallback {
            adapter.remember_draft_fallback("777", None);
        } else {
            mount_ok_true(&server, "/sendMessageDraft").await;
        }
        mount_sent_ids(&server, &[71]).await;
        mount_status_once(&server, "/sendMessage", 503, "temporary outage").await;
        mount_sent_ids(&server, &[72]).await;
        let mut session = adapter.start_draft_stream("777", immediate_config());
        let first = "x".repeat(MAX_MESSAGE_LENGTH);
        session.update(&first).await.expect("initial preview");
        session.update("more").await.expect("continuation");
        assert!(session.finish().await.is_err());
        assert!(!session.is_finished());
        assert!(session.update("late").await.is_err());
        assert!(session.flush().await.is_err());
        let outcome = session.finish().await.expect("resume");
        assert_eq!(outcome.message_ids, [71, 72]);
        let sends = requests_for(&server, "/sendMessage").await;
        assert_eq!(sends.len(), 3);
        assert_eq!(sends[0]["text"], first);
        assert_eq!(sends[1]["text"], "more");
        assert_eq!(sends[2], sends[1]);
    }
}

#[tokio::test]
async fn empty_session_and_transient_finish_failure_behave_cleanly() {
    let server = MockServer::start().await;
    let adapter = draft_adapter(server.uri(), false);

    let mut empty = adapter.start_draft_stream("123", immediate_config());
    assert!(!empty.update("  ").await.unwrap());
    assert!(requests_for(&server, "/sendMessageDraft").await.is_empty());
    let outcome = empty.finish().await.expect("empty finish");
    assert!(outcome.message_ids.is_empty());
    assert!(empty.is_finished());
    assert!(requests_for(&server, "/sendMessage").await.is_empty());

    mount_status_once(&server, "/sendMessage", 500, "temporary outage").await;
    mount_sent_ids(&server, &[88]).await;
    let mut retry = adapter.start_draft_stream(
        "123",
        TelegramDraftStreamConfig {
            parse_mode: Some(ParseMode::Html),
            ..TelegramDraftStreamConfig::default()
        },
    );
    assert!(!retry.update("ok").await.expect("coalesced"));
    assert!(retry.finish().await.is_err());
    assert_eq!(requests_for(&server, "/sendMessage").await.len(), 1);
    assert!(!retry.is_finished());
    let retry_outcome = retry.finish().await.expect("retry finish succeeds");
    assert_eq!(retry_outcome.message_ids, vec![88]);
    assert!(retry.is_finished());
}

#[tokio::test]
async fn mid_stream_capability_fallback_preserves_content_and_remembers_chat() {
    with_warn_subscriber(async {
        let server = MockServer::start().await;
        mount_json_once(
            &server,
            "/sendMessageDraft",
            200,
            serde_json::json!({ "ok": true, "result": true }),
        )
        .await;
        mount_status_once(
            &server,
            "/sendMessageDraft",
            400,
            "Bad Request: DRAFT_PEER_INVALID",
        )
        .await;
        mount_sent_ids(&server, &[201]).await;
        mount_ok_true(&server, "/editMessageText").await;

        let adapter = draft_adapter(server.uri(), false);
        let mut session = adapter.start_draft_stream("-10055:7", immediate_config());
        assert!(session.update("Alpha ").await.expect("first native draft"));
        assert!(session.update("Beta").await.expect("fallback sendMessage"));
        assert_eq!(session.mode(), TelegramDraftStreamMode::EditFallback);
        assert_eq!(session.fallback_message_id(), Some(201));
        assert!(adapter.is_draft_fallback_active("-10055", Some(7)));
        assert!(!adapter.is_draft_fallback_active("-10055", Some(8)));

        assert!(session.update(" Gamma").await.expect("edit preview"));
        session.config.update_interval = Duration::from_secs(60);
        session.config.min_delta_chars = 100;
        assert!(!session.update(" Delta").await.expect("coalesced tail"));
        let outcome = session.finish().await.expect("final edit");
        assert!(outcome.fell_back_to_edits && outcome.message_ids == vec![201]);

        let sends = requests_for(&server, "/sendMessage").await;
        assert_eq!(sends[0]["chat_id"], "-10055");
        assert_eq!(sends[0]["message_thread_id"], 7);
        assert_eq!(sends[0]["text"], "Alpha Beta");
        let edits = requests_for(&server, "/editMessageText").await;
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[0]["text"], "Alpha Beta Gamma");
        assert_eq!(edits[1]["text"], "Alpha Beta Gamma Delta");
    })
    .await;
}

#[tokio::test]
async fn request_errors_do_not_publish_or_latch_fallback() {
    let server = MockServer::start().await;
    let adapter = draft_adapter(server.uri(), false);
    for (status, message) in [
        (400, "unsupported parse mode"),
        (400, "invalid draft_id"),
        (400, "draft_id is not valid"),
        (400, "format is not supported"),
        (404, "proxy route unavailable"),
    ] {
        mount_status_once(&server, "/sendMessageDraft", status, message).await;
        let mut session = adapter.start_draft_stream("123", immediate_config());
        assert!(session.update("private preview").await.is_err());
        assert_eq!(session.mode(), TelegramDraftStreamMode::NativeDraft);
        assert!(!adapter.is_draft_fallback_active("123", None));
    }
    assert!(requests_for(&server, "/sendMessage").await.is_empty());
}

#[tokio::test]
async fn remembered_fallback_skips_drafts_and_non_capability_errors_do_not_latch() {
    let server = MockServer::start().await;
    for err_body in [
        "Bad Request: TOPIC_CLOSED",
        "Forbidden: CHAT_WRITE_FORBIDDEN",
        "Forbidden: bot was kicked from the group chat",
    ] {
        mount_status_once(&server, "/sendMessageDraft", 400, err_body).await;
    }
    mount_sent_ids(&server, &[250]).await;

    let adapter = draft_adapter(server.uri(), false);
    for chat in ["99", "-1001:5", "-1002"] {
        let mut session = adapter.start_draft_stream(chat, immediate_config());
        assert!(session.update("hello").await.is_err());
        assert_eq!(session.mode(), TelegramDraftStreamMode::NativeDraft);
        assert!(!adapter.is_draft_fallback_active(chat, None));
    }

    adapter.remember_draft_fallback("-10055", Some(7));
    let cfg = TelegramDraftStreamConfig {
        message_thread_id: Some(7),
        ..TelegramDraftStreamConfig::default()
    };
    let mut cached = adapter.start_draft_stream("-10055", cfg);
    assert_eq!(cached.mode(), TelegramDraftStreamMode::EditFallback);
    assert!(!cached.update("buffered").await.expect("coalesced"));
    let outcome = cached
        .finish()
        .await
        .expect("sendMessage when never posted");
    assert!(outcome.fell_back_to_edits && outcome.message_ids == vec![250]);
    assert_eq!(requests_for(&server, "/sendMessageDraft").await.len(), 3);
}

#[tokio::test]
async fn edit_fallback_retries_parse_errors_and_allows_not_modified() {
    with_warn_subscriber(async {
        let server = MockServer::start().await;
        mount_status_once(
            &server,
            "/sendMessage",
            400,
            "Bad Request: can't parse entities: unsupported start tag",
        )
        .await;
        mount_sent_ids(&server, &[301]).await;
        mount_status_once(
            &server,
            "/editMessageText",
            400,
            "Bad Request: can't parse entities: unexpected end tag",
        )
        .await;
        mount_status_once(
            &server,
            "/editMessageText",
            400,
            "Bad Request: message is not modified",
        )
        .await;

        let adapter = draft_adapter(server.uri(), false);
        adapter.remember_draft_fallback("300", None);
        let cfg = TelegramDraftStreamConfig {
            parse_mode: Some(ParseMode::Html),
            ..immediate_config()
        };
        let mut session = adapter.start_draft_stream("300", cfg);
        assert!(session
            .update("<b>part1")
            .await
            .expect("send parse fallback"));
        assert!(session
            .update(" part2")
            .await
            .expect("edit parse fallback + not modified"));
        let outcome = session.finish().await.expect("unchanged edit finish");
        assert_eq!(outcome.message_ids, vec![301]);
        assert_eq!(requests_for(&server, "/editMessageText").await.len(), 2);
    })
    .await;
}

#[tokio::test]
async fn explicit_plain_keeps_pipe_tables_literal_on_send_and_edit() {
    let server = MockServer::start().await;
    mount_ok_true(&server, "/sendMessageDraft").await;
    mount_ok_true(&server, "/editMessageText").await;
    mount_sent_ids(&server, &[101, 102]).await;
    let adapter = draft_adapter(server.uri(), true);
    let table = "| A | B |\n|---|---|\n| 1 | 2 |";
    for fallback in [false, true] {
        if fallback {
            adapter.remember_draft_fallback("300", Some(12));
        }
        let mut session = adapter.start_draft_stream(
            "300:12",
            TelegramDraftStreamConfig {
                parse_mode: Some(ParseMode::Plain),
                ..immediate_config()
            },
        );
        assert!(session.update(table).await.unwrap());
        if fallback {
            assert!(session.update("\n| 3 | 4 |").await.unwrap());
        }
        session.finish().await.unwrap();
    }
    assert!(requests_for(&server, "/sendRichMessage").await.is_empty());
    let sends = requests_for(&server, "/sendMessage").await;
    assert_eq!(sends.len(), 2);
    for body in sends {
        assert_eq!(body["text"], table);
        assert_eq!(body["message_thread_id"], 12);
        assert!(body.get("parse_mode").is_none());
    }
    let edits = requests_for(&server, "/editMessageText").await;
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["text"], format!("{table}\n| 3 | 4 |"));
    assert_eq!(edits[0]["message_thread_id"], 12);
    assert!(edits[0].get("parse_mode").is_none());
}

#[tokio::test]
async fn edit_fallback_splits_long_final_and_propagates_real_edit_errors() {
    let server = MockServer::start().await;
    mount_sent_ids(&server, &[401, 402, 501]).await;
    mount_json_once(
        &server,
        "/editMessageText",
        200,
        serde_json::json!({ "ok": true, "result": true }),
    )
    .await;
    mount_status_once(&server, "/editMessageText", 500, "edit failed").await;

    let mut adapter = draft_adapter(server.uri(), false);
    adapter.config.reply_to_mode = "all".into();
    adapter.remember_draft_fallback("300", None);
    let mut long_session = adapter.start_draft_stream(
        "300",
        TelegramDraftStreamConfig {
            reply_to_message_id: Some(55),
            ..immediate_config()
        },
    );
    let full = format!("{}\n{}", "x".repeat(3000), "y".repeat(2000));
    assert!(long_session.update(&full).await.expect("long preview"));
    let long_outcome = long_session
        .finish()
        .await
        .expect("long edit + continuation");
    assert_eq!(long_outcome.message_ids, vec![401, 402]);
    let sends = requests_for(&server, "/sendMessage").await;
    assert_eq!(sends.len(), 2);
    assert!(sends.iter().all(|body| body["reply_to_message_id"] == 55));

    let mut err_session = adapter.start_draft_stream(
        "300",
        TelegramDraftStreamConfig {
            parse_mode: Some(ParseMode::Html),
            ..immediate_config()
        },
    );
    assert_ne!(long_session.draft_id(), err_session.draft_id());
    assert!(err_session.update("first").await.expect("preview"));
    assert!(err_session.update(" second").await.is_err());
    assert_eq!(requests_for(&server, "/editMessageText").await.len(), 2);
}

#[tokio::test]
async fn buffer_cap_and_past_limit_preview_suppression_prevent_redundant_calls() {
    let server = MockServer::start().await;
    mount_ok_true(&server, "/sendMessageDraft").await;
    mount_sent_ids(&server, &[601, 602, 701, 702]).await;

    let adapter = draft_adapter(server.uri(), false);
    let capped_cfg = TelegramDraftStreamConfig {
        max_accumulated_bytes: 5,
        ..immediate_config()
    };
    let mut capped = adapter.start_draft_stream("400", capped_cfg);
    assert!(capped.update("12345").await.expect("exact cap fits"));
    assert!(capped.update("6").await.is_err());
    assert_eq!(capped.accumulated(), "12345");

    let mut native = adapter.start_draft_stream("401", immediate_config());
    assert!(native
        .update(&"a".repeat(MAX_MESSAGE_LENGTH))
        .await
        .expect("4096 draft"));
    assert!(!native.update("extra").await.expect("suppressed past 4096"));
    assert!(!native.flush().await.expect("flush suppressed past 4096"));
    assert_eq!(
        native.finish().await.expect("native finish").message_ids,
        vec![601, 602]
    );
    assert_eq!(requests_for(&server, "/sendMessageDraft").await.len(), 2);

    adapter.remember_draft_fallback("402", None);
    let mut edit = adapter.start_draft_stream("402", immediate_config());
    assert!(edit
        .update(&"x".repeat(MAX_MESSAGE_LENGTH))
        .await
        .expect("4096 preview"));
    assert!(!edit
        .update("tail")
        .await
        .expect("edit suppressed past 4096"));
    let edit_out = edit.finish().await.expect("edit finish skips chunk 0");
    assert_eq!(edit_out.message_ids, vec![701, 702]);
    assert!(requests_for(&server, "/editMessageText").await.is_empty());
}

#[tokio::test]
async fn expanded_markdown_downgrades_to_plain_in_native_and_edit_fallback() {
    let server = MockServer::start().await;
    mount_sent_ids(&server, &[801, 802]).await;
    mount_ok_true(&server, "/editMessageText").await;

    let adapter = draft_adapter(server.uri(), false);
    let md_cfg = TelegramDraftStreamConfig {
        update_interval: Duration::from_secs(60),
        min_delta_chars: 0,
        parse_mode: Some(ParseMode::Markdown),
        ..TelegramDraftStreamConfig::default()
    };
    let raw = "_".repeat(3000);
    let mut native = adapter.start_draft_stream("501", md_cfg);
    assert!(!native.update(&raw).await.expect("buffered"));
    let nat_out = native.finish().await.expect("native plain downgrade");
    assert_eq!(nat_out.message_ids, vec![801]);

    adapter.remember_draft_fallback("502", None);
    let edit_cfg = TelegramDraftStreamConfig {
        parse_mode: Some(ParseMode::Markdown),
        ..immediate_config()
    };
    let mut edit = adapter.start_draft_stream("502", edit_cfg);
    assert!(edit.update(&raw).await.expect("fallback send downgrade"));
    assert!(edit.update("_").await.expect("fallback edit downgrade"));
    assert_eq!(
        edit.finish().await.expect("edit finish").message_ids,
        vec![802]
    );

    let sends = requests_for(&server, "/sendMessage").await;
    assert_eq!(sends.len(), 2);
    assert!(sends.iter().all(|req| req.get("parse_mode").is_none()));
    assert_eq!(sends[0]["text"], raw);
    assert_eq!(sends[1]["text"], raw);
    let edits = requests_for(&server, "/editMessageText").await;
    assert_eq!(edits.len(), 1);
    assert!(edits[0].get("parse_mode").is_none());
    assert_eq!(edits[0]["text"], format!("{raw}_"));
}

#[tokio::test]
async fn effective_chunk_parse_mode_enforces_exact_utf16_boundary() {
    let server = MockServer::start().await;
    let adapter = draft_adapter(server.uri(), false);
    let session = adapter.start_draft_stream("503", immediate_config());

    assert_eq!(
        session.effective_chunk_parse_mode(&"a".repeat(4096), Some("MarkdownV2")),
        Some("MarkdownV2")
    );
    assert_eq!(
        session.effective_chunk_parse_mode(&"a".repeat(4097), Some("MarkdownV2")),
        None
    );
    assert_eq!(
        session.effective_chunk_parse_mode(&"😀".repeat(2048), Some("MarkdownV2")),
        Some("MarkdownV2")
    );
    assert_eq!(
        session.effective_chunk_parse_mode(&"😀".repeat(2049), Some("MarkdownV2")),
        None
    );
}
