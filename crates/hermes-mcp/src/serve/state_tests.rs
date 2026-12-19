use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use hermes_core::sync::MutexExt;
use serde_json::json;

use super::super::{HermesMcpServe, InMemorySessionStore, SessionEntry, MAX_SESSION_SEND_BYTES};
use super::{
    ApprovalStore, EventBridge, PendingApproval, MAX_PENDING_APPROVALS, MAX_RESOLVED_APPROVALS,
    QUEUE_LIMIT,
};
use crate::McpError;

fn mk_approval(id: &str, command: &str) -> PendingApproval {
    PendingApproval {
        id: id.to_string(),
        session_key: "s1".to_string(),
        command: command.to_string(),
        description: "synthetic approval".to_string(),
        created_at: "2026-01-01".to_string(),
    }
}

#[tokio::test(start_paused = true)]
async fn event_bridge_wait_wakes_immediately_without_timer_polling_or_lost_wakeup() {
    let bridge = Arc::new(EventBridge::new());
    let start = tokio::time::Instant::now();
    let waiter = bridge.wait(0, Some("target"), Duration::from_secs(30));
    let producer = async {
        bridge.push("message", "unrelated", HashMap::new());
        tokio::task::yield_now().await;
        bridge.push("message", "target", HashMap::new());
    };
    let (event, ()) = tokio::join!(biased; waiter, producer);
    assert_eq!(start.elapsed(), Duration::ZERO);
    let event = event.expect("matching event should wake waiter immediately");
    assert_eq!(event.session_key, "target");
    assert_eq!(event.cursor, 2);
}

#[tokio::test(start_paused = true)]
async fn event_bridge_wait_handles_zero_huge_and_expiring_timeouts() {
    let bridge = Arc::new(EventBridge::new());

    assert!(bridge.wait(0, None, Duration::ZERO).await.is_none());
    assert!(bridge
        .wait(0, None, Duration::from_millis(15))
        .await
        .is_none());

    let huge_wait = bridge.wait(0, None, Duration::MAX);
    let push_for_huge = async {
        tokio::task::yield_now().await;
        bridge.push("message", "s1", HashMap::new());
    };
    let (huge_event, ()) = tokio::join!(biased; huge_wait, push_for_huge);
    assert_eq!(
        huge_event
            .expect("Duration::MAX wait must not panic")
            .cursor,
        1
    );

    let immediate = bridge
        .wait(0, Some("s1"), Duration::ZERO)
        .await
        .expect("already queued event returns even with zero timeout");
    assert_eq!(immediate.cursor, 1);
}

#[test]
fn event_bridge_ring_buffer_keeps_latest_events_and_monotonic_cursor() {
    let bridge = EventBridge::new();
    assert_eq!(bridge.current_cursor(), 0);
    for idx in 0..(QUEUE_LIMIT + 30) {
        bridge.push("message", &format!("s-{idx}"), HashMap::new());
    }
    assert_eq!(bridge.current_cursor(), (QUEUE_LIMIT + 30) as u64);
    let (events, next) = bridge.poll(0, None, QUEUE_LIMIT + 50);
    assert_eq!(events.len(), QUEUE_LIMIT);
    assert_eq!(events[0].cursor, 31);
    assert_eq!(next, (QUEUE_LIMIT + 30) as u64);
}

#[test]
fn approval_store_caps_pending_and_resolved_ring_buffers_and_updates_in_place() {
    let store = ApprovalStore::new();
    store.add_pending(mk_approval("dup", "first"));
    store.add_pending(mk_approval("dup", "updated"));
    let pending = store.list_pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].command, "updated");

    for idx in 0..(MAX_PENDING_APPROVALS + 25) {
        store.add_pending(mk_approval(&format!("p-{idx}"), "cmd"));
    }
    let pending = store.list_pending();
    assert_eq!(pending.len(), MAX_PENDING_APPROVALS);
    assert_eq!(pending[0].id, "p-25");
    assert_eq!(
        pending[MAX_PENDING_APPROVALS - 1].id,
        format!("p-{}", MAX_PENDING_APPROVALS + 24)
    );

    let resolved_store = ApprovalStore::new();
    for idx in 0..(MAX_RESOLVED_APPROVALS + 25) {
        let id = format!("r-{idx}");
        resolved_store.add_pending(mk_approval(&id, "cmd"));
        let resolved = resolved_store
            .resolve(&id, "allow-once")
            .expect("pending approval resolves");
        assert_eq!(resolved.id, id);
    }
    let resolved = resolved_store.resolved.lock_or_recover();
    assert_eq!(resolved.len(), MAX_RESOLVED_APPROVALS);
    assert_eq!(resolved.front().map(|(id, _)| id.as_str()), Some("r-25"));
    let expected_last = format!("r-{}", MAX_RESOLVED_APPROVALS + 24);
    assert_eq!(
        resolved.back().map(|(id, _)| id.as_str()),
        Some(expected_last.as_str())
    );
}

#[tokio::test]
async fn session_send_rejects_blank_key_and_oversized_messages() {
    let serve = HermesMcpServe::new(Arc::new(InMemorySessionStore::new()));

    for bad_args in [
        json!({"message": "hi"}),
        json!({"session_key": "", "message": "hi"}),
        json!({"session_key": "   \t\n ", "message": "hi"}),
        json!({"session_key": "Alpha-Key"}),
        json!({"session_key": "Alpha-Key", "message": "x".repeat(MAX_SESSION_SEND_BYTES + 1)}),
    ] {
        let err = serve
            .handle_tool_call("session_send", bad_args)
            .await
            .expect_err("invalid session_send arguments must be rejected");
        assert!(matches!(err, McpError::InvalidParams(_)));
    }
    assert_eq!(serve.event_bridge.current_cursor(), 0);

    let max_msg = "m".repeat(MAX_SESSION_SEND_BYTES);
    let sent = serve
        .handle_tool_call(
            "session_send",
            json!({"session_key": "Alpha-Key", "message": max_msg}),
        )
        .await
        .expect("exact MAX_SESSION_SEND_BYTES message succeeds");
    assert_eq!(sent["sent"], json!(true));
    assert_eq!(serve.event_bridge.current_cursor(), 1);
}

#[tokio::test]
async fn session_list_hoists_case_insensitive_search_query() {
    let store = Arc::new(InMemorySessionStore::new());
    for (key, sid, name) in [
        ("Alpha-Key", "sid-1", "Team Standup"),
        ("Beta-Key", "sid-2", "Other Room"),
    ] {
        store.add_session(SessionEntry {
            session_key: key.into(),
            session_id: sid.into(),
            platform: "cli".into(),
            display_name: name.into(),
            updated_at: String::new(),
        });
    }
    let serve = HermesMcpServe::new(store);
    let listed = serve
        .handle_tool_call("session_list", json!({"search": "ALPHA-KEY"}))
        .await
        .expect("case-insensitive key search succeeds");
    assert_eq!(listed["count"], json!(1));
    assert_eq!(listed["sessions"][0]["session_key"], json!("Alpha-Key"));
}
