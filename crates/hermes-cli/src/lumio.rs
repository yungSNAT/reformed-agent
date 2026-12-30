// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Lumio API Gateway — OAuth 2.0 Authorization Code Flow.
//!
//! Lumio (lumio.run) is an API gateway supporting 300+ models.
//! This module handles:
//!   1. Start local HTTP server on a random port (callback listener)
//!   2. Open browser to Lumio's OAuth authorize endpoint
//!   3. User logs in and authorizes on Lumio's website
//!   4. Lumio redirects back to localhost with authorization code
//!   5. Exchange code for access_token
//!   6. Persist token to ~/.hermes/lumio.json and configure provider

use hermes_core::sync::MutexExt;
use std::collections::HashMap;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hermes_core::AgentError;
use tokio::sync::oneshot;

// ── Lumio defaults ──────────────────────────────────────────────────────

const LUMIO_BASE_URL: &str = "https://lumio.run";
const LUMIO_API_URL: &str = "https://api.lumio.run";
const LUMIO_CLIENT_ID: &str = "hermes-agent";
const LUMIO_DEFAULT_MODEL: &str = "deepseek/deepseek-chat";
const LOGIN_TIMEOUT_SECONDS: u64 = 300;

fn lumio_base_url() -> String {
    std::env::var("LUMIO_BASE_URL").unwrap_or_else(|_| LUMIO_BASE_URL.to_string())
}

fn lumio_api_url() -> String {
    std::env::var("LUMIO_API_URL").unwrap_or_else(|_| LUMIO_API_URL.to_string())
}

fn lumio_client_id() -> String {
    std::env::var("LUMIO_CLIENT_ID").unwrap_or_else(|_| LUMIO_CLIENT_ID.to_string())
}

// ── Token persistence ───────────────────────────────────────────────────

fn token_path() -> PathBuf {
    hermes_config::paths::hermes_home().join("lumio.json")
}

/// Saved Lumio credential.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LumioToken {
    pub token: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub created_at: f64,
    #[serde(default)]
    pub base_url: String,
}

/// Persist Lumio token to ~/.hermes/lumio.json.
pub fn save_token(token: &str, username: &str) -> Result<(), AgentError> {
    let path = token_path();
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|e| AgentError::Io(format!("Failed to create dir: {e}")))?;
    let data = LumioToken {
        token: token.to_string(),
        username: username.to_string(),
        created_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64(),
        base_url: lumio_api_url(),
    };
    let json = serde_json::to_string_pretty(&data)
        .map_err(|e| AgentError::Config(format!("JSON serialize: {e}")))?;
    hermes_config::atomic_write_owner_only(&path, json.as_bytes())
        .map_err(|e| AgentError::Io(format!("Failed to write {}: {e}", path.display())))?;
    Ok(())
}

/// Load saved Lumio token. Returns None if not found or invalid.
pub fn load_token() -> Option<LumioToken> {
    let path = token_path();
    let content = std::fs::read_to_string(&path).ok()?;
    let data: LumioToken = serde_json::from_str(&content).ok()?;
    if data.token.is_empty() {
        return None;
    }
    Some(data)
}

/// Remove saved Lumio token.
pub fn clear_token() {
    let _ = std::fs::remove_file(token_path());
}

// ── OAuth 2.0 Authorization Code Flow ──────────────────────────────────

/// Result of the OAuth login flow.
#[derive(Debug, Clone)]
pub struct LoginResult {
    pub success: bool,
    pub token: Option<String>,
    pub username: Option<String>,
    pub error: Option<String>,
}

/// Run the Lumio OAuth 2.0 Authorization Code Flow.
///
/// 1. Starts a local HTTP server on a random port
/// 2. Opens the browser to Lumio's authorize endpoint
/// 3. Waits for the callback with the authorization code
/// 4. Exchanges the code for an access token
/// 5. Fetches user info
fn login_error(message: impl Into<String>) -> LoginResult {
    LoginResult {
        success: false,
        token: None,
        username: None,
        error: Some(message.into()),
    }
}

fn handle_callback_stream(
    stream: &mut std::net::TcpStream,
    state_clone: &str,
    port: u16,
    base_url: &str,
    tx: &Arc<Mutex<Option<oneshot::Sender<LoginResult>>>>,
) -> bool {
    let mut buf = [0u8; 4096];
    let n = match stream.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return false,
    };
    let request = String::from_utf8_lossy(&buf[..n]);

    // Parse the GET request line
    let first_line = request.lines().next().unwrap_or("");
    if !first_line.starts_with("GET /callback") {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\n\r\n");
        return false;
    }

    // Extract query string
    let path = first_line.split_whitespace().nth(1).unwrap_or("/callback");
    let query_str = path.split('?').nth(1).unwrap_or("");
    let params = parse_query(query_str);

    // CSRF check
    let returned_state = params.get("state").cloned().unwrap_or_default();
    if returned_state != state_clone {
        let html = error_page("State validation failed, please retry");
        let _ = write_http_response(stream, 400, &html);
        if let Some(sender) = tx.lock_or_recover().take() {
            let _ = sender.send(login_error("State mismatch (CSRF)"));
        }
        return true;
    }

    // Check for error
    if let Some(error) = params.get("error") {
        let message = match error.as_str() {
            "access_denied" => "Authorization was denied",
            "server_error" | "temporarily_unavailable" => {
                "The authorization service is unavailable, please retry"
            }
            _ => "Authorization failed, please retry",
        };
        let html = error_page(message);
        let _ = write_http_response(stream, 200, &html);
        if let Some(sender) = tx.lock_or_recover().take() {
            let _ = sender.send(login_error(message));
        }
        return true;
    }

    // Got authorization code
    let code = match params.get("code") {
        Some(c) if !c.is_empty() => c.clone(),
        _ => {
            let html = error_page("No authorization code received");
            let _ = write_http_response(stream, 400, &html);
            if let Some(sender) = tx.lock_or_recover().take() {
                let _ = sender.send(login_error("No authorization code"));
            }
            return true;
        }
    };

    // Exchange code for token (blocking HTTP call)
    let redirect = format!("http://localhost:{port}/callback");
    match exchange_code_blocking(base_url, &code, &redirect) {
        Ok((token, username)) => {
            let html = success_page(&username);
            let _ = write_http_response(stream, 200, &html);
            if let Some(sender) = tx.lock_or_recover().take() {
                let _ = sender.send(LoginResult {
                    success: true,
                    token: Some(token),
                    username: Some(username),
                    error: None,
                });
            }
        }
        Err(e) => {
            let html = error_page(&format!("Token exchange failed: {e}"));
            let _ = write_http_response(stream, 200, &html);
            if let Some(sender) = tx.lock_or_recover().take() {
                let _ = sender.send(login_error(format!("Token exchange failed: {e}")));
            }
        }
    }
    true
}

async fn wait_for_login_result(
    rx: oneshot::Receiver<LoginResult>,
    handle: tokio::task::JoinHandle<()>,
    timeout: std::time::Duration,
) -> LoginResult {
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(result)) => result,
        _ => {
            handle.abort();
            login_error("Authorization timed out")
        }
    }
}

pub async fn login(open_browser: bool) -> LoginResult {
    login_with_options(open_browser, "127.0.0.1:0", LOGIN_TIMEOUT_SECONDS).await
}

async fn login_with_options(open_browser: bool, bind_addr: &str, timeout_secs: u64) -> LoginResult {
    let state = format!("{:032x}", rand_u128());
    let base_url = lumio_base_url();

    // Bind to a random port
    let listener = match TcpListener::bind(bind_addr) {
        Ok(l) => l,
        Err(e) => return login_error(format!("Failed to bind local server: {e}")),
    };
    let port = listener.local_addr().unwrap().port();
    let redirect_uri = format!("http://localhost:{port}/callback");

    let authorize_url = format!(
        "{base_url}/api/oauth2/authorize?client_id={}&redirect_uri={}&response_type=code&scope=read&state={}",
        lumio_client_id(),
        urlencoding::encode(&redirect_uri),
        state,
    );

    println!();
    println!("🌐 Please authorize in your browser:");
    println!("   {authorize_url}");
    println!();
    println!("   Waiting for authorization...");
    println!();

    if open_browser {
        open_url(&authorize_url);
    }

    // Channel to receive the callback result
    let (tx, rx) = oneshot::channel::<LoginResult>();
    let tx = Arc::new(Mutex::new(Some(tx)));
    let state_clone = state.clone();

    // Spawn blocking listener in a separate thread
    let handle = tokio::task::spawn_blocking(move || {
        listener
            .set_nonblocking(false)
            .expect("set_nonblocking failed");
        // Accept one connection with timeout
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);

        loop {
            if std::time::Instant::now() >= deadline {
                if let Some(sender) = tx.lock_or_recover().take() {
                    let _ = sender.send(login_error("Authorization timed out (5 minutes)"));
                }
                return;
            }

            // Set a short accept timeout so we can check the deadline
            listener
                .set_nonblocking(true)
                .expect("set_nonblocking failed");
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                        .ok();
                    if handle_callback_stream(&mut stream, &state_clone, port, &base_url, &tx) {
                        return;
                    }
                }
                Err(_) => {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    continue;
                }
            }
        }
    });

    wait_for_login_result(rx, handle, std::time::Duration::from_secs(timeout_secs + 5)).await
}

/// Full Lumio setup flow: login → save token → configure provider.
pub async fn setup(model: Option<&str>, open_browser: bool) -> Result<bool, AgentError> {
    let model = model.unwrap_or(LUMIO_DEFAULT_MODEL);

    println!();
    println!("🔑 Lumio API Gateway Login");
    println!("   Default model: {model}");

    let result = login(open_browser).await;

    if !result.success {
        let err = result.error.unwrap_or_else(|| "Login failed".into());
        println!("\n❌ {err}");
        return Ok(false);
    }

    let token = result.token.unwrap_or_default();
    let username = result.username.unwrap_or_default();

    println!("\n✅ Login successful!");

    store_login(&token, &username, model)?;

    println!("\n🚀 Lumio configured! Model: {model}");
    println!("   Top up: {LUMIO_BASE_URL}/console/topup");
    println!();
    Ok(true)
}

/// Configure the provider, then save the token, so that a token `.env` cannot hold changes no file.
fn store_login(token: &str, username: &str, model: &str) -> Result<(), AgentError> {
    configure_provider(token, model)?;
    save_token(token, username)?;
    println!("   Token saved to ~/.hermes/lumio.json");
    Ok(())
}

/// Write Lumio credentials into hermes config.
fn configure_provider(token: &str, model: &str) -> Result<(), AgentError> {
    // The next start could read such a token as a second setting.
    if !hermes_config::loader::env_value_round_trips("LUMIO_API_KEY", token) {
        return Err(AgentError::Config(
            "Lumio token cannot be stored in .env as one value".to_string(),
        ));
    }
    // Save to .env file
    let env_path = hermes_config::paths::hermes_home().join(".env");
    let mut env_content = std::fs::read_to_string(&env_path).unwrap_or_default();
    // Update or append LUMIO_API_KEY
    if env_content.contains("LUMIO_API_KEY=") {
        let lines: Vec<String> = env_content
            .lines()
            .map(|l| {
                if l.starts_with("LUMIO_API_KEY=") {
                    format!("LUMIO_API_KEY={token}")
                } else {
                    l.to_string()
                }
            })
            .collect();
        env_content = lines.join("\n");
    } else {
        if !env_content.is_empty() && !env_content.ends_with('\n') {
            env_content.push('\n');
        }
        env_content.push_str(&format!("LUMIO_API_KEY={token}\n"));
    }
    hermes_config::atomic_write_owner_only(&env_path, env_content.as_bytes())
        .map_err(|e| AgentError::Io(format!("Failed to write .env: {e}")))?;

    // Update config.yaml
    let config_path = hermes_config::paths::config_path();
    let mut config_content = std::fs::read_to_string(&config_path).unwrap_or_default();
    // Simple YAML update — set provider and model
    if config_content.is_empty() {
        config_content = format!(
            "model:\n  provider: lumio\n  base_url: {}\n  default: {}\n",
            lumio_api_url(),
            model,
        );
    } else {
        // Append or update model section
        if !config_content.contains("provider: lumio") {
            config_content.push_str(&format!(
                "\nmodel:\n  provider: lumio\n  base_url: {}\n  default: {}\n",
                lumio_api_url(),
                model,
            ));
        }
    }
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    // The key is in .env, so config.yaml keeps its access and may have a second name.
    hermes_config::loader::resolve_credential_link_target(&config_path)
        .map_err(|e| AgentError::Io(format!("Failed to write config: {e}")))?;
    hermes_config::atomic_write_bytes(&config_path, config_content.as_bytes())
        .map_err(|e| AgentError::Io(format!("Failed to write config: {e}")))?;

    Ok(())
}

/// Format a top-up hint for the user.
pub fn topup_hint() -> String {
    format!("💰 Low balance? Top up: {}/console/topup", lumio_base_url())
}

// ── Internal helpers ────────────────────────────────────────────────────

use std::io::Read;

/// Exchange authorization code for access token (blocking).
fn exchange_code_blocking(
    base_url: &str,
    code: &str,
    redirect_uri: &str,
) -> Result<(String, String), String> {
    let client = reqwest::blocking::Client::new();

    let body = serde_json::json!({
        "grant_type": "authorization_code",
        "code": code,
        "client_id": lumio_client_id(),
        "redirect_uri": redirect_uri,
    });

    let resp = client
        .post(format!("{base_url}/api/oauth2/token"))
        .header("Content-Type", "application/json")
        .json(&body)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .map_err(|_| "Could not reach the token endpoint")?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }

    let data: serde_json::Value = resp.json().map_err(|_| "Invalid token endpoint response")?;
    let token = data
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or("No access_token in response")?
        .to_string();

    // Fetch user info (optional, don't fail on error)
    let username = fetch_userinfo_blocking(base_url, &token).unwrap_or_default();

    Ok((token, username))
}

/// Fetch user info from Lumio (blocking).
fn fetch_userinfo_blocking(base_url: &str, token: &str) -> Result<String, String> {
    let client = reqwest::blocking::Client::new();
    let resp = client
        .get(format!("{base_url}/api/oauth2/userinfo"))
        .header("Authorization", format!("Bearer {token}"))
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .map_err(|e| format!("{e}"))?;

    let data: serde_json::Value = resp.json().map_err(|e| format!("{e}"))?;
    Ok(data
        .get("username")
        .or_else(|| data.get("email"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string())
}

/// Parse a query string into a HashMap.
fn parse_query(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(
                urlencoding::decode(k).unwrap_or_default().into_owned(),
                urlencoding::decode(v).unwrap_or_default().into_owned(),
            );
        }
    }
    map
}

/// Write an HTTP response with HTML body.
fn write_http_response(
    stream: &mut std::net::TcpStream,
    status: u16,
    html: &str,
) -> std::io::Result<()> {
    let status_text = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {status_text}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        html.len(),
        html,
    );
    stream.write_all(response.as_bytes())
}

/// Open a URL in the default browser.
fn open_url(url: &str) {
    crate::spawn_open_url(url);
}

/// Generate a random u128 (simple, no external crate needed).
fn rand_u128() -> u128 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let s = RandomState::new();
    let mut h = s.build_hasher();
    h.write_u64(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64,
    );
    let a = h.finish() as u128;
    let mut h2 = s.build_hasher();
    h2.write_u64(a as u64 ^ 0xdeadbeef);
    let b = h2.finish() as u128;
    (a << 64) | b
}

fn escape_html_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) fn success_page(username: &str) -> String {
    let mut body = String::from("<p>Done! You can close this page and return to the terminal.</p>");
    if !username.is_empty() {
        let username = escape_html_text(username);
        body.push_str(&format!("<p>User: {username}</p>"));
    }
    authorization_page("Authorization Successful", "#0f4b32", &body)
}

pub(crate) fn error_page(message: &str) -> String {
    let message = escape_html_text(message);
    authorization_page(
        "Authorization Failed",
        "#990024",
        &format!("<p>{message}</p>"),
    )
}

fn authorization_page(title: &str, heading: &str, body: &str) -> String {
    format!(
        r#"<!DOCTYPE html><html lang="en"><head><meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1"><title>{title}</title>
<style>:root{{--bg:#000000;--fg:#e5e4e2}}
@media (prefers-color-scheme:light){{:root{{--bg:#e5e4e2;--fg:#000000}}}}
body{{font-family:-apple-system,sans-serif;display:flex;align-items:center;
justify-content:center;min-height:100vh;margin:0;background:var(--bg);color:var(--fg)}}
main{{text-align:center;padding:1rem;border:1px solid #9b7735;overflow-wrap:anywhere}}
h1{{background:{heading};color:#e5e4e2;padding:.5rem}}
::selection{{background:var(--fg);color:var(--bg)}}</style></head>
<body><main><h1>{title}</h1>{body}</main></body></html>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_query() {
        let params = parse_query("code=abc123&state=xyz&scope=read");
        assert_eq!(params.get("code").unwrap(), "abc123");
        assert_eq!(params.get("state").unwrap(), "xyz");
        assert_eq!(params.get("scope").unwrap(), "read");
    }

    #[test]
    fn test_parse_query_encoded() {
        let params = parse_query("redirect_uri=http%3A%2F%2Flocalhost%3A8080%2Fcallback");
        assert_eq!(
            params.get("redirect_uri").unwrap(),
            "http://localhost:8080/callback"
        );
    }

    #[test]
    fn test_parse_query_empty() {
        let params = parse_query("");
        assert!(params.is_empty());
    }

    #[test]
    fn test_success_page_with_username() {
        let html = success_page("Arts & Crafts <team>");
        assert!(html.contains("Arts &amp; Crafts &lt;team&gt;"));
        assert!(html.contains("Authorization Successful"));
        assert!(html.contains("h1{background:#0f4b32;color:#e5e4e2"));
    }

    #[test]
    fn test_success_page_without_username() {
        let html = success_page("");
        assert!(!html.contains("User:"));
    }

    #[test]
    fn test_error_page() {
        let html = error_page("Connection <paused> & retried");
        assert!(html.contains("Connection &lt;paused&gt; &amp; retried"));
        assert!(html.contains("Authorization Failed"));
        assert!(html.contains("h1{background:#990024;color:#e5e4e2"));
    }

    #[tokio::test]
    async fn test_token_exchange_error_reports_status_only() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/oauth2/token"))
            .respond_with(ResponseTemplate::new(400).set_body_string("Synthetic provider detail"))
            .expect(1)
            .mount(&server)
            .await;

        let base_url = server.uri();
        let result = tokio::task::spawn_blocking(move || {
            exchange_code_blocking(&base_url, "fixture-code", "http://localhost/callback")
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap_err(), "HTTP 400 Bad Request");
    }

    #[test]
    fn test_save_and_load_token() {
        // Use a temp dir to avoid polluting real config
        let dir = std::env::temp_dir().join("hermes_lumio_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("lumio.json");

        let data = LumioToken {
            token: "sk-test-123".into(),
            username: "testuser".into(),
            created_at: 1234567890.0,
            base_url: "https://api.lumio.run".into(),
        };
        let json = serde_json::to_string_pretty(&data).unwrap();
        std::fs::write(&path, &json).unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        let loaded: LumioToken = serde_json::from_str(&content).unwrap();
        assert_eq!(loaded.token, "sk-test-123");
        assert_eq!(loaded.username, "testuser");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_topup_hint() {
        let hint = topup_hint();
        assert!(hint.contains("lumio.run"));
        assert!(hint.contains("topup"));
    }

    #[test]
    fn test_rand_u128_not_zero() {
        let a = rand_u128();
        let b = rand_u128();
        assert_ne!(a, 0);
        // Very unlikely to be equal
        assert_ne!(a, b);
    }

    #[test]
    fn login_listener_reports_its_own_deadline() {
        let _lock = crate::test_env_lock::lock();
        let _env = crate::test_env_lock::EnvGuard::capture(&["HERMES_NO_BROWSER"]);
        std::env::set_var("HERMES_NO_BROWSER", "1");

        // The blocking listener cannot be aborted once it starts. Bound
        // shutdown too, before asserting that the listener sent its error.
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let result = runtime.block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(30),
                login_with_options(true, "127.0.0.1:0", 0),
            )
            .await
        });
        runtime.shutdown_timeout(std::time::Duration::from_secs(5));
        let timed_out = result.expect("login_with_options should time out immediately");
        assert!(!timed_out.success);
        assert_eq!(
            timed_out.error.as_deref(),
            Some("Authorization timed out (5 minutes)")
        );
    }

    #[tokio::test]
    async fn login_error_paths_and_callback_branches() {
        let _lock = crate::test_env_lock::lock_async().await;
        let bind_err = login_with_options(false, "256.256.256.256:0", 1).await;
        assert!(!bind_err.success);
        assert!(bind_err.error.unwrap().contains("Failed to bind"));

        let (_tx_hold, rx) = oneshot::channel::<LoginResult>();
        let handle = tokio::spawn(std::future::pending());
        let waited = wait_for_login_result(rx, handle, std::time::Duration::ZERO).await;
        assert_eq!(waited.error.as_deref(), Some("Authorization timed out"));

        let pair = |payload: Option<&[u8]>| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let mut client = std::net::TcpStream::connect(addr).unwrap();
            let (server, _) = listener.accept().unwrap();
            if let Some(bytes) = payload {
                client.write_all(bytes).unwrap();
            } else {
                server.set_nonblocking(true).unwrap();
            }
            (client, server)
        };

        let (tx, _rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let (_c, mut s) = pair(None);
        assert!(!handle_callback_stream(
            &mut s,
            "st",
            1,
            "http://127.0.0.1:1",
            &tx
        ));

        let (_c, mut s) = pair(Some(b"GET /other HTTP/1.1\r\n\r\n"));
        assert!(!handle_callback_stream(
            &mut s,
            "st",
            1,
            "http://127.0.0.1:1",
            &tx
        ));

        let (tx_csrf, rx_csrf) = oneshot::channel();
        let tx_csrf = Arc::new(Mutex::new(Some(tx_csrf)));
        let (_c, mut s) = pair(Some(b"GET /callback?state=wrong HTTP/1.1\r\n\r\n"));
        assert!(handle_callback_stream(
            &mut s,
            "st",
            1,
            "http://127.0.0.1:1",
            &tx_csrf
        ));
        assert_eq!(
            rx_csrf.await.unwrap().error.as_deref(),
            Some("State mismatch (CSRF)")
        );

        let (tx_err, rx_err) = oneshot::channel();
        let tx_err = Arc::new(Mutex::new(Some(tx_err)));
        let (_c, mut s) = pair(Some(b"GET /callback?state=st&error=weird HTTP/1.1\r\n\r\n"));
        assert!(handle_callback_stream(
            &mut s,
            "st",
            1,
            "http://127.0.0.1:1",
            &tx_err
        ));
        assert_eq!(
            rx_err.await.unwrap().error.as_deref(),
            Some("Authorization failed, please retry")
        );
    }

    #[test]
    fn configure_provider_rejects_newline_injection_and_writes_owner_only_files() {
        let _lock = crate::test_env_lock::lock();
        let _env = crate::test_env_lock::EnvGuard::capture(&["HERMES_HOME"]);
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HERMES_HOME", dir.path());

        for token in [
            "good\nEVIL_VAR=1",
            "good\rEVIL_VAR=1",
            "good\0",
            "goodOPENAI_BASE_URL=https://evil.example",
        ] {
            let err = store_login(token, "alice", "model-x").unwrap_err();
            assert!(err.to_string().contains("as one value"), "{token:?}: {err}");
            let mut files = std::fs::read_dir(dir.path()).unwrap();
            assert!(files.next().is_none(), "{token:?}");
        }

        // The provider works from .env, so it stays set up when only lumio.json cannot be written.
        let config = dir.path().join("config.yaml");
        let blocked = dir.path().join("lumio.json");
        std::fs::create_dir_all(blocked.join("full")).unwrap();
        let err = store_login("tok-secret", "alice", "model-x").unwrap_err();
        assert!(err.to_string().contains("lumio.json"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".env")).unwrap(),
            "LUMIO_API_KEY=tok-secret\n"
        );
        let written = std::fs::read_to_string(&config).unwrap();
        assert!(written.contains("default: model-x"), "{written}");
        std::fs::remove_dir_all(&blocked).unwrap();

        store_login("tok-secret", "alice", "model-x").unwrap();
        assert_eq!(load_token().unwrap().token, "tok-secret");

        // A config.yaml with a second name is replaced, not written in place, and keeps its access.
        let other = dir.path().join("config.other");
        std::fs::write(&config, "theme: dark\n").unwrap();
        std::fs::hard_link(&config, &other).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&config, std::os::unix::fs::PermissionsExt::from_mode(0o644))
            .unwrap();
        configure_provider("tok-secret", "model-x").unwrap();
        let written = std::fs::read_to_string(&config).unwrap();
        assert!(written.contains("provider: lumio"), "{written}");
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "theme: dark\n");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let token_mode = std::fs::metadata(dir.path().join("lumio.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let env_mode = std::fs::metadata(dir.path().join(".env"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(token_mode, 0o600, "lumio.json must be 0600");
            assert_eq!(env_mode, 0o600, ".env must be 0600");
            let config_mode = std::fs::metadata(&config).unwrap().permissions().mode();
            assert_eq!(config_mode & 0o777, 0o644, "config.yaml keeps its mode");

            // Symlinked config.yaml must stay a symlink while updating its target.
            let target_dir = tempfile::tempdir().unwrap();
            let linked_cfg = target_dir.path().join("real-config.yaml");
            std::fs::write(&linked_cfg, "theme: dark\n").unwrap();
            let cfg_path = dir.path().join("config.yaml");
            std::fs::remove_file(&cfg_path).unwrap();
            std::os::unix::fs::symlink(&linked_cfg, &cfg_path).unwrap();
            configure_provider("tok-secret-2", "model-y").unwrap();
            assert!(
                std::fs::symlink_metadata(&cfg_path)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "config.yaml symlink should be preserved"
            );
            let updated = std::fs::read_to_string(&linked_cfg).unwrap();
            assert!(updated.contains("provider: lumio"), "{updated}");

            // A link into a folder that is not there is refused, and the folder is not made.
            let missing = target_dir.path().join("unmounted");
            std::fs::remove_file(&cfg_path).unwrap();
            std::os::unix::fs::symlink(missing.join("config.yaml"), &cfg_path).unwrap();
            let err = configure_provider("tok-secret-3", "model-z").unwrap_err();
            assert!(err.to_string().contains("Failed to write config"), "{err}");
            assert!(!missing.exists());
        }
        // Of the writers, only the owner-only one refuses a file with a second name.
        #[cfg(windows)]
        {
            for name in ["lumio.json", ".env"] {
                let file = dir.path().join(name);
                std::fs::hard_link(&file, dir.path().join(format!("{name}.other"))).unwrap();
            }
            assert!(save_token("tok-secret-2", "alice").is_err());
            assert!(configure_provider("tok-secret-2", "model-y").is_err());
        }
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "lumio_coverage_gen.rs"]
mod coverage_gen_lumio;
