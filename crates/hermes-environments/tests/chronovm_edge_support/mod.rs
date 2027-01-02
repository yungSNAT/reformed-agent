// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::BTreeMap;
use std::time::Duration;

use hermes_environments::chronovm::ChronoVmBackend;
use reqwest::Url;
#[cfg(unix)]
use serde_json::json;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::process::Command;
use tokio::time::timeout;

pub const FIXTURE_API_KEY: &str = "cvm_fixture_secret_key";
pub const FIXTURE_SANDBOX_ID: &str = "sbx-attached-1";

pub struct Request {
    pub method: String,
    pub url: Url,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub fn backend(listener: &TcpListener, max_output_size: usize) -> ChronoVmBackend {
    let address = listener.local_addr().unwrap();
    ChronoVmBackend::new(
        Some(format!("http://{address}")),
        Some(FIXTURE_API_KEY.into()),
        Some(FIXTURE_SANDBOX_ID.into()),
        15,
        max_output_size,
    )
}

pub fn assert_exec_request(req: &Request) -> Value {
    assert_eq!(req.method, "POST");
    assert_eq!(
        req.url.path(),
        format!("/edge/v1/sandboxes/{FIXTURE_SANDBOX_ID}/exec")
    );
    assert_eq!(
        req.headers["authorization"],
        format!("Bearer {FIXTURE_API_KEY}")
    );
    let body: Value = serde_json::from_slice(&req.body).unwrap();
    assert!(!body["command"].as_str().unwrap().contains(FIXTURE_API_KEY));
    body
}

async fn read_request(stream: &mut BufReader<tokio::net::TcpStream>) -> Request {
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    let mut request_line = line.split_whitespace();
    let method = request_line.next().unwrap().to_owned();
    let url = Url::parse(&format!("http://fixture{}", request_line.next().unwrap())).unwrap();

    let mut headers = BTreeMap::new();
    loop {
        line.clear();
        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let size = headers
        .get("content-length")
        .map_or(0, |size| size.parse().unwrap());
    let mut body = vec![0; size];
    stream.read_exact(&mut body).await.unwrap();
    Request {
        method,
        url,
        headers,
        body,
    }
}

pub async fn respond(listener: &TcpListener, status: &str, response: &str) -> Request {
    respond_with_delay(listener, status, response, Duration::ZERO).await
}

pub async fn respond_with_delay(
    listener: &TcpListener,
    status: &str,
    response: &str,
    delay: Duration,
) -> Request {
    timeout(Duration::from_secs(5), async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(socket);
        let req = read_request(&mut stream).await;
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let http = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len(),
        );
        let _ = stream.get_mut().write_all(http.as_bytes()).await;
        req
    })
    .await
    .expect("stub request deadline")
}

pub async fn respond_chunked(listener: &TcpListener, status: &str, chunks: &[&str]) -> Request {
    timeout(Duration::from_secs(5), async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(socket);
        let req = read_request(&mut stream).await;
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        );
        let _ = stream.get_mut().write_all(head.as_bytes()).await;
        for chunk in chunks {
            let frame = format!("{:x}\r\n{chunk}\r\n", chunk.len());
            if stream.get_mut().write_all(frame.as_bytes()).await.is_err() {
                break;
            }
        }
        let _ = stream.get_mut().write_all(b"0\r\n\r\n").await;
        req
    })
    .await
    .expect("stub chunked deadline")
}

/// Accepts one `/exec` HTTP request on `listener` and executes its `command`
/// locally with `sh -c` in `cwd` so Unix tests verify the exact in-sandbox
/// shell logic (paged reads, relative/atomic writes, failed cd) offline.
#[cfg(unix)]
pub async fn respond_by_running_sh_in(
    listener: &TcpListener,
    cwd: &std::path::Path,
) -> (Request, usize) {
    timeout(Duration::from_secs(5), async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(socket);
        let req = read_request(&mut stream).await;
        let req_json: Value = serde_json::from_slice(&req.body).unwrap();
        let cmd = req_json["command"].as_str().unwrap();
        let out = Command::new("sh")
            .args(["-c", cmd])
            .current_dir(cwd)
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        let payload = json!({
            "daemon": {
                "exit_code": out.status.code().unwrap_or(1),
                "clean_stdout": String::from_utf8_lossy(&out.stdout),
                "stderr": String::from_utf8_lossy(&out.stderr),
            }
        })
        .to_string();
        let payload_len = payload.len();
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {payload_len}\r\nConnection: close\r\n\r\n{payload}",
        );
        stream.get_mut().write_all(http.as_bytes()).await.unwrap();
        (req, payload_len)
    })
    .await
    .expect("stub sh deadline")
}

#[cfg(unix)]
pub fn spawn_sh_fixture(
    listener: TcpListener,
    cwd: std::path::PathBuf,
    count: usize,
) -> tokio::task::JoinHandle<Vec<usize>> {
    tokio::spawn(async move {
        let mut sizes = Vec::with_capacity(count);
        for _ in 0..count {
            let (_req, len) = respond_by_running_sh_in(&listener, &cwd).await;
            sizes.push(len);
        }
        sizes
    })
}
