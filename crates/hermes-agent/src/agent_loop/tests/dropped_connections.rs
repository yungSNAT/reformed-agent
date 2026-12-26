/// How the fixture server treats one connection, once it has read the request.
#[derive(Clone, Copy)]
enum Served {
    /// Closes it without a reply.
    Closed,
    /// Sends the start of a reply, then closes it.
    CutOff,
    /// Sends invalid gzip bytes after HTTP 200.
    CorruptGzip,
    /// Keeps it open and sends nothing.
    Silent,
    /// Sends the start of a reply and nothing more, and keeps it open.
    Stalled,
    /// Sends a non-2xx HTTP status with an empty body.
    Status(u16),
    /// Sends a whole reply with this body.
    Body(&'static str),
}

const FIXTURE_REPLY: &str = r#"{"model":"fixture-model","choices":[{"message":{"role":"assistant","content":"Recovered"},"finish_reason":"stop"}]}"#;
const ANTHROPIC_FIXTURE_REPLY: &str = r#"{"model":"fixture-model","content":[{"type":"text","text":"Recovered"}],"stop_reason":"end_turn"}"#;

/// Serves one connection for each item of `script` and closes any later one. The second value
/// holds the requests it read.
async fn flaky_server(script: Vec<Served>) -> (String, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    tokio::spawn(async move {
        let mut held = Vec::new();
        let mut script = script.into_iter();
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 8192];
            while !is_whole_request(&request) {
                match socket.read(&mut buffer).await {
                    Ok(read) if read > 0 => request.extend_from_slice(&buffer[..read]),
                    _ => break,
                }
            }
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&request).into_owned());
            let served = script.next().unwrap_or(Served::Closed);
            let reply = match served {
                Served::Closed | Served::Silent => String::new(),
                Served::CutOff | Served::Stalled => {
                    "HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"model\":\"".to_string()
                }
                Served::CorruptGzip => {
                    "HTTP/1.1 200 OK\r\ncontent-encoding: gzip\r\ncontent-length: 4\r\n\r\nnot!"
                        .to_string()
                }
                Served::Status(code) => {
                    format!(
                        "HTTP/1.1 {code} Error\r\nconnection: close\r\ncontent-length: 0\r\n\r\n"
                    )
                }
                Served::Body(body) => format!(
                    "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                ),
            };
            socket.write_all(reply.as_bytes()).await.unwrap();
            if matches!(served, Served::Silent | Served::Stalled) {
                held.push(socket);
            } else {
                let _ = socket.shutdown().await;
            }
        }
    });
    (url, requests)
}

fn is_whole_request(request: &[u8]) -> bool {
    let text = String::from_utf8_lossy(request).to_ascii_lowercase();
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(0, |length| length.trim().parse().unwrap());
    body.len() >= length
}

/// Asks a server that treats its connections as `script` says. Returns the reply, the models
/// requested and how many waits there were.
async fn ask_flaky_server(
    script: Vec<Served>,
    time_limit: Option<f64>,
    fallback: Option<&str>,
) -> (Result<LlmResponse, AgentError>, Vec<String>, usize) {
    let (url, requests) = flaky_server(script).await;
    let retry = RetryConfig {
        fallback_model: fallback.map(Into::into),
        ..RetryConfig::default()
    };
    let (reply, waits) = ask_server(url, time_limit, retry).await;
    let models = requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| {
            let (_, body) = request.split_once("\r\n\r\n").unwrap();
            let body: Value = serde_json::from_str(body).unwrap();
            body["model"].as_str().unwrap().to_string()
        })
        .collect();
    (reply, models, waits)
}

/// Asks the server at `url`. Returns the reply and how many waits there were.
async fn ask_server(
    url: String,
    time_limit: Option<f64>,
    retry: RetryConfig,
) -> (Result<LlmResponse, AgentError>, usize) {
    let provider = crate::provider::GenericProvider::new(url, "fixture-key", "primary-model")
        .with_optional_request_timeout_seconds(time_limit);
    let mut config = AgentConfig {
        model: "openai:primary-model".into(),
        retry,
        ..AgentConfig::default()
    };
    config.retry.base_delay_ms = 1;
    let _home = isolate_route_learning_home(&mut config);
    let waits = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&waits);
    let agent = AgentLoop::new(config, Arc::new(ToolRegistry::new()), Arc::new(provider))
        .with_callbacks(AgentCallbacks {
            status_callback: Some(Arc::new(move |_, message| {
                if message.starts_with("LLM API retry in") {
                    *counted.lock().unwrap() += 1;
                }
            })),
            ..AgentCallbacks::default()
        });
    let mut ctx = ContextManager::default_budget();
    ctx.add_message(Message::user("hi"));
    let reply = agent.call_llm_with_retry_inner(&ctx, &[], None, None).await;
    let waits = *waits.lock().unwrap();
    (reply, waits)
}

#[tokio::test]
async fn a_dropped_connection_is_tried_again_after_a_wait() {
    // Attempt 0 reconnects once immediately (2 sends), then outer retries send once each.
    let (reply, models, waits) = ask_flaky_server(
        vec![
            Served::Closed,
            Served::Closed,
            Served::Closed,
            Served::Body(FIXTURE_REPLY),
        ],
        None,
        None,
    )
    .await;
    let reply = reply.expect("the fourth connection answers");
    assert_eq!(reply.message.content.as_deref(), Some("Recovered"));
    assert_eq!(models, ["primary-model"; 4]);
    assert_eq!(waits, 2);
}

#[tokio::test]
async fn a_cutoff_or_corrupt_reply_after_http_200_is_not_retried() {
    for served in [Served::CutOff, Served::CorruptGzip] {
        let (reply, models, waits) =
            ask_flaky_server(vec![served, Served::Body(FIXTURE_REPLY)], None, None).await;
        let error = reply.unwrap_err().to_string();
        assert!(!error.contains("connection lost"), "{error}");
        assert_eq!(classify_error(&error), ErrorClass::Fatal, "{error}");
        assert_eq!(models, ["primary-model"]);
        assert_eq!(waits, 0);
    }
}

#[tokio::test]
async fn a_model_that_used_up_its_time_limit_is_not_waited_for_again() {
    let silent = vec![Served::Silent, Served::Body(FIXTURE_REPLY)];
    let stalled = vec![Served::Stalled, Served::Body(FIXTURE_REPLY)];
    for script in [silent, stalled] {
        let backup = Some("openai:backup-model");
        let (reply, models, waits) = ask_flaky_server(script.clone(), Some(0.5), backup).await;
        let reply = reply.expect("the backup answers");
        assert_eq!(reply.message.content.as_deref(), Some("Recovered"));
        assert_eq!(models, ["primary-model", "backup-model"]);
        assert_eq!(waits, 0);

        // With no fallback of the user's, the built-in one gets no time limit of its own.
        let (reply, models, waits) = ask_flaky_server(script, Some(0.5), None).await;
        assert!(reply.is_err());
        assert_eq!(models, ["primary-model"]);
        assert_eq!(waits, 0);
    }
}

#[tokio::test]
async fn a_connection_that_stays_down_ends_with_the_built_in_fallback() {
    let (reply, models, waits) = ask_flaky_server(vec![Served::Closed; 8], None, None).await;
    let error = reply.unwrap_err().to_string();
    assert!(error.contains("connection lost"), "{error}");
    assert_eq!(models[..5], ["primary-model"; 5]);
    assert!(models.len() <= 7, "{models:?}");
    assert_ne!(models.last().map(String::as_str), Some("primary-model"));
    assert_eq!(waits, 3);
}

#[tokio::test]
async fn only_transport_failures_of_a_whole_reply_are_worth_another_try() {
    use crate::api_bridge::CodexProvider;
    use crate::provider::{AnthropicProvider, GenericProvider, OpenRouterProvider};

    let providers = |url: &str| -> Vec<Box<dyn LlmProvider>> {
        vec![
            Box::new(GenericProvider::new(url, "fixture-key", "fixture-model")),
            Box::new(OpenRouterProvider::new("fixture-key").with_base_url(url)),
            Box::new(AnthropicProvider::new("fixture-key").with_base_url(url)),
            Box::new(CodexProvider::new("fixture-key").with_base_url(url)),
        ]
    };
    for (index, name) in ["generic", "openrouter", "anthropic", "codex"]
        .iter()
        .enumerate()
    {
        // The position in the text must not pass for an HTTP status.
        let not_json: &'static str = Box::leak(format!("{}]", " ".repeat(502)).into_boxed_str());
        for (script, class) in [
            (vec![Served::Closed, Served::Closed], ErrorClass::Retryable),
            (vec![Served::CutOff], ErrorClass::Fatal),
            (vec![Served::CorruptGzip], ErrorClass::Fatal),
            (vec![Served::Body(not_json)], ErrorClass::Fatal),
        ] {
            let (url, _) = flaky_server(script).await;
            let error = providers(&url)[index]
                .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
                .await
                .unwrap_err();
            assert_eq!(classify_error(&error.to_string()), class, "{name}: {error}");
            let retried = class == ErrorClass::Retryable;
            assert_eq!(
                is_transient_stream_error(&error),
                retried,
                "{name}: {error}"
            );
        }
    }

    // A request that ran out of time is not sent again at once.
    let (url, _) = flaky_server(vec![Served::Silent]).await;
    let error = GenericProvider::new(url, "fixture-key", "fixture-model")
        .with_request_timeout_seconds(0.2)
        .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
        .await
        .unwrap_err();
    assert_eq!(
        classify_error(&error.to_string()),
        ErrorClass::Retryable,
        "{error}"
    );
    assert!(!is_transient_stream_error(&error), "{error}");
}

#[tokio::test]
async fn a_server_that_cannot_be_reached_is_only_asked_again_after_a_wait() {
    // A connected client occupies its local port and refuses new connections to it.
    let peer = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socket = tokio::net::TcpStream::connect(peer.local_addr().unwrap())
        .await
        .unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    let retry = RetryConfig {
        max_retries: 1,
        max_unreachable_wait_ms: 0,
        ..RetryConfig::default()
    };
    let (reply, waits) = ask_server(url, None, retry).await;
    let error = reply.unwrap_err();
    assert_eq!(waits, 0);
    // Another try at once would fail the same way.
    assert!(!is_transient_stream_error(&error), "{error}");
    // The built-in fallback model would go to the same server.
    let error = error.to_string();
    assert!(
        error.contains(": connection could not be opened, host unreachable: "),
        "{error}"
    );
    assert!(!error.contains("failover"), "{error}");
}

#[tokio::test]
async fn a_successful_reply_resets_reconnect_retry_cooldown() {
    use crate::provider::{AnthropicProvider, GenericProvider};

    let msg = [Message::user("hi")];
    for (is_anthropic, reply_body) in [(false, FIXTURE_REPLY), (true, ANTHROPIC_FIXTURE_REPLY)] {
        let (url, _) = flaky_server(vec![
            Served::Closed,
            Served::Body(reply_body),
            Served::Status(500),
            Served::Closed,
            Served::Body(reply_body),
            Served::Closed,
            Served::Body(reply_body),
        ])
        .await;
        let provider: Box<dyn LlmProvider> = if is_anthropic {
            Box::new(AnthropicProvider::new("fixture-key").with_base_url(&url))
        } else {
            Box::new(GenericProvider::new(&url, "fixture-key", "fixture-model"))
        };
        assert!(provider
            .chat_completion(&msg, &[], None, None, None, None)
            .await
            .is_ok());
        assert!(provider
            .chat_completion(&msg, &[], None, None, None, None)
            .await
            .is_err());
        assert!(provider
            .chat_completion(&msg, &[], None, None, None, None)
            .await
            .is_err());
        assert!(provider
            .chat_completion(&msg, &[], None, None, None, None)
            .await
            .is_ok());
        let recovered = provider
            .chat_completion(&msg, &[], None, None, None, None)
            .await
            .expect("200 OK clears reconnect cooldown");
        assert_eq!(recovered.message.content.as_deref(), Some("Recovered"));
    }
}
