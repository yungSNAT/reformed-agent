use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn get_json(path: &str) -> serde_json::Value {
    let cron_dir = tempfile::tempdir().expect("cron tempdir");
    let (tx, _rx) = mpsc::channel(1);
    let runtime = ApiServerRuntime {
        mailbox: Arc::new(RwLock::new(ResponseMailbox::default())),
        response_store: Arc::new(RwLock::new(ResponseStore::default())),
        run_cancels: Arc::new(RwLock::new(RunCancelRegistry::default())),
        run_store: Arc::new(RwLock::new(RunStore::default())),
        cron_scheduler: Arc::new(hermes_cron::cron_scheduler_for_data_dir(
            cron_dir.path().join("cron"),
        )),
        inbound_tx: Arc::new(RwLock::new(Some(tx))),
        auth_token: None,
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.expect("accept");
        handle_connection(stream, peer, runtime)
            .await
            .expect("handle connection");
    });

    let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n");
    client
        .write_all(request.as_bytes())
        .await
        .expect("write request");
    client.shutdown().await.expect("shutdown write side");
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).await.expect("read response");
    server.await.expect("server task");

    let response = String::from_utf8(bytes).expect("utf8 response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    let (_, body) = response.split_once("\r\n\r\n").expect("http body");
    serde_json::from_str(body).expect("json body")
}

#[tokio::test]
async fn skills_endpoint_returns_a_skill_list() {
    let body = get_json("/v1/skills").await;
    assert_eq!(body["object"], "list");
    assert!(body["data"].is_array(), "{body}");
}

#[tokio::test]
async fn toolsets_endpoint_enables_only_the_api_server_toolset() {
    let body = get_json("/v1/toolsets").await;
    assert_eq!(body["object"], "list");
    assert_eq!(body["platform"], "api_server");
    let toolsets = body["data"].as_array().expect("toolset list");
    let enabled: Vec<&str> = toolsets
        .iter()
        .filter(|toolset| toolset["enabled"] == true)
        .filter_map(|toolset| toolset["name"].as_str())
        .collect();
    assert_eq!(enabled, ["hermes-api-server"]);
}
