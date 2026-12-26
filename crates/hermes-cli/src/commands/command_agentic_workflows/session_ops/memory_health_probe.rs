// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

/// Outcome of one ContextLattice health request, with the address already redacted.
struct MemoryHealthProbe {
    base_url: String,
    healthy: bool,
    detail: String,
}

async fn probe_memory_health() -> MemoryHealthProbe {
    let raw_url = std::env::var("CONTEXTLATTICE_ORCHESTRATOR_URL")
        .ok()
        .or_else(|| std::env::var("MEMMCP_ORCHESTRATOR_URL").ok())
        .unwrap_or_else(|| "http://127.0.0.1:8075".to_string());
    let base_url = hermes_core::redact_base_url(&raw_url);
    let result: Result<reqwest::Response, reqwest::Error> = async {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()?;
        let health_url = format!("{}/health", raw_url.trim_end_matches('/'));
        client.get(health_url).send().await
    }
    .await;
    let (healthy, detail) = match result {
        Ok(resp) if resp.status().is_success() => (true, format!("{base_url}/health")),
        Ok(resp) => (false, format!("{base_url}/health status={}", resp.status())),
        Err(err) => {
            let err = truncate_chars(&err.without_url().to_string(), 120);
            (false, format!("{base_url}/health error={err}"))
        }
    };
    MemoryHealthProbe {
        base_url,
        healthy,
        detail,
    }
}
