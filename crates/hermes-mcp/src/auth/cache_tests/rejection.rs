use super::*;

#[tokio::test]
async fn delayed_rejection_cannot_clear_a_different_token_or_configuration() {
    let cfg = OAuthConfig::new("fixture", "fixture", "about:blank", "invalid");
    let calls = Arc::new(AtomicUsize::new(0));
    run_cached_fetch(&cfg, &calls, Instant::now(), "new", None).await;
    cfg.token_rejected("old").await;
    assert_eq!(cfg.get_token().await.unwrap(), "new");
    cfg.clone().with_scope("other").token_rejected("new").await;
    assert_eq!(cfg.get_token().await.unwrap(), "new");
}

#[tokio::test]
async fn only_an_authenticated_exchange_can_reject_the_cached_token() {
    use crate::transport::tests::answer_once_with_body;
    use crate::transport::{HttpSseTransport, McpTransport};

    tokio::time::timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let auth = Arc::new(OAuthConfig::new("fixture", "fixture", &url, &url));
        let calls = Arc::new(AtomicUsize::new(0));
        run_cached_fetch(&auth, &calls, Instant::now(), "working", None).await;
        let request = serde_json::json!({"jsonrpc": "2.0", "method": "ping", "id": 1});
        let unauthorized = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n";
        for accepted in [true, false] {
            let mut transport = HttpSseTransport::from_provider(&url, Some(auth.clone()))
                .await
                .unwrap();
            let (result, (head, _)) = tokio::join!(
                transport.start(),
                answer_once_with_body(&listener, unauthorized.into())
            );
            result.unwrap();
            assert!(head.starts_with("get /mcp "));
            let serve = async {
                let status = if accepted {
                    "202 Accepted"
                } else {
                    "404 Not Found"
                };
                let reply = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
                let (head, _) = answer_once_with_body(&listener, reply).await;
                assert!(head.starts_with("post /mcp "));
                assert!(head.contains("authorization: bearer working\r\n"));
                if !accepted {
                    let (head, _) = answer_once_with_body(&listener, unauthorized.into()).await;
                    assert!(head.starts_with("get /mcp/sse "));
                }
            };
            let (sent, ()) = tokio::join!(transport.send(request.clone()), serve);
            assert_eq!(sent.is_ok(), accepted);
            assert_eq!(auth.token_cache.lock().await.is_some(), accepted);
        }
    })
    .await
    .expect("a rejected SSE request must not trigger a second POST");
}

#[tokio::test]
async fn reconnect_refreshes_only_a_rejected_token() {
    use crate::transport::tests::answer_once_with_body;

    tokio::time::timeout(Duration::from_secs(10), async {
        for modern in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/mcp", listener.local_addr().unwrap());
            let auth = Arc::new(OAuthConfig::new("fixture", "fixture", &url, &url));
            let mut config = crate::McpServerConfig::http(&url);
            config.modern_http = Some(modern);
            config.auth_provider = Some(auth.clone());
            let mut client = crate::McpClient::new(config);
            let calls = Arc::new(AtomicUsize::new(0));
            for (status, candidate, expected) in [
                ("403 Forbidden", "first", "first"),
                ("401 Unauthorized", "unused", "first"),
                ("403 Forbidden", "second", "second"),
            ] {
                let current =
                    run_cached_fetch(&auth, &calls, Instant::now(), candidate, None).await;
                assert_eq!(current, expected);
                let serve = async {
                    if !modern {
                        let (head, _) = answer_once_with_body(
                            &listener,
                            "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n".into(),
                        )
                        .await;
                        assert!(head.starts_with("get /mcp "));
                    }
                    let reply = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
                    answer_once_with_body(&listener, reply).await
                };
                let (result, (head, _)) = tokio::join!(client.connect(), serve);
                assert!(result.is_err());
                assert!(head.starts_with("post /mcp "));
                assert!(head.contains(&format!("authorization: bearer {expected}\r\n")));
            }
            assert_eq!(calls.load(Ordering::SeqCst), 2);
        }
    })
    .await
    .expect("authentication failure must not replay requests");
}
