// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The judge sends a task and its output to a model service. A profile that forbids the cloud leaves
//! it one on this computer. One test, as it sets the environment of this process.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

use hermes_eval::adapter::TaskSpec;
use hermes_eval::configured::ConfiguredVerifier;
use hermes_eval::verifier::{VerificationOutcome, Verifier};
use serde_json::json;

/// A judge on this computer that answers one request, and its address.
fn judge() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/v1", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        // The body ends with the last of the messages.
        while !request.ends_with(b"}]}") && !request.ends_with(b"0}") {
            let mut part = [0; 4096];
            let read = stream.read(&mut part).unwrap();
            assert!(read > 0, "the request ended early");
            request.extend_from_slice(&part[..read]);
        }
        let verdict = r#"{"score": 1, "passed": true, "detail": "judged here"}"#;
        let body = json!({"choices": [{"message": {"content": verdict}}]}).to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    address
}

async fn verdict(address: &str, model: &str) -> VerificationOutcome {
    std::env::set_var("HERMES_EVAL_JUDGE_BASE_URL", address);
    std::env::set_var("HERMES_EVAL_JUDGE_MODEL", model);
    let task = TaskSpec {
        task_id: "t".into(),
        category: None,
        instruction: "private".into(),
        context: json!({"judge_prompt": "Check the result"}),
        timeout: Duration::from_secs(10),
    };
    let state = json!({"response": "private"});
    ConfiguredVerifier.verify(&task, &state).await.unwrap()
}

#[tokio::test]
async fn the_judge_stays_on_this_computer_when_the_cloud_is_forbidden() {
    let home = tempfile::tempdir().unwrap();
    let settings = "safety: {cloud_escalation: never}\n";
    std::fs::write(home.path().join("config.yaml"), settings).unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    std::env::set_var("HERMES_EVAL_LLM_JUDGE", "1");
    std::env::set_var("HERMES_EVAL_JUDGE_API_KEY", "fixture");
    for key in ["HERMES_CLOUD_ESCALATION", "HERMES_MANAGED_DIR"] {
        std::env::remove_var(key);
    }

    for (address, model) in [
        ("http://192.0.2.1:9", "gemma4"),
        ("http://127.0.0.1:9", "gpt-oss:20b-cloud"),
    ] {
        let refused = verdict(address, model).await;
        assert_eq!(refused.metadata, json!({"judge": "fallback_heuristic"}));
        let detail = refused.detail.unwrap();
        assert!(detail.contains("nothing was sent"), "{detail}");
        assert!(detail.contains("safety.cloud_escalation"), "{detail}");
    }

    let judged = verdict(&judge(), "gemma4").await;
    assert_eq!(judged.detail.as_deref(), Some("judged here"));
}
