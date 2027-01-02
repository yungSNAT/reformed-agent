// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

mod mode_stream_parity_tests {
    use super::*;
    use futures::stream::{self, BoxStream};
    use std::collections::VecDeque;

    struct RetryScriptedProvider {
        stream_replies: Mutex<VecDeque<LlmResponse>>,
        blocking_replies: Mutex<VecDeque<Result<LlmResponse, AgentError>>>,
        stream_calls: std::sync::atomic::AtomicUsize,
        blocking_calls: std::sync::atomic::AtomicUsize,
    }

    impl RetryScriptedProvider {
        fn new(
            stream_replies: Vec<LlmResponse>,
            blocking_replies: Vec<Result<LlmResponse, AgentError>>,
        ) -> Self {
            Self {
                stream_replies: Mutex::new(stream_replies.into()),
                blocking_replies: Mutex::new(blocking_replies.into()),
                stream_calls: std::sync::atomic::AtomicUsize::new(0),
                blocking_calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for RetryScriptedProvider {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            self.blocking_calls.fetch_add(1, Ordering::Relaxed);
            self.blocking_replies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
                .expect("scripted blocking reply")
        }

        fn chat_completion_stream(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            self.stream_calls.fetch_add(1, Ordering::Relaxed);
            let resp = self
                .stream_replies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
                .expect("scripted stream reply");
            let mut chunks = Vec::new();
            if let Some(thinking) = resp.message.reasoning_content {
                chunks.push(Ok(StreamChunk {
                    delta: Some(hermes_core::StreamDelta {
                        content: None,
                        tool_calls: None,
                        extra: Some(serde_json::json!({"thinking": thinking})),
                    }),
                    finish_reason: None,
                    usage: None,
                }));
            }
            chunks.push(Ok(StreamChunk {
                delta: None,
                finish_reason: resp.finish_reason,
                usage: resp.usage,
            }));
            Box::pin(stream::iter(chunks))
        }
    }

    fn make_retry_agent(provider: Arc<RetryScriptedProvider>) -> (AgentLoop, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = AgentConfig {
            model: "test-model".into(),
            hermes_home: Some(dir.path().to_string_lossy().into_owned()),
            skip_memory: true,
            skip_context_files: true,
            max_turns: 4,
            ..Default::default()
        };
        (
            AgentLoop::new(config, Arc::new(ToolRegistry::new()), provider),
            dir,
        )
    }

    fn reasoning_only_reply() -> LlmResponse {
        let mut msg = Message::assistant("");
        msg.reasoning_content = Some("Working through the answer".into());
        LlmResponse {
            message: msg,
            usage: Some(UsageStats {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                ..Default::default()
            }),
            finish_reason: Some("stop".into()),
            model: "test-model".into(),
        }
    }

    fn text_reply(text: &str) -> LlmResponse {
        LlmResponse {
            message: Message::assistant(text),
            usage: Some(UsageStats {
                prompt_tokens: 12,
                completion_tokens: 6,
                total_tokens: 18,
                ..Default::default()
            }),
            finish_reason: Some("stop".into()),
            model: "test-model".into(),
        }
    }

    fn chunk_collector(sink: Arc<Mutex<String>>) -> Box<dyn Fn(StreamChunk) + Send + Sync> {
        Box::new(move |chunk: StreamChunk| {
            if let Some(text) = chunk.delta.and_then(|d| d.content) {
                sink.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_str(&text);
            }
        })
    }

    #[tokio::test]
    async fn streaming_retry_blocking_attempt_emits_whole_reply_to_stream_driver() {
        let provider = Arc::new(RetryScriptedProvider::new(
            vec![reasoning_only_reply()],
            vec![Ok(text_reply("Recovered answer after retry"))],
        ));
        let (agent, _dir) = make_retry_agent(provider.clone());
        let streamed_chunks = Arc::new(Mutex::new(String::new()));
        let deltas = Arc::new(Mutex::new(String::new()));
        let delta_sink = deltas.clone();
        let agent = agent.with_callbacks(AgentCallbacks {
            on_stream_delta: Some(Box::new(move |text| {
                delta_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_str(text);
            })),
            ..AgentCallbacks::default()
        });

        let result = agent
            .run_stream(
                vec![Message::user("hi")],
                None,
                Some(chunk_collector(streamed_chunks.clone())),
            )
            .await
            .expect("streaming run recovers via blocking retry");

        assert_eq!(provider.stream_calls.load(Ordering::Relaxed), 1);
        assert_eq!(provider.blocking_calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            result.messages.last().and_then(|m| m.content.as_deref()),
            Some("Recovered answer after retry")
        );
        assert_eq!(
            *streamed_chunks.lock().unwrap_or_else(|e| e.into_inner()),
            "Recovered answer after retry"
        );
        assert_eq!(
            *deltas.lock().unwrap_or_else(|e| e.into_inner()),
            "Recovered answer after retry"
        );
    }

    #[tokio::test]
    async fn streaming_retry_blocking_error_emits_no_reply_and_returns_error() {
        let provider = Arc::new(RetryScriptedProvider::new(
            vec![reasoning_only_reply()],
            vec![Err(AgentError::Config("fatal retry failure".into()))],
        ));
        let (agent, _dir) = make_retry_agent(provider.clone());
        let streamed_chunks = Arc::new(Mutex::new(String::new()));

        let err = agent
            .run_stream(
                vec![Message::user("hi")],
                None,
                Some(chunk_collector(streamed_chunks.clone())),
            )
            .await
            .expect_err("fatal retry error propagates");

        assert_eq!(provider.stream_calls.load(Ordering::Relaxed), 1);
        assert_eq!(provider.blocking_calls.load(Ordering::Relaxed), 1);
        assert!(err.to_string().contains("fatal retry failure"));
        assert!(streamed_chunks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty());
    }

    fn text_delta(text: &str) -> hermes_core::StreamDelta {
        hermes_core::StreamDelta {
            content: Some(text.to_string()),
            tool_calls: None,
            extra: None,
        }
    }

    fn run_delta_sequence(steps: &[(bool, &str)]) -> (Vec<String>, bool) {
        let emitted = Mutex::new(Vec::<String>::new());
        let raw_emit = |chunk: StreamChunk| {
            if let Some(text) = chunk.delta.and_then(|d| d.content) {
                emitted.lock().unwrap_or_else(|e| e.into_inner()).push(text);
            }
        };
        let mute = AtomicBool::new(false);
        let needs_break = AtomicBool::new(false);
        let scrubber = Mutex::new(StreamingContextScrubber::new());
        for &(set_break, text) in steps {
            if set_break {
                needs_break.store(true, Ordering::Release);
            }
            emit_delta_chunk(
                text_delta(text),
                None,
                None,
                &raw_emit,
                &mute,
                &needs_break,
                &scrubber,
            );
        }
        let got = emitted.lock().unwrap_or_else(|e| e.into_inner()).clone();
        (got, needs_break.load(Ordering::Acquire))
    }

    #[test]
    fn emit_delta_chunk_preserves_reconnect_marker_and_clears_needs_break() {
        let (got, needs_break) = run_delta_sequence(&[
            (true, STREAM_RECONNECT_MARKER),
            (false, "Fresh"),
            (true, "Next"),
        ]);
        assert!(!needs_break);
        assert_eq!(got, vec![STREAM_RECONNECT_MARKER, "Fresh", "\n\nNext"]);
    }

    #[test]
    fn emit_delta_chunk_reconnect_resets_buffered_and_open_scrubber_state() {
        let (got, needs_break) = run_delta_sequence(&[
            (false, "x <"),
            (true, STREAM_RECONNECT_MARKER),
            (false, "Fresh"),
            (false, "<memory-context>\nsecret"),
            (false, STREAM_RECONNECT_MARKER),
            (false, "After"),
        ]);
        assert!(!needs_break);
        assert_eq!(
            got,
            vec![
                "x ",
                STREAM_RECONNECT_MARKER,
                "Fresh",
                STREAM_RECONNECT_MARKER,
                "After",
            ]
        );
    }
}
