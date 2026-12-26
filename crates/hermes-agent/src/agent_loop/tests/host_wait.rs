// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::stream::{BoxStream, StreamExt};
use hermes_core::{AgentError, LlmProvider, LlmResponse, Message, StreamChunk, ToolSchema};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::Instant;

use super::super::{
    is_unbilled_rejection, AgentCallbacks, AgentConfig, AgentLoop, ToolRegistry, CONNECTION_STATUS,
};
use crate::context::ContextManager;
use crate::provider::{host_unreachable, GenericProvider};

const LIMIT: Duration = Duration::from_secs(300);

fn unreachable() -> AgentError {
    AgentError::LlmApi(
        "HTTP request failed: connection could not be opened, host unreachable: fixture".into(),
    )
}

/// Answers each request by its number and the time since the first, and notes that time.
struct Host<F> {
    answer: F,
    started: Instant,
    requests: Mutex<Vec<(Duration, String)>>,
}

impl<F> Host<F>
where
    F: Fn(usize, Duration, &str) -> Result<(), AgentError> + Send + Sync,
{
    fn new(answer: F) -> Arc<Self> {
        Arc::new(Self {
            answer,
            started: Instant::now(),
            requests: Mutex::default(),
        })
    }

    fn reply(&self, model: Option<&str>) -> Result<LlmResponse, AgentError> {
        let model = model.unwrap_or_default().to_string();
        let at = self.started.elapsed();
        let mut requests = self.requests.lock().unwrap();
        requests.push((at, model.clone()));
        assert!(requests.len() < 100, "asked again without a pause");
        (self.answer)(requests.len(), at, &model)?;
        Ok(LlmResponse {
            message: Message::assistant("Back"),
            usage: None,
            model,
            finish_reason: Some("stop".into()),
        })
    }

    fn times(&self) -> Vec<Duration> {
        let requests = self.requests.lock().unwrap();
        requests.iter().map(|(at, _)| *at).collect()
    }
}

#[async_trait::async_trait]
impl<F> LlmProvider for Host<F>
where
    F: Fn(usize, Duration, &str) -> Result<(), AgentError> + Send + Sync,
{
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.reply(model)
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        let chunk = self.reply(model).map(|_| unreachable!("the host is down"));
        futures::stream::iter([chunk]).boxed()
    }
}

type Notices = Arc<Mutex<Vec<String>>>;

fn agent(
    provider: Arc<dyn LlmProvider>,
    set: impl FnOnce(&mut AgentConfig),
) -> (AgentLoop, Notices) {
    let mut config = AgentConfig {
        model: "openai:primary-model".into(),
        isolated: true,
        ..AgentConfig::default()
    };
    // A wait must not need a retry.
    config.retry.max_retries = 0;
    set(&mut config);
    let notices = Notices::default();
    let heard = notices.clone();
    let agent = AgentLoop::new(config, Arc::new(ToolRegistry::new()), provider).with_callbacks(
        AgentCallbacks {
            status_callback: Some(Arc::new(move |kind, message| {
                if kind == CONNECTION_STATUS {
                    heard.lock().unwrap().push(message.to_string());
                }
            })),
            ..AgentCallbacks::default()
        },
    );
    (agent, notices)
}

async fn ask(agent: &AgentLoop) -> Result<LlmResponse, AgentError> {
    let mut ctx = ContextManager::default_budget();
    ctx.add_message(Message::user("hi"));
    agent.call_llm_with_retry_inner(&ctx, &[], None, None).await
}

#[tokio::test(start_paused = true)]
async fn a_host_that_comes_back_answers_without_using_a_retry() {
    let host = Host::new(|_, at, _: &str| {
        if at < Duration::from_secs(120) {
            Err(unreachable())
        } else {
            Ok(())
        }
    });
    let (agent, notices) = agent(host.clone(), |_| {});
    let reply = ask(&agent).await.expect("the host came back");
    assert_eq!(reply.message.content.as_deref(), Some("Back"));

    // Each pause doubles, give or take an eighth, up to 30 seconds.
    let times = host.times();
    let pauses: Vec<_> = times
        .windows(2)
        .map(|w| (w[1] - w[0]).as_secs_f64())
        .collect();
    for (index, pause) in pauses.iter().enumerate() {
        let expected = f64::from(1u32 << index.min(10)).min(30.0);
        assert!((pause - expected).abs() <= expected / 7.0, "{pauses:?}");
    }
    assert!(pauses.len() >= 7, "{pauses:?}");
    assert_eq!(
        *notices.lock().unwrap(),
        [
            "Cannot reach the model host. Waiting up to 300 seconds for it to come back.",
            "Reached the model host again.",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_host_that_stays_away_ends_the_request_at_the_limit() {
    let host = Host::new(|_, _, _: &str| Err(unreachable()));
    let (waiting, _) = agent(host.clone(), |_| {});
    let error = ask(&waiting).await.unwrap_err();
    assert!(host_unreachable(&error), "{error}");
    let last = *host.times().last().unwrap();
    assert!(
        last >= LIMIT && last < LIMIT + Duration::from_secs(1),
        "{last:?}"
    );

    let host = Host::new(|_, _, _: &str| Err(unreachable()));
    let (off, notices) = agent(host.clone(), |config| {
        config.retry.max_unreachable_wait_ms = 0
    });
    assert!(ask(&off).await.is_err());
    assert_eq!(host.times().len(), 1);
    assert!(notices.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_wait_at_once() {
    let host = Host::new(|_, _, _: &str| Err(unreachable()));
    let (agent, _) = agent(host.clone(), |_| {});
    let stop = agent.interrupt.clone();
    // Inside the third pause, which lasts from about 3 to 7 seconds.
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        stop.interrupt(None);
    });
    let started = Instant::now();
    let error = ask(&agent).await.unwrap_err();
    assert!(matches!(error, AgentError::Interrupted { .. }), "{error}");
    let took = started.elapsed();
    assert!(took < Duration::from_millis(5100), "{took:?}");
    assert_eq!(host.times().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn an_answer_from_the_server_is_never_waited_for_as_an_outage() {
    for error in [
        AgentError::AuthFailed("connection could not be opened, host unreachable".into()),
        AgentError::RateLimited {
            retry_after_secs: None,
        },
        AgentError::LlmApi("API error 401 Unauthorized: bad key".into()),
        AgentError::LlmApi("API error 402 Payment Required: no credit".into()),
        AgentError::LlmApi("API error 429 Too Many Requests: quota used".into()),
        AgentError::LlmApi("API error 400 Bad Request: no such field".into()),
        // The server's own outage, in this program's words.
        AgentError::LlmApi(
            "API error 400 Bad Request: connection could not be opened, host unreachable".into(),
        ),
        AgentError::LlmApi("HTTP request failed: connection could not be opened: TLS".into()),
    ] {
        assert!(!host_unreachable(&error), "{error}");
        let refusal = error.clone();
        let host = Host::new(move |_, _, _: &str| Err(refusal.clone()));
        let (agent, notices) = agent(host.clone(), |_| {});
        assert!(ask(&agent).await.is_err());
        assert!(host.started.elapsed() < Duration::from_secs(1), "{error}");
        let notices = notices.lock().unwrap();
        assert!(
            !notices.iter().any(|n| n.contains("Cannot reach")),
            "{error}: {notices:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_fallback_model_is_tried_before_any_wait() {
    let with_backup = |config: &mut AgentConfig| {
        config.retry.fallback_models = vec!["openai:backup-model".into()];
    };
    let host = Host::new(|_, _, model: &str| {
        if model == "backup-model" {
            Ok(())
        } else {
            Err(unreachable())
        }
    });
    let (up, _) = agent(host.clone(), with_backup);
    assert_eq!(ask(&up).await.unwrap().model, "backup-model");
    assert_eq!(host.times(), [Duration::ZERO; 2]);

    // Neither can be reached at first, so both are waited for.
    let host = Host::new(|request, _, _: &str| {
        if request <= 4 {
            Err(unreachable())
        } else {
            Ok(())
        }
    });
    let (down, _) = agent(host.clone(), with_backup);
    assert_eq!(ask(&down).await.unwrap().model, "primary-model");
    assert_eq!(host.times().len(), 5);

    // One of the 2 servers answered, so it is no outage.
    for answered in ["primary-model", "backup-model"] {
        let host = Host::new(move |_, _, model: &str| {
            Err(if model == answered {
                AgentError::LlmApi("API error 500 Internal Server Error: fixture".into())
            } else {
                unreachable()
            })
        });
        let (refused, _) = agent(host.clone(), with_backup);
        assert!(ask(&refused).await.is_err());
        let times = host.times();
        assert!(
            times.len() >= 2 && times.iter().all(Duration::is_zero),
            "{answered}: {times:?}"
        );
    }
}

#[tokio::test]
async fn a_host_that_answers_at_once_is_not_said_to_be_back() {
    let (agent, notices) = agent(Host::new(|_, _, _: &str| Ok(())), |_| {});
    assert!(ask(&agent).await.is_ok());
    assert!(notices.lock().unwrap().is_empty());
}

#[test]
fn a_request_that_never_left_costs_nothing() {
    assert!(is_unbilled_rejection(&unreachable()));
    assert!(!is_unbilled_rejection(&AgentError::LlmApi(
        "HTTP request failed: connection lost: fixture".into()
    )));
}

/// The server cuts off the first try and is then gone.
#[tokio::test]
async fn a_first_try_that_was_cut_off_may_have_been_charged_for() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        drop(listener);
        let _ = socket.read(&mut [0u8; 65536]).await.unwrap();
    });
    let provider = GenericProvider::new(url, "fixture-key", "m");
    let messages = [Message::user("hi")];
    let mut errors = Vec::new();
    for _ in 0..2 {
        let reply = provider.chat_completion(&messages, &[], None, None, None, None);
        errors.push(reply.await.unwrap_err());
    }
    server.await.unwrap();
    assert!(errors.iter().all(host_unreachable), "{errors:?}");
    assert!(!is_unbilled_rejection(&errors[0]), "{}", errors[0]);
    assert!(is_unbilled_rejection(&errors[1]), "{}", errors[1]);
}

/// A real refused connection, then a server on the same port, for a streamed run.
#[tokio::test]
async fn a_streamed_run_waits_for_a_refused_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let provider = GenericProvider::new(format!("http://{address}"), "fixture-key", "m");
    let (agent, notices) = agent(Arc::new(provider), |config| {
        config.retry.base_delay_ms = 20;
        config.retry.max_delay_ms = 50;
    });
    let heard = notices.clone();
    let server = tokio::spawn(async move {
        while heard.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let listener = TcpListener::bind(address).await.unwrap();
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = socket.read(&mut [0u8; 65536]).await.unwrap();
        let body = r#"{"model":"m","choices":[{"message":{"role":"assistant","content":"Back"},"finish_reason":"stop"}]}"#;
        let head = format!(
            "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        socket.write_all((head + body).as_bytes()).await.unwrap();
        socket.shutdown().await.unwrap();
        // Closing with part of the request unread would reset the connection.
        while socket.read(&mut [0u8; 65536]).await.is_ok_and(|n| n > 0) {}
    });
    let shown = Arc::new(Mutex::new(String::new()));
    let sink = shown.clone();
    let on_chunk = move |chunk: StreamChunk| {
        if let Some(text) = chunk.delta.and_then(|delta| delta.content) {
            sink.lock().unwrap().push_str(&text);
        }
    };
    let run = agent.run_stream(vec![Message::user("hi")], None, Some(Box::new(on_chunk)));
    let result = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .expect("the wait is announced and ends")
        .expect("the server came up");
    server.await.unwrap();
    let last = result.messages.last().and_then(|m| m.content.as_deref());
    assert_eq!(last, Some("Back"));
    assert_eq!(*shown.lock().unwrap(), "Back");
    assert!(notices.lock().unwrap()[0].starts_with("Cannot reach the model host."));
}
