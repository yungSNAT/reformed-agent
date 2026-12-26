// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Parity contract tests for `is_local_endpoint` across local container,
//! loopback, private, IPv6 and remote endpoint URLs.

use hermes_intelligence::model_metadata::is_local_endpoint;

#[test]
fn classic_local_addresses_and_container_hosts_are_local() {
    for url in [
        "http://localhost:11434",
        "http://127.0.0.1:8080",
        "http://0.0.0.0:5000",
        "http://[::1]:11434",
        "::1",
        "http://[fe80::1]:11434",
        "http://[fd00::1]:11434",
        "http://192.168.1.100:8000",
        "http://10.0.0.5:1234",
        "http://172.17.0.1:11434",
        "http://169.254.1.1:8080",
        "http://host.docker.internal:11434",
        "http://host.containers.internal:11434",
        "http://host.lima.internal:11434",
    ] {
        assert!(is_local_endpoint(url), "expected local endpoint: {url}");
    }
}

#[test]
fn remote_domains_and_public_ipv6_addresses_are_not_local() {
    for url in [
        "https://api.openai.com",
        "https://openrouter.ai/api",
        "https://api.anthropic.com",
        "https://evil.docker.internal.example.com",
        "https://evil.lima.internal.example.com",
        "https://[2606:4700:4700::1111]/v1",
        "[127.0.0.1]",
        "2001:db8::zzzz",
    ] {
        assert!(!is_local_endpoint(url), "expected remote endpoint: {url}");
    }
}
