//! Shared HTTP URL validation, redirect blocking, loopback proxy bypass,
//! and bounded response readers for credentialed gateway adapters.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use reqwest::{Client, Response};
use url::{Host, Url};

use hermes_core::errors::GatewayError;

use crate::adapter::BasePlatformAdapter;

pub(crate) const ERROR_BODY_MAX_BYTES: usize = 64 * 1024;
#[cfg(any(feature = "whatsapp", feature = "dingtalk"))]
pub(crate) const API_JSON_MAX_BYTES: usize = 2 * 1024 * 1024;

const LOOPBACK_ADDRS: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
];

fn reject_bad_chars(raw: &str, label: &str) -> Result<(), GatewayError> {
    if raw.is_empty()
        || raw.contains('\\')
        || raw.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(GatewayError::ConnectionFailed(format!(
            "Invalid {label} URL: empty or contains disallowed characters"
        )));
    }
    Ok(())
}

fn validate_port(port: Option<&str>, label: &str) -> Result<(), GatewayError> {
    let valid = port.is_some_and(|p| {
        !p.is_empty()
            && !p.starts_with('0')
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u16>().is_ok()
    });
    if !valid {
        return Err(GatewayError::ConnectionFailed(format!(
            "Invalid {label} URL: invalid port"
        )));
    }
    Ok(())
}

fn split_raw_host<'a>(authority: &'a str, label: &str) -> Result<&'a str, GatewayError> {
    if authority.starts_with('[') {
        let close = authority.find(']').ok_or_else(|| {
            GatewayError::ConnectionFailed(format!("Invalid {label} URL: unclosed IPv6 host"))
        })?;
        let host = &authority[..=close];
        let tail = &authority[close + 1..];
        if !tail.is_empty() {
            validate_port(tail.strip_prefix(':'), label)?;
        }
        return Ok(host);
    }
    if let Some((host, port)) = authority.split_once(':') {
        validate_port(Some(port), label)?;
        return Ok(host);
    }
    Ok(authority)
}

fn check_authority<'a>(authority: &'a str, label: &str) -> Result<&'a str, GatewayError> {
    if authority.is_empty() || authority.contains('%') {
        return Err(GatewayError::ConnectionFailed(format!(
            "Invalid {label} URL: invalid authority"
        )));
    }
    if authority.contains('@') {
        return Err(GatewayError::ConnectionFailed(format!(
            "Invalid {label} URL: embedded credentials are not allowed"
        )));
    }
    split_raw_host(authority, label)
}

fn parse_raw_host<'a>(raw: &'a str, label: &str) -> Result<(&'a str, &'a str), GatewayError> {
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Err(GatewayError::ConnectionFailed(format!(
            "Invalid {label} URL: missing scheme"
        )));
    };
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")) {
        return Err(GatewayError::ConnectionFailed(format!(
            "Invalid {label} URL scheme '{scheme}': only https:// and http:// are allowed"
        )));
    }
    if rest.starts_with('/') {
        return Err(GatewayError::ConnectionFailed(format!(
            "Invalid {label} URL: missing host"
        )));
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Ok((scheme, check_authority(&rest[..end], label)?))
}

fn is_canonical_loopback(raw_host: &str) -> bool {
    raw_host == "127.0.0.1" || raw_host == "[::1]" || raw_host.eq_ignore_ascii_case("localhost")
}

fn is_parsed_loopback_host(host: Host<&str>) -> bool {
    crate::relay::is_loopback_relay_host(&host)
        || matches!(
            host,
            Host::Domain(domain)
                if domain
                    .trim_end_matches('.')
                    .to_ascii_lowercase()
                    .ends_with(".localhost")
        )
}

fn check_loopback_and_scheme(
    scheme: &str,
    raw_host: &str,
    url: &Url,
    label: &str,
    allow_any_http: bool,
) -> Result<bool, GatewayError> {
    let parsed_loopback = url.host().is_some_and(is_parsed_loopback_host);
    if parsed_loopback && !is_canonical_loopback(raw_host) {
        return Err(GatewayError::ConnectionFailed(format!(
            "Invalid {label} URL: non-canonical loopback host"
        )));
    }
    if scheme.eq_ignore_ascii_case("http") && !parsed_loopback && !allow_any_http {
        return Err(GatewayError::ConnectionFailed(format!(
            "Invalid {label} URL: must use https:// outside loopback"
        )));
    }
    Ok(parsed_loopback)
}

fn validate_endpoint_url(
    raw: &str,
    label: &str,
    allow_any_http: bool,
) -> Result<bool, GatewayError> {
    reject_bad_chars(raw, label)?;
    let (scheme, raw_host) = parse_raw_host(raw, label)?;
    let url = Url::parse(raw)
        .map_err(|e| GatewayError::ConnectionFailed(format!("Invalid {label} URL: {e}")))?;
    if url.fragment().is_some() || url.query().is_some() {
        return Err(GatewayError::ConnectionFailed(format!(
            "Invalid {label} URL: query and fragment components are not allowed"
        )));
    }
    check_loopback_and_scheme(scheme, raw_host, &url, label, allow_any_http)
}

fn build_client(base: &BasePlatformAdapter, is_loopback: bool) -> Result<Client, GatewayError> {
    let mut builder = base
        .proxied_client_builder()?
        .redirect(reqwest::redirect::Policy::none())
        .referer(false);
    if is_loopback {
        builder = builder
            .no_proxy()
            .resolve_to_addrs("localhost", &LOOPBACK_ADDRS);
    }
    crate::adapter::build(builder)
}

#[cfg(any(feature = "whatsapp", feature = "dingtalk", test))]
pub(crate) fn build_https_or_loopback_client(
    base: &BasePlatformAdapter,
    raw_url: &str,
    label: &str,
) -> Result<Client, GatewayError> {
    let is_loopback = validate_endpoint_url(raw_url, label, false)?;
    build_client(base, is_loopback)
}

/// For user-configured self-hosted servers: plain `http://` is accepted for
/// any host (LAN, Tailscale, router domains), as the Home Assistant tool
/// backend does. Redirect blocking, URL checks and loopback pinning still apply.
#[cfg(any(feature = "homeassistant", feature = "ntfy"))]
pub(crate) fn build_self_hosted_client(
    base: &BasePlatformAdapter,
    raw_url: &str,
    label: &str,
) -> Result<Client, GatewayError> {
    let is_loopback = validate_endpoint_url(raw_url, label, true)?;
    build_client(base, is_loopback)
}

pub(crate) async fn read_bounded_error_body(mut resp: Response, max_bytes: usize) -> String {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return format!("[error body omitted: {len} bytes exceeds {max_bytes}-byte limit]");
        }
    }
    let mut buf = Vec::new();
    let mut truncated = false;
    while let Ok(Some(chunk)) = resp.chunk().await {
        let remaining = max_bytes.saturating_sub(buf.len());
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        text.push_str("...[truncated]");
    }
    text
}

#[cfg(any(feature = "whatsapp", feature = "dingtalk", test))]
pub(crate) async fn read_bounded_json_value(
    mut resp: Response,
    max_bytes: usize,
) -> Result<serde_json::Value, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(format!(
                "response Content-Length {len} exceeds {max_bytes}-byte limit"
            ));
        }
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > max_bytes.saturating_sub(body.len()) {
            return Err(format!("response body exceeds {max_bytes}-byte limit"));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const IO_TIMEOUT: Duration = Duration::from_secs(5);

    pub(crate) fn userinfo_url(scheme: &str, host: &str) -> String {
        format!("{scheme}://{}{}{}{}{host}", "user", ':', "secret", '@')
    }

    async fn read_headers(sock: &mut TcpStream) -> String {
        let mut req = Vec::new();
        let mut buf = [0u8; 512];
        while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 8192 {
            let n = tokio::time::timeout(IO_TIMEOUT, sock.read(&mut buf))
                .await
                .expect("read request timed out")
                .expect("read request");
            assert!(n > 0, "peer closed before sending HTTP headers");
            req.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&req).into_owned()
    }

    pub(crate) async fn spawn_raw_http_once(
        raw_response: Vec<u8>,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind raw http listener");
        let addr = listener.local_addr().expect("raw http local addr");
        let handle = tokio::spawn(async move {
            let (mut sock, _) = tokio::time::timeout(IO_TIMEOUT, listener.accept())
                .await
                .expect("accept timed out")
                .expect("accept raw http");
            let _ = read_headers(&mut sock).await;
            let _ = tokio::time::timeout(IO_TIMEOUT, sock.write_all(&raw_response)).await;
            let _ = sock.shutdown().await;
        });
        (addr, handle)
    }

    pub(crate) fn chunked_response(status_line: &str, chunks: &[&[u8]]) -> Vec<u8> {
        let mut raw = format!(
            "HTTP/1.1 {status_line}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        for chunk in chunks {
            raw.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            raw.extend_from_slice(chunk);
            raw.extend_from_slice(b"\r\n");
        }
        raw.extend_from_slice(b"0\r\n\r\n");
        raw
    }

    pub(crate) async fn mount_redirect_trap(
        http_method: &str,
        route: &str,
        status: u16,
    ) -> (MockServer, MockServer) {
        let origin = MockServer::start().await;
        let trap = MockServer::start().await;
        Mock::given(method(http_method))
            .and(path(route))
            .respond_with(
                ResponseTemplate::new(status)
                    .insert_header("location", format!("{}/steal", trap.uri())),
            )
            .expect(1)
            .mount(&origin)
            .await;
        Mock::given(path("/steal"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&trap)
            .await;
        (origin, trap)
    }

    pub(crate) async fn spawn_proxy_trap_once() -> (
        SocketAddr,
        Arc<AtomicUsize>,
        tokio::task::JoinHandle<String>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind proxy trap");
        let addr = listener.local_addr().expect("proxy trap addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_ref = Arc::clone(&hits);
        let handle = tokio::spawn(async move {
            let (mut sock, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .expect("proxy trap accept timed out")
                .expect("proxy trap accept");
            hits_ref.fetch_add(1, Ordering::SeqCst);
            let req = read_headers(&mut sock).await;
            let resp =
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = tokio::time::timeout(IO_TIMEOUT, sock.write_all(resp)).await;
            let _ = sock.shutdown().await;
            req.lines().next().unwrap_or_default().to_string()
        });
        (addr, hits, handle)
    }

    pub(crate) async fn run_proxy_subprocess(
        test_path: &str,
        child_env: &str,
        proxy_addr: SocketAddr,
        marker: &str,
    ) {
        let proxy_url = format!("http://{proxy_addr}");
        // nosemgrep: rust.lang.security.current-exe.current-exe
        let exe = std::env::current_exe().expect("test binary path");
        let mut cmd = tokio::process::Command::new(exe);
        cmd.args(["--exact", test_path, "--nocapture", "--color=never"])
            .env(child_env, "1")
            .env("HTTP_PROXY", &proxy_url)
            .env("HTTPS_PROXY", &proxy_url)
            .env("ALL_PROXY", &proxy_url)
            .env("http_proxy", &proxy_url)
            .env("https_proxy", &proxy_url)
            .env("all_proxy", &proxy_url)
            .env("NO_PROXY", "")
            .env("no_proxy", "")
            .kill_on_drop(true);
        let out = tokio::time::timeout(Duration::from_secs(12), cmd.output())
            .await
            .expect("proxy subprocess timed out")
            .expect("spawn proxy subprocess");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains(marker),
            "child failed: status={:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            out.status
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::test_support::{run_proxy_subprocess, spawn_proxy_trap_once, spawn_raw_http_once};
    use super::*;

    const PROXY_CHILD_ENV: &str = "HERMES_GATEWAY_HTTP_GUARD_PROXY_CHILD";
    const PROXY_CHILD_MARKER: &str = "GATEWAY_HTTP_GUARD_PROXY_OK";

    async fn run_proxy_child_assertions() {
        let base = BasePlatformAdapter::new("fixture-token");
        let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}"
            .to_vec();
        let (addr1, srv1) = spawn_raw_http_once(ok.clone()).await;
        let ip_url = format!("http://{addr1}");
        let c1 = build_https_or_loopback_client(&base, &ip_url, "loopback-ip").expect("c1");
        let r1 = c1.get(&ip_url).send().await.expect("ip send");
        assert_eq!(
            read_bounded_json_value(r1, 64).await.expect("json")["ok"],
            true
        );
        srv1.await.expect("srv1");

        let (addr2, srv2) = spawn_raw_http_once(ok).await;
        let lh_url = format!("http://localhost:{}", addr2.port());
        let c2 = build_https_or_loopback_client(&base, &lh_url, "localhost").expect("c2");
        let r2 = c2.get(&lh_url).send().await.expect("localhost send");
        assert_eq!(
            read_bounded_json_value(r2, 64).await.expect("json")["ok"],
            true
        );
        srv2.await.expect("srv2");

        let remote_url = "https://gateway-proxy-check.invalid";
        let c3 = build_https_or_loopback_client(&base, remote_url, "remote").expect("c3");
        assert!(c3.get(remote_url).send().await.is_err());
        println!("{PROXY_CHILD_MARKER}");
    }

    #[tokio::test]
    async fn bounded_readers_accept_a_body_of_exactly_the_limit() {
        let base = BasePlatformAdapter::new("fixture-token");
        let err_raw =
            b"HTTP/1.1 500 Err\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd".to_vec();
        let (addr, srv) = spawn_raw_http_once(err_raw).await;
        let url = format!("http://{addr}");
        let client = build_https_or_loopback_client(&base, &url, "limit").expect("client");
        let resp = client.get(&url).send().await.expect("send");
        assert_eq!(read_bounded_error_body(resp, 4).await, "abcd");
        srv.await.expect("srv");

        let json_raw =
            b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n{\"a\":1}".to_vec();
        let (addr, srv) = spawn_raw_http_once(json_raw).await;
        let url = format!("http://{addr}");
        let client = build_https_or_loopback_client(&base, &url, "limit").expect("client");
        let resp = client.get(&url).send().await.expect("send");
        assert_eq!(
            read_bounded_json_value(resp, 7).await.expect("json")["a"],
            1
        );
        srv.await.expect("srv");
    }

    #[tokio::test]
    async fn loopback_bypasses_proxy_and_remote_uses_proxy_in_isolated_child() {
        if std::env::var_os(PROXY_CHILD_ENV).is_some() {
            run_proxy_child_assertions().await;
            return;
        }
        let (proxy_addr, hits, proxy_task) = spawn_proxy_trap_once().await;
        let (_, module) = module_path!()
            .split_once("::")
            .expect("module path includes crate prefix");
        let test_path =
            format!("{module}::loopback_bypasses_proxy_and_remote_uses_proxy_in_isolated_child");
        run_proxy_subprocess(&test_path, PROXY_CHILD_ENV, proxy_addr, PROXY_CHILD_MARKER).await;
        let line = proxy_task.await.expect("proxy task");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(line, "CONNECT gateway-proxy-check.invalid:443 HTTP/1.1");
    }
}
