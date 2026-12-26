// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Machine-readable query records. Tool arguments and results stay out of the stream.
use hermes_agent::AgentCallbacks;
use hermes_app_runtime::NoninteractiveQueryOutcome;
use serde_json::{json, Value};
use std::io::{self, Write};
use std::sync::{Arc, OnceLock};

fn write_record(record: Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{record}")?;
    out.flush()
}

pub(super) fn tool_events(failure: Arc<OnceLock<io::Error>>) -> AgentCallbacks {
    // Callbacks cannot return an error. Keep the first one so the caller cannot
    // report success after losing part of the stream.
    let emit = move |kind: &str, name: &str| {
        if failure.get().is_none() {
            if let Err(err) = write_record(json!({"type": kind, "name": name})) {
                let _ = failure.set(err);
            }
        }
    };
    let start = emit.clone();
    AgentCallbacks {
        on_tool_start: Some(Box::new(move |name, _| start("tool_start", name))),
        on_tool_complete: Some(Box::new(move |name, _| emit("tool_complete", name))),
        ..Default::default()
    }
}

pub(super) fn write_result(outcome: &NoninteractiveQueryOutcome, exit_code: i32) -> io::Result<()> {
    let result = &outcome.result;
    write_record(json!({
        "type": "result",
        "reply": outcome.reply,
        "model": outcome.active_model,
        "turns": result.total_turns,
        "finished_naturally": result.finished_naturally,
        "interrupted": result.interrupted,
        "usage": result.usage,
        "session_cost_usd": result.session_cost_usd,
        "exit_code": exit_code,
    }))
}
