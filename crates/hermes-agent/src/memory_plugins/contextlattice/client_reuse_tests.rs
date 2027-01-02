// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::*;
use crate::memory_plugins::honcho::client_reuse_tests::{
    spawn_keepalive_json_server, spawn_slow_server,
};

fn test_lattice_cfg(orchestrator_url: String, timeout_secs: f64) -> ContextLatticeConfig {
    ContextLatticeConfig {
        orchestrator_url,
        project: "hermes-agent-rs".to_string(),
        topic_path: "runbooks/hermes".to_string(),
        agent_id: "hermes_agent_rs".to_string(),
        timeout_secs,
        include_grounding: true,
        include_retrieval_debug: true,
        default_retrieval_mode: "balanced".to_string(),
        default_file_name: "notes/hermes-agent.md".to_string(),
        pressure_aware: false,
        pressure_pending_threshold: 12,
        pressure_cooldown_threshold: 3,
        pressure_status_ttl_secs: 2.5,
        pressure_fast_sources: Vec::new(),
        pressure_force_fast_mode: false,
        pressure_force_fast_prefetch: false,
        api_key: None,
    }
}

#[test]
fn contextlattice_reuses_keepalive_pool_and_honors_per_request_timeouts() {
    let (base_url, accepts, stop) = spawn_keepalive_json_server();
    let cfg = test_lattice_cfg(base_url, 5.0);

    for idx in 0..10 {
        let get_val = ContextLatticeMemoryPlugin::send_no_body(&cfg, Method::GET, "/v1/info")
            .expect("get ok");
        assert_eq!(get_val["ok"], true);
        let post_val = ContextLatticeMemoryPlugin::send_json(
            &cfg,
            Method::POST,
            "/memory/search",
            &json!({"query": format!("q-{idx}")}),
        )
        .expect("post ok");
        assert_eq!(post_val["ok"], true);
    }
    assert!(
        accepts.load(Ordering::Relaxed) < 20,
        "shared client should reuse keep-alive connections across 20 requests"
    );

    let (slow_addr, slow_server) = spawn_slow_server(Duration::from_millis(400));
    let short_cfg = test_lattice_cfg(format!("http://{slow_addr}/hidden"), 0.12);
    let err = ContextLatticeMemoryPlugin::send_no_body(&short_cfg, Method::GET, "/slow")
        .expect_err("short per-request timeout must fail");
    assert!(
        err.contains(&format!(
            "ContextLattice request GET http://{slow_addr}/<redacted>/slow failed"
        )),
        "{err}"
    );
    slow_server.join().expect("join slow");

    let after = ContextLatticeMemoryPlugin::send_no_body(&cfg, Method::GET, "/after")
        .expect("longer timeout request succeeds on shared client");
    assert_eq!(after["ok"], true);
    stop.store(true, Ordering::Relaxed);
}
