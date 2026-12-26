// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Where a Qwen sign-in chats when no address is saved. It has a file, and so a process, of its own
//! because it sets the proxy for the whole process.

use hermes_config::{GatewayConfig, LlmProviderConfig};
use hermes_core::Message;
use hermes_provider_runtime::build_provider_with_policy;
use hermes_provider_runtime::local_policy::{CloudEscalationPolicy, CLOUD_ESCALATION_ENV};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpListener;

#[tokio::test]
async fn a_qwen_sign_in_without_a_saved_address_chats_at_alibabas_host() {
    // This stand-in proxy reads where the chat was heading and never answers, so nothing leaves
    // this machine.
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    for name in [
        "NO_PROXY",
        "no_proxy",
        "HERMES_QWEN_BASE_URL",
        CLOUD_ESCALATION_ENV,
    ] {
        std::env::remove_var(name);
    }
    for name in ["HTTPS_PROXY", "https_proxy"] {
        std::env::set_var(name, &proxy_url);
    }
    let mut config = GatewayConfig::default();
    config.llm_providers.insert(
        "qwen-oauth".to_string(),
        LlmProviderConfig {
            api_key: Some("test-key".to_string()),
            ..LlmProviderConfig::default()
        },
    );
    let provider = build_provider_with_policy(
        &config,
        "qwen-oauth:qwen3-coder",
        None,
        CloudEscalationPolicy::Allow,
    );
    let messages = [Message::user("hi")];
    let heading = tokio::select! {
        reply = provider.chat_completion(&messages, &[], None, None, None, None) => {
            panic!("the chat ended without the proxy: {reply:?}")
        }
        line = async {
            let (socket, _) = proxy.accept().await.unwrap();
            BufReader::new(socket).lines().next_line().await.unwrap().unwrap()
        } => line,
    };
    assert_eq!(heading, "CONNECT dashscope.aliyuncs.com:443 HTTP/1.1");
}
