// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Invalid `TERMINAL_MAX_FOREGROUND_TIMEOUT` values fall back to the 600s
//! default. Runs in its own single-test integration binary because it sets a
//! process-wide environment variable.

use std::sync::Arc;

use hermes_core::ToolHandler;
use hermes_environments::local::LocalBackend;
use hermes_tools::TerminalHandler;
use serde_json::json;

#[tokio::test]
async fn invalid_foreground_max_timeout_env_falls_back_to_default_600s() {
    std::env::set_var("TERMINAL_MAX_FOREGROUND_TIMEOUT", "5m");
    let handler = TerminalHandler::new(Arc::new(LocalBackend::new(60, 1 << 20)));

    let err = handler
        .execute(json!({ "command": "echo hi", "timeout": 9999 }))
        .await
        .expect_err("timeout above default 600s cap must be rejected");
    let msg = err.to_string();
    assert!(msg.contains("9999s"), "expected timeout in error: {msg}");
    assert!(
        msg.contains("600s"),
        "expected default 600s fallback: {msg}"
    );
}
