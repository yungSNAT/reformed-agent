// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::path::Path;

use serde_json::{json, Value};

use super::*;
use crate::app::tests::build_minimal_test_app;

/// A record as the orchestrator writes it for a sub-agent that `parent` started.
pub(crate) fn sub_agent_record(parent: &str, status: &str, started_at: Timestamp) -> Value {
    json!({
        "sub_agent_id": "subagent-fixture",
        "parent_session_id": parent,
        "task": "Check the fixtures",
        "depth": 1,
        "max_depth": 2,
        "status": status,
        "started_at": started_at.to_string(),
        "total_turns": 0,
        "delivered": false,
    })
}

pub(crate) fn save_sub_agent(app: &App, name: &str, record: &Value) {
    let dir = app.state_root.join("subagents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), record.to_string()).unwrap();
}

fn set_written(app: &App, name: &str, written: Timestamp) {
    let path = app.state_root.join("subagents").join(name);
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(written.into()).unwrap();
}

fn pad_to(path: &Path, bytes: usize) {
    let mut body = std::fs::read(path).unwrap();
    body.resize(bytes, b' ');
    std::fs::write(path, body).unwrap();
}

#[test]
fn only_sub_agents_that_can_be_running_for_this_chat_are_counted() {
    if !crate::isolated_test_profile::enter(
        "app::sub_agents::tests::only_sub_agents_that_can_be_running_for_this_chat_are_counted",
    ) {
        return;
    }
    let mut app = build_minimal_test_app();
    assert_eq!(app.active_subagent_count(), 0);

    let now = Timestamp::from_second(Timestamp::now().as_second()).unwrap();
    let ago = |seconds| now - SignedDuration::from_secs(seconds);
    app.process_started_at = ago(300);
    let chat = app.session_id.clone();
    let nested = format!("{chat}::subagent-fixture");
    let save = |name: &str, parent: &str, status: &str, seconds: i64| {
        save_sub_agent(&app, name, &sub_agent_record(parent, status, ago(seconds)));
    };
    save("crashed.json", &chat, "started", 301);
    save("other-chat.json", "other", "started", 10);
    save("similar-chat.json", &format!("{chat}-2"), "started", 10);
    for status in ["completed", "failed", "cancelled", "timeout"] {
        save(&format!("{status}.json"), &chat, status, 10);
    }
    save("note.txt", &chat, "started", 10);
    save("too-long.json", &chat, "started", 10);
    let dir = app.state_root.join("subagents");
    pad_to(&dir.join("too-long.json"), 16 * 1024 * 1024 + 1);
    save("left-over.json", &chat, "started", 10);
    set_written(&app, "left-over.json", ago(301));
    std::fs::write(dir.join("malformed.json"), "{incomplete").unwrap();
    std::fs::write(dir.join("no-chat.json"), r#"{"status":"started"}"#).unwrap();
    std::fs::create_dir(dir.join("folder.json")).unwrap();
    assert_eq!(app.active_subagent_count(), 0);

    save("own.json", &chat, "started", 10);
    set_written(&app, "own.json", ago(300));
    assert_eq!(app.active_subagent_count(), 1);
    save("nested.json", &nested, "started", 10);
    assert_eq!(app.active_subagent_count(), 2);
    save("longest.json", &chat, "started", 10);
    pad_to(&dir.join("longest.json"), 16 * 1024 * 1024);
    assert_eq!(app.active_subagent_count(), 3);

    save("own.json", &chat, "completed", 10);
    assert_eq!(app.active_subagent_count(), 2);
    app.session_id = "other".to_string();
    assert_eq!(app.active_subagent_count(), 1);
}

#[test]
fn a_sub_agent_started_after_the_clock_was_set_back_is_counted() {
    if !crate::isolated_test_profile::enter(
        "app::sub_agents::tests::a_sub_agent_started_after_the_clock_was_set_back_is_counted",
    ) {
        return;
    }
    let mut app = build_minimal_test_app();
    let now = Timestamp::now();
    let ago = |seconds| now - SignedDuration::from_secs(seconds);
    // The process has run for 30 seconds, and its clock was an hour fast when it started.
    app.process_started_at = ago(30 - 3_600);
    app.process_clock -= std::time::Duration::from_secs(30);
    for (name, seconds) in [("crashed.json", 50), ("own.json", 10)] {
        let record = sub_agent_record(&app.session_id, "started", ago(seconds));
        save_sub_agent(&app, name, &record);
        set_written(&app, name, ago(seconds));
    }
    assert_eq!(app.active_subagent_count(), 1);
    let records = SubAgentRecords::of(&app);
    let running = records.read(Timestamp::UNIX_EPOCH).into_iter();
    let running: Vec<_> = running
        .filter(|record| records.is_running(record, now))
        .map(|record| record.started_at)
        .collect();
    assert_eq!(running, [ago(10)]);
}

#[test]
fn a_sub_agent_runs_from_the_start_of_the_process_to_a_minute_past_its_limit() {
    let start = Timestamp::from_second(1_000_000).unwrap();
    let records = SubAgentRecords {
        dir: PathBuf::new(),
        session_id: "chat".to_string(),
        process_started_at: start,
    };
    let instant = SignedDuration::from_nanos(1);
    let limit = SignedDuration::from_secs(660);
    for (started_at, now, running) in [
        (start, start, true),
        (start, start + limit, true),
        (start, start + limit + instant, false),
        (start - instant, start, false),
        // The clock was set back.
        (start + limit, start, true),
    ] {
        let record = sub_agent_record("chat", "started", started_at);
        let record = serde_json::from_value(record).unwrap();
        assert_eq!(
            records.is_running(&record, now),
            running,
            "{started_at} {now}"
        );
    }
}
