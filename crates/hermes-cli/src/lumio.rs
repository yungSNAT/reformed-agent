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
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hermes_core::AgentError;
use tokio::sync::oneshot;

pub(crate) mod http_guard;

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
    std::fs::write(&path, &json)
        .map_err(|e| AgentError::Io(format!("Failed to write {}: {e}", path.display())))?;
    // Restrict permissions on Unix
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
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

fn spawn_callback_listener(
    listener: TcpListener,
    state: String,
    port: u16,
    base_url: String,
    timeout_secs: u64,
    tx: Arc<Mutex<Option<oneshot::Sender<LoginResult>>>>,
) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        let _ = listener.set_nonblocking(true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);

        loop {
            if std::time::Instant::now() >= deadline {
                let _ = tx
                    .lock_or_recover()
                    .take()
                    .map(|sender| sender.send(login_error("Authorization timed out (5 minutes)")));
                return;
            }

            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                        .ok();
                    if handle_callback_stream(&mut stream, &state, port, &base_url, &tx) {
                        return;
                    }
                }
                Err(_) => {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
    })
}

async fn login_with_options(open_browser: bool, bind_addr: &str, timeout_secs: u64) -> LoginResult {
    let state = format!("{:032x}", rand_u128());
    let validated_base = match http_guard::validate_base_url(&lumio_base_url(), "Lumio") {
        Ok(url) => url,
        Err(err) => return login_error(err),
    };
    let base_url = validated_base.as_str().to_string();

    let listener = match TcpListener::bind(bind_addr) {
        Ok(l) => l,
        Err(e) => return login_error(format!("Failed to bind local server: {e}")),
    };
    let port = listener.local_addr().map_or(0, |addr| addr.port());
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

    let (tx, rx) = oneshot::channel::<LoginResult>();
    let tx = Arc::new(Mutex::new(Some(tx)));
    let handle = spawn_callback_listener(listener, state, port, base_url, timeout_secs, tx);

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

    // Save token
    save_token(&token, &username)?;
    println!("   Token saved to ~/.hermes/lumio.json");

    // Configure provider
    configure_provider(&token, model)?;

    println!("\n🚀 Lumio configured! Model: {model}");
    println!("   Top up: {LUMIO_BASE_URL}/console/topup");
    println!();
    Ok(true)
}

/// Write Lumio credentials into hermes config.
fn configure_provider(token: &str, model: &str) -> Result<(), AgentError> {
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
    std::fs::write(&env_path, &env_content)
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
    std::fs::write(&config_path, &config_content)
        .map_err(|e| AgentError::Io(format!("Failed to write config: {e}")))?;

    Ok(())
}

/// Format a top-up hint for the user.
pub fn topup_hint() -> String {
    format!("💰 Low balance? Top up: {}/console/topup", lumio_base_url())
}

// ── Internal helpers ────────────────────────────────────────────────────

/// Exchange authorization code for access token (blocking).
fn exchange_code_blocking(
    base_url: &str,
    code: &str,
    redirect_uri: &str,
) -> Result<(String, String), String> {
    let Ok(validated) = http_guard::validate_base_url(base_url, "Lumio") else {
        return Err("Could not reach the token endpoint".to_string());
    };
    let client = http_guard::build_blocking_client(&validated, http_guard::LUMIO_REQUEST_TIMEOUT)?;
    let body = serde_json::json!({
        "grant_type": "authorization_code",
        "code": code,
        "client_id": lumio_client_id(),
        "redirect_uri": redirect_uri,
    });
    let resp = client
        .post(validated.endpoint("/api/oauth2/token"))
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .map_err(|_| "Could not reach the token endpoint".to_string())?;
    let resp = http_guard::ensure_blocking_success(resp)?;
    let bytes = http_guard::read_blocking_bounded_body(
        resp,
        http_guard::LUMIO_MAX_RESPONSE_BYTES,
        &[code],
    )?;
    let data: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "Invalid token endpoint response")?;
    let token = data
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or("No access_token in response")?
        .to_string();
    let username = fetch_userinfo_blocking(validated.as_str(), &token).unwrap_or_default();
    Ok((token, username))
}

/// Fetch user info from Lumio (blocking).
fn fetch_userinfo_blocking(base_url: &str, token: &str) -> Result<String, String> {
    let validated = http_guard::validate_base_url(base_url, "Lumio")?;
    let client = http_guard::build_blocking_client(&validated, http_guard::LUMIO_USERINFO_TIMEOUT)?;
    let resp = client
        .get(validated.endpoint("/api/oauth2/userinfo"))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .map_err(|err| http_guard::redact_reqwest_error(err, &[token]))?;
    let resp = http_guard::ensure_blocking_success(resp)?;
    let bytes = http_guard::read_blocking_bounded_body(
        resp,
        http_guard::LUMIO_MAX_RESPONSE_BYTES,
        &[token],
    )?;
    let data: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|_| "Invalid userinfo endpoint response".to_string())?;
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

/// HTML success page shown after authorization.
fn success_page(username: &str) -> String {
    let user_line = if username.is_empty() {
        String::new()
    } else {
        let username = escape_html_text(username);
        format!(r#"<p style="color:#6c63ff;margin-top:12px">User: {username}</p>"#)
    };
    format!(
        r#"<!DOCTYPE html><html><head><meta charset="UTF-8"><title>Authorization Successful</title>
<style>body{{font-family:-apple-system,sans-serif;display:flex;align-items:center;
justify-content:center;min-height:100vh;background:#0f0c29;color:#fff}}
.c{{text-align:center}}.c .i{{font-size:64px;margin-bottom:16px}}</style></head>
<body><div class="c"><div class="i">✅</div><h2>Authorization Successful</h2>
<p style="color:#888">Done! You can close this page and return to the terminal.</p>{user_line}</div></body></html>"#
    )
}

/// HTML error page shown on authorization failure.
fn error_page(message: &str) -> String {
    let message = escape_html_text(message);
    format!(
        r#"<!DOCTYPE html><html><head><meta charset="UTF-8"><title>Authorization Failed</title>
<style>body{{font-family:-apple-system,sans-serif;display:flex;align-items:center;
justify-content:center;min-height:100vh;background:#0f0c29;color:#fff}}
.c{{text-align:center}}.c .i{{font-size:64px;margin-bottom:16px}}</style></head>
<body><div class="c"><div class="i">❌</div><h2>Authorization Failed</h2>
<p style="color:#ff6b6b">{message}</p></div></body></html>"#
    )
}

#[cfg(test)]
mod tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "lumio_coverage_gen.rs"]
mod coverage_gen_lumio;
