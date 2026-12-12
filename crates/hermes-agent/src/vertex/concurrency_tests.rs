use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use hermes_core::{AgentError, LlmProvider, Message};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::http_client::VertexHttpPolicy;
use super::metadata::{metadata_get, metadata_server_available};
use super::validate::{validate_metadata_host_authority, validate_oauth_endpoint_url};
use super::*;

struct FieldVisitor(String);

impl tracing::field::Visit for FieldVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }
}

#[derive(Clone, Default)]
struct CaptureLayer(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLayer {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _id: &tracing::span::Id,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut v = FieldVisitor(format!("span:{}", attrs.metadata().name()));
        attrs.record(&mut v);
        self.0.lock().unwrap().push(v.0);
    }

    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut v = FieldVisitor(format!("event:{}", event.metadata().name()));
        event.record(&mut v);
        self.0.lock().unwrap().push(v.0);
    }
}

fn write_adc_file(dir: &Path, name: &str, refresh_token: &str) -> String {
    let file = dir.join(name);
    std::fs::write(
        &file,
        serde_json::to_vec(&json!({
            "type": "authorized_user",
            "client_id": "client-id-canary",
            "client_secret": "client-secret-canary",
            "refresh_token": refresh_token
        }))
        .unwrap(),
    )
    .unwrap();
    file.to_string_lossy().into_owned()
}

fn auth_for_adc(adc_path: String, token_url: &str, api_origin: Option<String>) -> Arc<VertexAuth> {
    let vars: HashMap<String, String> = HashMap::from([
        ("NO_GCE_CHECK".into(), "true".into()),
        ("GOOGLE_APPLICATION_CREDENTIALS".into(), adc_path),
        ("GOOGLE_CLOUD_PROJECT".into(), "proj-conc".into()),
    ]);
    let mut auth = VertexAuth::with_env(Arc::new(move |k| vars.get(k).cloned()));
    auth.google_token_endpoint = validate_oauth_endpoint_url(token_url).unwrap();
    auth.api_origin_override = api_origin;
    auth.http_policy.backoff_base = Duration::from_millis(5);
    Arc::new(auth)
}

#[tokio::test]
async fn competing_refreshes_on_same_source_coalesce_to_one_token_request() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_ref = Arc::clone(&hits);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (entered_tx, release_rx) = (Arc::clone(&entered), Arc::clone(&release));
    let srv = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        hits_ref.fetch_add(1, Ordering::SeqCst);
        let mut buf = [0u8; 2048];
        let _ = sock.read(&mut buf).await;
        entered_tx.notify_one();
        release_rx.notified().await;
        let body = r#"{"access_token":"ya29.coalesced","expires_in":3600}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });

    let adc = write_adc_file(dir.path(), "adc.json", "rt-coalesce");
    let auth = auth_for_adc(adc, &format!("http://{addr}/token"), None);
    let (a1, a2) = (Arc::clone(&auth), Arc::clone(&auth));
    let t1 = tokio::spawn(async move { a1.access().await.unwrap().token });
    entered.notified().await;
    let t2 = tokio::spawn(async move { a2.access().await.unwrap().token });
    tokio::time::sleep(Duration::from_millis(30)).await;
    release.notify_one();
    assert_eq!(t1.await.unwrap(), "ya29.coalesced");
    assert_eq!(t2.await.unwrap(), "ya29.coalesced");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let _ = srv.await;
}

async fn spawn_parallel_token_server(
    entered: Arc<Notify>,
    release: Arc<Notify>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let token = if req.contains("rt-a") {
                    entered.notify_one();
                    release.notified().await;
                    "ya29.source-a"
                } else {
                    "ya29.source-b"
                };
                let body = format!(r#"{{"access_token":"{token}","expires_in":3600}}"#);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}/token"), handle)
}

#[tokio::test]
async fn unrelated_sources_refresh_independently_and_generation_invalidation_is_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (tok_url, srv) =
        spawn_parallel_token_server(Arc::clone(&entered), Arc::clone(&release)).await;

    let adc_a = write_adc_file(dir.path(), "a.json", "rt-a");
    let adc_b = write_adc_file(dir.path(), "b.json", "rt-b");
    let active_path = Arc::new(Mutex::new(adc_a.clone()));
    let active_ref = Arc::clone(&active_path);
    let mut auth = VertexAuth::with_env(Arc::new(move |k| match k {
        "NO_GCE_CHECK" => Some("true".into()),
        "GOOGLE_APPLICATION_CREDENTIALS" => Some(active_ref.lock().unwrap().clone()),
        "GOOGLE_CLOUD_PROJECT" => Some("proj-conc".into()),
        _ => None,
    }));
    auth.google_token_endpoint = validate_oauth_endpoint_url(&tok_url).unwrap();
    let auth = Arc::new(auth);
    let a_task = {
        let auth = Arc::clone(&auth);
        tokio::spawn(async move { auth.access().await.unwrap() })
    };
    entered.notified().await;

    auth.invalidate_token(
        &CredentialSource::ServiceAccount(PathBuf::from("missing")),
        1,
    );
    *active_path.lock().unwrap() = adc_b.clone();
    let gen_b = auth.access().await.unwrap();
    assert_eq!(gen_b.token, "ya29.source-b");
    release.notify_one();
    let gen_a = a_task.await.unwrap();
    assert_eq!(gen_a.token, "ya29.source-a");

    auth.invalidate_token(&gen_a.source, 999);
    *active_path.lock().unwrap() = adc_a;
    assert_eq!(auth.access().await.unwrap().token, "ya29.source-a");
    auth.invalidate_token(&gen_a.source, gen_a.generation);
    *active_path.lock().unwrap() = adc_b;
    assert_eq!(auth.access().await.unwrap().token, "ya29.source-b");
    let _ = srv.await;
}

#[tokio::test]
async fn exact_401_retry_caps_at_one_and_never_retries_4010() {
    assert!(is_unauthorized(&AgentError::LlmApi("API error 401".into())));
    assert!(is_unauthorized(&AgentError::LlmApi(
        "API error 401: expired".into()
    )));
    assert!(!is_unauthorized(&AgentError::LlmApi(
        "API error 4010: custom".into()
    )));
    assert!(!is_unauthorized(&AgentError::LlmApi(
        "API error 403: forbidden".into()
    )));
    assert!(!is_unauthorized(&AgentError::AuthFailed(
        "API error 401".into()
    )));

    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ya29.always-401", "expires_in": 3600
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(
            "/v1beta1/projects/proj-conc/locations/global/endpoints/openapi/chat/completions",
        ))
        .and(header("authorization", "Bearer ya29.always-401"))
        .respond_with(ResponseTemplate::new(401).set_body_string("still unauthorized"))
        .expect(2)
        .mount(&server)
        .await;
    let adc = write_adc_file(dir.path(), "adc.json", "rt-401");
    let auth = auth_for_adc(adc, &format!("{}/token", server.uri()), Some(server.uri()));
    let provider = VertexProvider::with_auth(auth, "google/gemini-2.5-flash");
    let err = provider
        .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
        .await
        .unwrap_err();
    assert!(is_unauthorized(&err));
}

#[tokio::test]
async fn tracing_captures_telemetry_and_never_logs_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ya29.secret-access-canary", "expires_in": 3600
        })))
        .mount(&server)
        .await;
    let adc = write_adc_file(dir.path(), "adc.json", "refresh-secret-canary");
    let auth = auth_for_adc(adc, &format!("{}/token", server.uri()), None);
    let captured = CaptureLayer::default();
    let subscriber = tracing_subscriber::registry().with(captured.clone());
    let _keep_multi = tracing::Dispatch::new(tracing_subscriber::registry());
    let access = async {
        tracing::callsite::rebuild_interest_cache();
        auth.access().await
    }
    .with_subscriber(subscriber)
    .await
    .unwrap();
    assert_eq!(access.token, "ya29.secret-access-canary");
    let logs = captured.0.lock().unwrap().join("\n");
    assert!(logs.contains("minted a Vertex AI access token"), "{logs}");
    assert!(logs.contains("span:"), "{logs}");
    for canary in [
        "client-secret-canary",
        "refresh-secret-canary",
        "ya29.secret-access-canary",
    ] {
        assert!(!logs.contains(canary));
    }
}

#[tokio::test]
async fn closed_port_metadata_backoff_is_bounded() {
    let closed_addr = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .to_string();
    let fast_policy = VertexHttpPolicy {
        backoff_base: Duration::from_millis(5),
        metadata_detect_cap: Duration::from_secs(2),
        metadata_get_cap: Duration::from_secs(2),
        ..VertexHttpPolicy::default()
    };
    let closed_ip = closed_addr.clone();
    let env: EnvLookup = Arc::new(move |k| match k {
        "GCE_METADATA_IP" | "GCE_METADATA_HOST" => Some(closed_ip.clone()),
        "GCE_METADATA_DETECT_RETRIES" => Some("2".into()),
        _ => None,
    });
    assert!(metadata_server_available(&env, &fast_policy)
        .await
        .unwrap()
        .is_none());
    let closed_ep = validate_metadata_host_authority(&closed_addr, "GCE_METADATA_HOST").unwrap();
    let err = metadata_get(&closed_ep, Duration::from_secs(1), &fast_policy)
        .await
        .unwrap_err();
    assert!(err.contains("metadata server is unavailable"));
    let tight_backoff = VertexHttpPolicy {
        backoff_base: Duration::from_secs(5),
        metadata_get_cap: Duration::from_secs(3),
        ..VertexHttpPolicy::default()
    };
    let err = metadata_get(&closed_ep, Duration::from_secs(1), &tight_backoff)
        .await
        .unwrap_err();
    assert!(err.contains("transport error"));
}

#[tokio::test]
async fn stream_401_retries_once_and_retryable_oauth_error_code_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(json!({"error": "temporarily_unavailable"})),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ya29.stream-401", "expires_in": 3600
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(
            "/v1beta1/projects/proj-conc/locations/global/endpoints/openapi/chat/completions",
        ))
        .respond_with(ResponseTemplate::new(401))
        .expect(2)
        .mount(&server)
        .await;
    let adc = write_adc_file(dir.path(), "adc.json", "rt-s401");
    let auth = auth_for_adc(adc, &format!("{}/token", server.uri()), Some(server.uri()));
    let provider = VertexProvider::with_auth(auth, "google/gemini-2.5-flash");
    let items: Vec<_> = provider
        .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
        .collect()
        .await;
    assert_eq!(items.len(), 1);
    assert!(is_unauthorized(items[0].as_ref().unwrap_err()));
}

const CONC_CHAT_PATH: &str =
    "/v1beta1/projects/proj-conc/locations/global/endpoints/openapi/chat/completions";

#[tokio::test]
async fn stream_auth_errors_propagate_without_retrying() {
    let dir = tempfile::tempdir().unwrap();
    let empty_cfg = dir.path().join("empty").to_string_lossy().into_owned();
    let missing = VertexAuth::with_env(Arc::new(move |k| match k {
        "NO_GCE_CHECK" => Some("true".into()),
        "CLOUDSDK_CONFIG" => Some(empty_cfg.clone()),
        _ => None,
    }));
    let fail = VertexProvider::with_auth(Arc::new(missing), "google/gemini-2.5-flash");
    let init: Vec<_> = fail
        .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
        .collect()
        .await;
    assert!(matches!(init[0], Err(AgentError::AuthFailed(_))));

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ya29.once", "expires_in": 3600
        })))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(CONC_CHAT_PATH))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    let adc = write_adc_file(dir.path(), "adc.json", "rt-retry-fail");
    let auth = auth_for_adc(adc, &format!("{}/token", server.uri()), Some(server.uri()));
    let provider = VertexProvider::with_auth(auth, "google/gemini-2.5-flash");
    let retry: Vec<_> = provider
        .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
        .collect()
        .await;
    assert!(matches!(retry[0], Err(AgentError::AuthFailed(_))));
}

async fn spawn_truncated_sse_once() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let sse = format!(
            "data: {}\n\n",
            json!({"choices": [{"index": 0, "delta": {"content": "part1"}}]})
        );
        let payload = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{sse}\r\n10\r\npartial",
            sse.len()
        );
        let _ = sock.write_all(payload.as_bytes()).await;
        let _ = sock.shutdown().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn stream_after_first_chunk_never_retries_on_midstream_abort() {
    let dir = tempfile::tempdir().unwrap();
    let tok_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ya29.stream-ok", "expires_in": 3600
        })))
        .expect(1)
        .mount(&tok_srv)
        .await;
    let (api_url, api_srv) = spawn_truncated_sse_once().await;
    let adc = write_adc_file(dir.path(), "adc.json", "rt-midstream");
    let auth = auth_for_adc(adc, &format!("{}/token", tok_srv.uri()), Some(api_url));
    let provider = VertexProvider::with_auth(auth, "google/gemini-2.5-flash");
    let items: Vec<_> = provider
        .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
        .collect()
        .await;
    assert!(items.first().is_some_and(Result::is_ok));
    let _ = api_srv.await;
}

#[tokio::test]
async fn failed_refresh_preserves_rotated_refresh_token() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("refresh_token=rt-initial"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ya29.first", "expires_in": 3600, "refresh_token": "rt-rotated"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("refresh_token=rt-rotated"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": "rate_limit"})))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("refresh_token=rt-rotated"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ya29.recovered", "expires_in": 3600
        })))
        .expect(1)
        .mount(&server)
        .await;
    let adc = write_adc_file(dir.path(), "adc.json", "rt-initial");
    let auth = auth_for_adc(adc, &format!("{}/token", server.uri()), None);
    let first = auth.access().await.unwrap();
    auth.invalidate_token(&first.source, first.generation);
    assert!(auth.access().await.is_err());
    assert_eq!(auth.access().await.unwrap().token, "ya29.recovered");
}
