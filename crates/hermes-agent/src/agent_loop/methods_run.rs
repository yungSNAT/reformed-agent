// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

impl AgentLoop {
    /// Expands `@file:`, `@folder:`, `@diff` and `@git` references in the user message that
    /// opens this turn, confined to the working folder, for `run` and `run_stream` alike.
    /// Earlier messages stay as the history holds them: text an earlier expansion attached
    /// can itself name a file. In an ACP prompt's parts, only the text parts are expanded.
    async fn expand_context_references(&self, messages: &mut [Message]) {
        if self.config.isolated || self.config.skip_context_references {
            return;
        }
        let Some(msg) = messages.iter_mut().rfind(|m| m.role == MessageRole::User) else {
            return;
        };
        let Some(content) = msg.content.clone() else {
            return;
        };
        if !content.contains('@') {
            return;
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let context_length = self.resolve_effective_context_length().await;
        let expand = |text: String| {
            let cwd = cwd.clone();
            async move {
                let result =
                    preprocess_context_references_async(&text, &cwd, context_length, None).await;
                // The size notice is appended last. Earlier warnings can name files.
                if let Some(warning) = result.warnings.last().filter(|_| result.blocked) {
                    tracing::warn!("{warning}");
                    self.emit_status("lifecycle", warning);
                }
                (result.expanded && result.message != text).then_some(result.message)
            }
        };
        if let Some(mut parts) = crate::provider::parse_acp_multimodal_parts(&content) {
            let mut changed = false;
            for part in &mut parts {
                if part["type"] != "text" {
                    continue;
                }
                let Some(text) = part["text"].as_str() else {
                    continue;
                };
                if let Some(expanded) = expand(text.to_string()).await {
                    part["text"] = Value::String(expanded);
                    changed = true;
                }
            }
            if changed {
                msg.content = Some(format!(
                    "{}{}",
                    crate::provider::ACP_MULTIMODAL_PREFIX,
                    Value::Array(parts)
                ));
            }
        } else if let Some(expanded) = expand(content).await {
            msg.content = Some(expanded);
        }
    }

    /// Resolve the active model's context length, probing any configured local
    /// inference endpoint before falling back to the static lookup table.
    async fn resolve_effective_context_length(&self) -> u64 {
        let provider_key = self
            .config
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| self.config.model.split_once(':').map(|(p, _)| p.trim()));
        let Some(provider_key) = provider_key else {
            return get_model_context_length(&self.config.model);
        };
        let endpoint = self.config.runtime_providers.get(provider_key).or_else(|| {
            self.config
                .runtime_providers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(provider_key))
                .map(|(_, v)| v)
        });
        if let Some(override_ctx) =
            endpoint.and_then(|cfg| cfg.model_context_override(provider_key, &self.config.model))
        {
            return override_ctx;
        }
        if !hermes_intelligence::is_local_inference_provider(provider_key) {
            return get_model_context_length(&self.config.model);
        }
        let Some(base_url) = endpoint.and_then(|cfg| cfg.base_url.as_deref()) else {
            return get_model_context_length(&self.config.model);
        };
        let api_key = self
            .resolve_runtime_api_key_with_source(provider_key, None, None)
            .map(|(key, _)| key);
        hermes_intelligence::resolve_context_length_for_endpoint(
            &self.config.model,
            Some(base_url),
            api_key.as_deref(),
        )
        .await
    }

    /// Run the agent loop (non-streaming).
    ///
    /// Sends the initial messages to the LLM, then iteratively:
    /// - Executes any tool calls the LLM makes
    /// - Feeds results back as tool messages
    /// - Stops when the LLM responds without tool calls, or max turns exceeded
    pub async fn run(
        &self,
        messages: Vec<Message>,
        tools: Option<Vec<ToolSchema>>,
    ) -> Result<AgentResult, AgentError> {
        let _cache_use = tool_result_prune::CacheUse::new(self.config.session_id.as_deref());
        self.cancel_cache_keep_alive();
        let _budget_lock = self.restore_session_budget()?;
        if let Some(refused) = self.session_cap_refusal(&messages) {
            return Ok(refused);
        }
        let result =
            Self::complete_memory_flush(self.run_unified(messages, tools, RunMode::Blocking)).await;
        self.note_sub_agent_results_delivered(&result);
        if result.is_ok() {
            self.arm_cache_keep_alive();
        }
        result
    }

    /// The result of a run refused before any request because earlier runs
    /// of this session already spent `max_cost_usd`; `None` when it may start.
    fn session_cap_refusal(&self, messages: &[Message]) -> Option<AgentResult> {
        let limit = self.config.max_cost_usd?;
        let spent = self.session_spent_usd();
        (spent >= limit).then(|| {
            let mut messages = messages.to_vec();
            messages.push(Message::system(format!(
                "Cost guard tripped: session spend ${spent:.4} reached max_cost_usd ${limit:.4} before this run. Not starting."
            )));
            AgentResult {
                messages,
                session_cost_usd: Some(0.0),
                ..AgentResult::default()
            }
        })
    }
}

#[cfg(test)]
mod local_probe_methods_run_tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn resolve_effective_context_length_probes_configured_local_runtime_provider() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local mock llama.cpp server");
        let addr = listener.local_addr().expect("mock local_addr");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept probe");
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let body = r#"{"n_ctx": 12288, "model_alias": "unknown-gguf"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = reader.get_mut().write_all(resp.as_bytes()).await;
        });

        let mut cfg = AgentConfig {
            model: "LLAMA-CPP:unknown-gguf".to_string(),
            provider: None,
            ..AgentConfig::default()
        };
        cfg.runtime_providers.insert(
            "llama-cpp".to_string(),
            RuntimeProviderConfig {
                base_url: Some(format!("http://{addr}/v1")),
                api_key: Some("local-no-key".to_string()),
                ..RuntimeProviderConfig::default()
            },
        );
        let provider = crate::provider::OpenAiProvider::new("unused-key");
        let agent = AgentLoop::new(cfg, Default::default(), std::sync::Arc::new(provider));

        assert_eq!(agent.resolve_effective_context_length().await, 12_288);
        let _ = server.await;

        // Without a configured base_url, falls back to the static lookup table.
        let static_cfg = AgentConfig {
            model: "unknown-static-model".to_string(),
            provider: Some("llama-cpp".to_string()),
            ..AgentConfig::default()
        };
        let static_agent = AgentLoop::new(
            static_cfg,
            Default::default(),
            std::sync::Arc::new(crate::provider::OpenAiProvider::new("unused-key")),
        );
        assert_eq!(
            static_agent.resolve_effective_context_length().await,
            get_model_context_length("unknown-static-model")
        );

        // Cloud or generic provider slugs bypass probing even if pointed at a loopback URL.
        let mut cloud_cfg = AgentConfig {
            model: "openai:unknown-static-model".to_string(),
            provider: Some("openai".to_string()),
            ..AgentConfig::default()
        };
        cloud_cfg.runtime_providers.insert(
            "openai".to_string(),
            RuntimeProviderConfig {
                base_url: Some("http://127.0.0.1:9/v1".to_string()),
                ..RuntimeProviderConfig::default()
            },
        );
        let cloud_agent = AgentLoop::new(
            cloud_cfg,
            Default::default(),
            std::sync::Arc::new(crate::provider::OpenAiProvider::new("unused-key")),
        );
        assert_eq!(
            cloud_agent.resolve_effective_context_length().await,
            get_model_context_length("openai:unknown-static-model")
        );

        // Explicit `model_context_windows` override wins over probing and static defaults.
        let mut override_cfg = AgentConfig {
            model: "llama-cpp:override-gguf".to_string(),
            provider: Some("llama-cpp".to_string()),
            ..AgentConfig::default()
        };
        override_cfg.runtime_providers.insert(
            "llama-cpp".to_string(),
            RuntimeProviderConfig {
                base_url: Some("http://127.0.0.1:9/v1".to_string()),
                model_context_windows: std::collections::HashMap::from([
                    ("override-gguf".to_string(), 4_096),
                    ("llama-cpp:zero-gguf".to_string(), 0),
                    ("qwen2.5:7b".to_string(), 16_384),
                ]),
                ..RuntimeProviderConfig::default()
            },
        );
        let override_agent = AgentLoop::new(
            override_cfg.clone(),
            Default::default(),
            std::sync::Arc::new(crate::provider::OpenAiProvider::new("unused-key")),
        );
        assert_eq!(
            override_agent.resolve_effective_context_length().await,
            4_096
        );

        let mut zero_cfg = override_cfg.clone();
        zero_cfg.model = "zero-gguf".to_string();
        let zero_agent = AgentLoop::new(
            zero_cfg,
            Default::default(),
            std::sync::Arc::new(crate::provider::OpenAiProvider::new("unused-key")),
        );
        assert_eq!(zero_agent.resolve_effective_context_length().await, 1);

        let mut tagged_cfg = override_cfg;
        tagged_cfg.model = "qwen2.5:7b".to_string();
        let tagged_agent = AgentLoop::new(
            tagged_cfg,
            Default::default(),
            std::sync::Arc::new(crate::provider::OpenAiProvider::new("unused-key")),
        );
        assert_eq!(
            tagged_agent.resolve_effective_context_length().await,
            16_384
        );

        // No provider configured returns the static fallback without panicking.
        let bare_agent = AgentLoop::new(
            AgentConfig {
                model: "bare-unknown-model".to_string(),
                provider: None,
                ..AgentConfig::default()
            },
            Default::default(),
            std::sync::Arc::new(crate::provider::OpenAiProvider::new("unused-key")),
        );
        assert_eq!(
            bare_agent.resolve_effective_context_length().await,
            get_model_context_length("bare-unknown-model")
        );
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "methods_run_coverage_gen.rs"]
mod coverage_gen_agent_loop_methods_run;
