//! A request the model refuses as too long is compacted and sent once more.

use super::*;
use crate::memory_manager::{MemoryManager, MemoryProviderPlugin};
use futures::stream::{self, BoxStream, StreamExt};

const REFUSAL: &str = "API error 400 Bad Request: maximum context length is 32768 tokens";

/// A model that refuses requests over `limit` characters.
struct SmallModel {
    limit: usize,
    refuse: fn() -> AgentError,
    /// Chunks a stream emits before the refusal.
    before_refusal: Vec<StreamChunk>,
    /// Whether the first reply is cut at the output limit.
    cut_first: bool,
    /// The size of each request.
    requests: Mutex<Vec<usize>>,
}

impl SmallModel {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            refuse: || AgentError::LlmApi(REFUSAL.into()),
            before_refusal: Vec::new(),
            cut_first: false,
            requests: Mutex::default(),
        }
    }

    fn reply(&self, messages: &[Message]) -> Result<LlmResponse, AgentError> {
        let text = messages.iter().filter_map(|m| m.content.as_deref());
        let size = text.map(str::len).sum();
        let mut requests = self.requests.lock().unwrap();
        requests.push(size);
        let (text, reason) = if self.cut_first && requests.len() == 1 {
            ("Part one", "length")
        } else if size > self.limit {
            return Err((self.refuse)());
        } else {
            ("by the mill", "stop")
        };
        Ok(LlmResponse {
            message: Message::assistant(text),
            usage: None,
            model: "small".into(),
            finish_reason: Some(reason.into()),
        })
    }
}

fn text_chunk(text: &str) -> StreamChunk {
    StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: Some(text.into()),
            tool_calls: None,
            extra: None,
        }),
        finish_reason: None,
        usage: None,
    }
}

#[async_trait::async_trait]
impl LlmProvider for SmallModel {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.reply(messages)
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        let chunks = match self.reply(messages) {
            Ok(reply) => vec![
                Ok(text_chunk(
                    reply.message.content.as_deref().unwrap_or_default(),
                )),
                Ok(StreamChunk {
                    delta: None,
                    finish_reason: reply.finish_reason,
                    usage: None,
                }),
            ],
            Err(refusal) => self
                .before_refusal
                .clone()
                .into_iter()
                .map(Ok)
                .chain([Err(refusal)])
                .collect(),
        };
        stream::iter(chunks).boxed()
    }
}

/// About 108,000 characters, under the 160,000 that start compaction by themselves.
fn long_chat() -> Vec<Message> {
    let turn = |i: usize| {
        [
            Message::user(format!("heron question {i} {}", "x".repeat(5_000))),
            Message::assistant(format!("willow answer {i} {}", "y".repeat(4_000))),
        ]
    };
    let mut chat: Vec<Message> = (0..12).flat_map(turn).collect();
    chat.push(Message::user("and the kingfisher"));
    chat
}

fn agent_for(model: &Arc<SmallModel>, home: &tempfile::TempDir) -> AgentLoop {
    let config = AgentConfig {
        hermes_home: Some(home.path().to_string_lossy().into_owned()),
        isolated: true,
        code_index_enabled: false,
        ..AgentConfig::default()
    };
    AgentLoop::new(config, Arc::new(ToolRegistry::new()), model.clone())
}

async fn run(
    agent: &AgentLoop,
    chat: Vec<Message>,
    streaming: bool,
) -> Result<AgentResult, AgentError> {
    if streaming {
        agent.run_stream(chat, None, Some(Box::new(|_| {}))).await
    } else {
        agent.run(chat, None).await
    }
}

fn reply_of(result: &AgentResult) -> Option<&str> {
    result.messages.last().and_then(|m| m.content.as_deref())
}

#[tokio::test]
async fn a_refused_request_is_compacted_and_sent_once_more() {
    let refusals: [fn() -> AgentError; 2] = [
        || AgentError::LlmApi(REFUSAL.into()),
        || AgentError::ContextTooLong,
    ];
    for streaming in [false, true] {
        for refuse in refusals {
            let home = tempfile::tempdir().unwrap();
            let model = Arc::new(SmallModel {
                refuse,
                ..SmallModel::new(60_000)
            });
            let result = run(&agent_for(&model, &home), long_chat(), streaming)
                .await
                .expect("the compacted request is answered");

            assert_eq!(reply_of(&result), Some("by the mill"));
            assert_eq!(model.requests.lock().unwrap().len(), 2);
            assert_eq!(result.compressed_transcripts.len(), 1);
            assert!(result.compressed_transcripts[0].contains(&long_chat()[0]));
            assert!(!result.messages.contains(&long_chat()[0]));
        }
    }
}

#[tokio::test]
async fn a_refusal_that_compaction_cannot_help_is_returned() {
    for streaming in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let model = Arc::new(SmallModel::new(0));
        let chat = vec![Message::user("and the kingfisher")];
        let err = run(&agent_for(&model, &home), chat, streaming)
            .await
            .expect_err("nothing to compact");

        assert!(err.to_string().contains(REFUSAL), "{err}");
        assert_eq!(model.requests.lock().unwrap().len(), 1);

        let typed_model = Arc::new(SmallModel {
            refuse: || AgentError::ContextTooLong,
            ..SmallModel::new(0)
        });
        let typed_err = run(
            &agent_for(&typed_model, &home),
            vec![Message::user("and the kingfisher")],
            streaming,
        )
        .await
        .expect_err("uncompactable typed ContextTooLong should return directly");
        assert!(
            matches!(typed_err, AgentError::ContextTooLong),
            "{typed_err}"
        );
        assert_eq!(typed_model.requests.lock().unwrap().len(), 1);
    }
}

/// Adds a note at each compaction, which pushes one more message out of the recent ones.
struct NoteTaker;

impl MemoryProviderPlugin for NoteTaker {
    fn name(&self) -> &str {
        "note-taker"
    }

    fn on_pre_compress(&self, _messages: &[Value]) -> String {
        "The heron nests by the mill.".into()
    }
}

#[tokio::test]
async fn a_compacted_request_refused_again_is_not_compacted_twice() {
    for streaming in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let model = Arc::new(SmallModel::new(0));
        let mut memory = MemoryManager::new();
        memory.add_provider(Arc::new(NoteTaker));
        let agent = agent_for(&model, &home).with_memory(Arc::new(Mutex::new(memory)));
        // A second compaction would shorten these answers.
        let mut chat = long_chat();
        let question = chat.len() - 1;
        chat.splice(
            question..question,
            [1, 2, 3].map(|_| Message::assistant("z".repeat(4_000))),
        );
        let err = run(&agent, chat, streaming)
            .await
            .expect_err("still too long");

        assert!(err.to_string().contains(REFUSAL), "{err}");
        assert_eq!(model.requests.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn a_refusal_after_shown_output_is_not_retried() {
    let thinking_chunk = StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: None,
            tool_calls: None,
            extra: Some(serde_json::json!({"thinking": "weighing options"})),
        }),
        finish_reason: None,
        usage: None,
    };
    let tool_chunk = StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: None,
            tool_calls: Some(vec![hermes_core::ToolCallDelta {
                index: 0,
                id: Some("call_1".into()),
                function: Some(hermes_core::FunctionCallDelta {
                    name: Some("read_file".into()),
                    arguments: None,
                }),
                extra_content: None,
            }]),
            extra: None,
        }),
        finish_reason: None,
        usage: None,
    };
    for chunk in [text_chunk("by the"), thinking_chunk, tool_chunk] {
        let home = tempfile::tempdir().unwrap();
        let model = Arc::new(SmallModel {
            before_refusal: vec![chunk],
            ..SmallModel::new(60_000)
        });
        let err = run(&agent_for(&model, &home), long_chat(), true)
            .await
            .expect_err("a retry would duplicate output already emitted");

        assert!(err.to_string().contains(REFUSAL), "{err}");
        assert_eq!(model.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_refusal_after_scrubbed_only_or_empty_thinking_still_retries() {
    let empty_thinking = StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: None,
            tool_calls: Some(Vec::new()),
            extra: Some(serde_json::json!({"thinking": ""})),
        }),
        finish_reason: None,
        usage: None,
    };
    let scrubbed = text_chunk("<memory-context>\ninternal note\n</memory-context>");
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(SmallModel {
        before_refusal: vec![empty_thinking, scrubbed],
        ..SmallModel::new(60_000)
    });
    let result = run(&agent_for(&model, &home), long_chat(), true)
        .await
        .expect("nothing visible was shown before the refusal");

    assert_eq!(reply_of(&result), Some("by the mill"));
    assert_eq!(model.requests.lock().unwrap().len(), 2);

    let thinking_then_reconnect = vec![
        StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: None,
                tool_calls: None,
                extra: Some(serde_json::json!({"thinking": "draft"})),
            }),
            finish_reason: None,
            usage: None,
        },
        text_chunk(STREAM_RECONNECT_MARKER),
    ];
    let reconnect_model = Arc::new(SmallModel {
        before_refusal: thinking_then_reconnect,
        ..SmallModel::new(60_000)
    });
    let result = run(&agent_for(&reconnect_model, &home), long_chat(), true)
        .await
        .expect("reconnect marker clears prior stream state");
    assert_eq!(reply_of(&result), Some("by the mill"));
    assert_eq!(reconnect_model.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn another_failure_does_not_compact_a_long_chat() {
    const OTHER: &str = "API error 400: fixture request rejected";
    for streaming in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let model = Arc::new(SmallModel {
            refuse: || AgentError::LlmApi(OTHER.into()),
            ..SmallModel::new(60_000)
        });
        let err = run(&agent_for(&model, &home), long_chat(), streaming)
            .await
            .expect_err("not about the size");

        assert!(err.to_string().contains(OTHER), "{err}");
        assert_eq!(model.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_refusal_for_the_rest_of_a_cut_reply_keeps_the_text_and_the_chat() {
    for streaming in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let model = Arc::new(SmallModel {
            cut_first: true,
            ..SmallModel::new(60_000)
        });
        let result = run(&agent_for(&model, &home), long_chat(), streaming)
            .await
            .expect("the text so far is kept");

        assert!(reply_of(&result).is_some_and(|text| text.starts_with("Part one")));
        assert_eq!(model.requests.lock().unwrap().len(), 2);
        assert!(result.compressed_transcripts.is_empty());
        assert!(result.messages.contains(&long_chat()[0]));
    }
}
