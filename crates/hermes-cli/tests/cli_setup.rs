// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[path = "support/isolated_hermes.rs"]
mod isolated_hermes;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::process::ChildStdout;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn select(
    menu: &mut Lines<BufReader<ChildStdout>>,
    input: &mut (impl AsyncWrite + Unpin),
    label_prefix: &str,
) -> String {
    let mut observed = String::new();
    while let Some(line) = menu.next_line().await.expect("read setup menu") {
        observed.push_str(&line);
        observed.push('\n');
        let Some((marker, label)) = line.trim().split_once(". ") else {
            continue;
        };
        if !label.starts_with(label_prefix) {
            continue;
        }
        // Numbered checklist rows add a selection marker before the number.
        let Some(Ok(choice)) = marker
            .split_whitespace()
            .next_back()
            .map(str::parse::<usize>)
        else {
            continue;
        };
        input
            .write_all(format!("{choice}\n").as_bytes())
            .await
            .expect("choose setup option");
        return observed;
    }
    panic!("setup exited before offering {label_prefix}");
}

fn start_local_setup(home: &Path, catalogue_url: &str) -> tokio::process::Child {
    isolated_hermes::isolated_hermes(home)
        .env("OLLAMA_BASE_URL", catalogue_url)
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("NO_PROXY", "127.0.0.1")
        .arg("setup")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("start setup CLI")
}

async fn run_setup(
    home: &Path,
    catalogue_url: &str,
    mode: &str,
    model_choice: &str,
    answers: &str,
    tools_to_toggle: &[&str],
) -> String {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut child = start_local_setup(home, catalogue_url);
        let mut menu = BufReader::new(child.stdout.take().expect("setup stdout")).lines();
        let mut input = child.stdin.take().expect("setup stdin");

        select(&mut menu, &mut input, mode).await;
        select(&mut menu, &mut input, "Ollama Local").await;
        select(&mut menu, &mut input, model_choice).await;
        input
            .write_all(answers.as_bytes())
            .await
            .expect("finish setup");
        for tool in tools_to_toggle {
            select(&mut menu, &mut input, tool).await;
        }
        if !tools_to_toggle.is_empty() {
            input.write_all(b"\n").await.expect("confirm tools setup");
        }
        drop(input);

        let mut stdout = String::new();
        menu.into_inner()
            .read_to_string(&mut stdout)
            .await
            .expect("read setup result");
        assert!(
            child.wait().await.expect("wait for setup CLI").success(),
            "{stdout}"
        );
        assert!(stdout.contains("Setup complete!"), "{stdout}");
        stdout
    })
    .await
    .expect("setup CLI timed out")
}

#[tokio::test]
async fn setup_can_decline_oauth_and_keep_a_manual_key_in_the_vault() {
    let sandbox = tempfile::tempdir().unwrap();
    let proxy = MockServer::start().await;
    assert!(proxy.address().ip().is_loopback());
    let key = "fixture-setup-key";
    let answers = format!("n\n{key}\ny\n");
    let stdout = run_authenticated_setup(
        isolated_hermes::isolated_hermes(sandbox.path()),
        &proxy.uri(),
        "OpenAI (OAuth/API key)",
        &answers,
        Some("fixture-manual-model"),
    )
    .await;
    assert!(
        stdout.contains("Stored OpenAI key in encrypted vault"),
        "{stdout}"
    );
    assert!(!stdout.contains(key));

    let home = sandbox.path().join("hermes");
    let config_path = home.join("config.yaml");
    let config = hermes_config::load_user_config_file(&config_path).unwrap();
    assert_eq!(config.model.as_deref(), Some("openai:fixture-manual-model"));
    assert!(home.join("auth/tokens.json").is_file());
    assert!(!std::fs::read_to_string(config_path).unwrap().contains(key));

    let result = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes::isolated_hermes(sandbox.path())
            .env("HTTP_PROXY", proxy.uri())
            .env("HTTPS_PROXY", proxy.uri())
            .args(["secrets", "list"])
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(result.status.success(), "{result:?}");
    let listed = String::from_utf8_lossy(&result.stdout);
    assert!(
        listed.contains("openai (env: HERMES_OPENAI_API_KEY)"),
        "{listed}"
    );
    assert!(!listed.contains(key));
}

#[tokio::test]
async fn quick_setup_imports_the_selected_providers_local_oauth_session() {
    use hermes_cli::auth::{CODEX_OAUTH_CLIENT_ID, CODEX_OAUTH_TOKEN_URL, DEFAULT_CODEX_BASE_URL};

    let proxy = MockServer::start().await;
    assert!(proxy.address().ip().is_loopback());
    let token = "local-oauth-setup-fixture";
    for (provider, menu_label, display, answers, model_after_picker) in [
        (
            "openai",
            "OpenAI (OAuth/API key)",
            "OpenAI",
            "y\n",
            Some("fixture-import-model"),
        ),
        (
            "openai-codex",
            "OpenAI Codex",
            "OpenAI Codex",
            "y\nfixture-import-model\n",
            None,
        ),
    ] {
        let sandbox = tempfile::tempdir().unwrap();
        let fixture = sandbox.path().join("fixture-import.json");
        std::fs::write(
            &fixture,
            serde_json::json!({"tokens": {"access_token": token}}).to_string(),
        )
        .unwrap();
        let mut command = isolated_hermes::isolated_hermes(sandbox.path());
        command.env("HERMES_CODEX_AUTH_FILE", &fixture);
        let stdout = run_authenticated_setup(
            command,
            &proxy.uri(),
            menu_label,
            answers,
            model_after_picker,
        )
        .await;
        assert!(
            stdout.contains(&format!("Detected existing {display} OAuth session")),
            "{stdout}"
        );
        assert!(
            stdout.contains(&format!("Stored {display} key in encrypted vault")),
            "{stdout}"
        );
        assert!(!stdout.contains(token));

        let home = sandbox.path().join("hermes");
        let config_path = home.join("config.yaml");
        let config = hermes_config::load_user_config_file(&config_path).unwrap();
        assert_eq!(
            config.model,
            Some(format!("{provider}:fixture-import-model"))
        );
        let settings = &config.llm_providers[provider];
        assert_eq!(settings.base_url.as_deref(), Some(DEFAULT_CODEX_BASE_URL));
        assert_eq!(
            settings.oauth_token_url.as_deref(),
            Some(CODEX_OAUTH_TOKEN_URL)
        );
        assert_eq!(
            settings.oauth_client_id.as_deref(),
            Some(CODEX_OAUTH_CLIENT_ID)
        );
        assert!(settings.api_key.is_none());
        assert!(home.join("auth/tokens.json").is_file());
        assert!(!std::fs::read_to_string(config_path)
            .unwrap()
            .contains(token));
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn quick_setup_reuses_anthropic_and_qwen_oauth_without_refreshing() {
    use hermes_cli::auth::{
        ANTHROPIC_OAUTH_CLIENT_ID, ANTHROPIC_OAUTH_TOKEN_URL, QWEN_OAUTH_CLIENT_ID,
        QWEN_OAUTH_TOKEN_URL,
    };

    let proxy = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/fixture-token"))
        .respond_with(ResponseTemplate::new(503))
        .expect(0)
        .mount(&proxy)
        .await;
    let origin = proxy.uri();
    let access = "synthetic-setup-oauth-access";
    let expires = jiff::Timestamp::now().as_millisecond() + 3_600_000;
    for (provider, menu, source_var, fixture, receipt, token_url, client_id) in [
        (
            "anthropic",
            "Anthropic",
            "CLAUDE_CODE_CREDENTIALS_FILE",
            serde_json::json!({"claudeAiOauth": {
                "accessToken": access,
                "expiresAt": expires
            }}),
            "Detected existing Anthropic OAuth session",
            ANTHROPIC_OAUTH_TOKEN_URL,
            ANTHROPIC_OAUTH_CLIENT_ID,
        ),
        (
            "qwen-oauth",
            "Qwen OAuth",
            "HERMES_QWEN_CLI_AUTH_FILE",
            serde_json::json!({"access_token": access, "expiry_date": expires}),
            "Saved Qwen OAuth state",
            QWEN_OAUTH_TOKEN_URL,
            QWEN_OAUTH_CLIENT_ID,
        ),
    ] {
        let sandbox = tempfile::tempdir().unwrap();
        let source = sandbox.path().join("oauth-fixture.json");
        let contents = fixture.to_string();
        std::fs::write(&source, &contents).unwrap();
        let mut command = isolated_hermes::isolated_hermes(sandbox.path());
        command
            .env(source_var, &source)
            .env(
                "HERMES_ANTHROPIC_OAUTH_TOKEN_URL",
                format!("{origin}/fixture-token"),
            )
            .env(
                "HERMES_QWEN_OAUTH_TOKEN_URL",
                format!("{origin}/fixture-token"),
            );
        let stdout = run_authenticated_setup(command, &origin, menu, "y\n", None).await;
        assert!(stdout.contains(receipt), "{stdout}");
        assert!(
            stdout.contains(&format!("Stored {menu} key in encrypted vault")),
            "{stdout}"
        );
        assert!(!stdout.contains(access));
        assert_eq!(std::fs::read_to_string(&source).unwrap(), contents);

        let home = sandbox.path().join("hermes");
        let config_path = home.join("config.yaml");
        let config = hermes_config::load_user_config_file(&config_path).unwrap();
        assert!(config.model.unwrap().starts_with(&format!("{provider}:")));
        let settings = &config.llm_providers[provider];
        assert_eq!(settings.oauth_token_url.as_deref(), Some(token_url));
        assert_eq!(settings.oauth_client_id.as_deref(), Some(client_id));
        assert!(settings.api_key.is_none());
        assert!(home.join("auth").join("tokens.json").is_file());
        assert!(!std::fs::read_to_string(config_path)
            .unwrap()
            .contains(access));
    }
    proxy.verify().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn quick_setup_saves_the_gemini_provider_and_keeps_the_key_out_of_config() {
    let sandbox = tempfile::tempdir().unwrap();
    let auth_file = sandbox.path().join("gemini-fixture.json");
    let server = MockServer::start().await;
    let origin = server.uri();
    let access = "synthetic-gemini-setup-access";
    let refresh = "synthetic-gemini-setup-refresh";
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": access,
            "refresh_token": refresh,
            "expires_in": 3600,
        })))
        .expect(1)
        .mount(&server)
        .await;

    let stdout = tokio::time::timeout(Duration::from_secs(30), async {
        let mut child = isolated_hermes::isolated_hermes(sandbox.path())
            // The fixture server rejects unmatched requests, including the user-info tunnel.
            .env("PATH", sandbox.path())
            .env("HTTP_PROXY", &origin)
            .env("HTTPS_PROXY", &origin)
            .env("NO_PROXY", "127.0.0.1")
            .env("HERMES_GEMINI_OAUTH_FILE", &auth_file)
            .env("HERMES_GEMINI_OAUTH_TOKEN_URL", format!("{origin}/token"))
            .env("HERMES_GEMINI_CLIENT_ID", "fixture-gemini-client")
            .env(
                "HERMES_GEMINI_CLIENT_SECRET",
                "fixture-gemini-client-secret",
            )
            .env("HERMES_GEMINI_PROJECT_ID", "fixture-project")
            .arg("setup")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start Gemini setup");
        let mut menu = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut input = child.stdin.take().unwrap();
        select(&mut menu, &mut input, "Quick setup").await;
        select(&mut menu, &mut input, "Google Gemini CLI").await;
        input.write_all(b"y\n").await.unwrap();
        drop(input);

        let authorization = loop {
            let line = menu
                .next_line()
                .await
                .unwrap()
                .expect("Gemini authorisation URL");
            if line.trim().starts_with("https://accounts.google.com/") {
                break reqwest::Url::parse(line.trim()).unwrap();
            }
        };
        let parameters: std::collections::HashMap<_, _> =
            authorization.query_pairs().into_owned().collect();
        let mut callback = reqwest::Url::parse(&parameters["redirect_uri"]).unwrap();
        assert_eq!(callback.scheme(), "http");
        assert_eq!(callback.host_str(), Some("127.0.0.1"));
        assert_eq!(callback.path(), "/oauth2callback");
        callback
            .query_pairs_mut()
            .append_pair("state", &parameters["state"])
            .append_pair("code", "fixture-authorization");
        let response = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .get(callback)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);

        let mut stdout = String::new();
        menu.into_inner().read_to_string(&mut stdout).await.unwrap();
        assert!(child.wait().await.unwrap().success(), "{stdout}");
        stdout
    })
    .await
    .expect("Gemini setup timed out");

    assert!(
        stdout.contains("Saved Google Gemini OAuth state"),
        "{stdout}"
    );
    assert!(stdout.contains("Setup complete!"), "{stdout}");
    assert!(!stdout.contains(access));
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(auth_file).unwrap()).unwrap();
    assert!(state["access"] == access);
    assert_eq!(state["project_id"], "fixture-project");
    let home = sandbox.path().join("hermes");
    let store = hermes_auth::FileTokenStore::new(home.join("auth/tokens.json"))
        .await
        .unwrap();
    let credential = store.get("google-gemini-cli").await.unwrap();
    assert!(credential.access_token == access);
    assert!(credential.refresh_token.as_deref() == Some(refresh));
    let config_path = home.join("config.yaml");
    let config = hermes_config::load_user_config_file(&config_path).unwrap();
    assert!(config.model.unwrap().starts_with("google-gemini-cli:"));
    let settings = &config.llm_providers["google-gemini-cli"];
    assert_eq!(
        settings.base_url.as_deref(),
        Some(hermes_cli::auth::DEFAULT_GEMINI_CLOUDCODE_BASE_URL)
    );
    assert!(settings.api_key.is_none());
    assert!(!std::fs::read_to_string(config_path)
        .unwrap()
        .contains(access));
    server.verify().await;
}

#[cfg(unix)]
#[tokio::test]
async fn quick_setup_refreshes_imported_nous_credentials_and_saves_managed_tools_preference() {
    use base64::{engine::general_purpose, Engine as _};
    use serde_json::json;
    use wiremock::matchers::header;

    let server = MockServer::start().await;
    let portal = server.uri();
    let inference_url = format!("{portal}/inference/v1");
    let sealing_key = general_purpose::STANDARD.encode([0u8; 32]);
    let initial_refresh = "setup-original-renewal";
    let rotated_refresh = "setup-rotated-renewal";
    let fixture_token = |subject| {
        let payload = json!({
            "sub": subject,
            "exp": jiff::Timestamp::now().as_second() + 3600,
            "scope": "inference:invoke",
        });
        format!(
            "e30.{}.fixture",
            general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap())
        )
    };
    let original = fixture_token("original");
    let rotated = fixture_token("rotated");
    Mock::given(method("POST"))
        .and(path("/api/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": rotated,
            "refresh_token": rotated_refresh,
            "expires_in": 3600,
            "scope": "inference:invoke",
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/inference/v1/models"))
        .and(header("authorization", format!("Bearer {rotated}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": "fixture-nous-model"}],
        })))
        .expect(2)
        .mount(&server)
        .await;

    for (index, (answer, setting)) in [("y\ny\n", "1"), ("y\nn\n", "0")].into_iter().enumerate() {
        let sandbox = tempfile::tempdir().unwrap();
        let source = sandbox.path().join("nous-import-fixture.json");
        let home = sandbox.path().join("hermes");
        std::fs::create_dir_all(home.join("auth")).unwrap();
        std::fs::write(
            &source,
            serde_json::to_vec(&json!({
                "portal_base_url": portal,
                "inference_base_url": inference_url,
                "client_id": "setup-fixture-client",
                "scope": "inference:invoke",
                "token_type": "Bearer",
                "access_token": original,
                "refresh_token": initial_refresh,
                "obtained_at": hermes_core::time::now_rfc3339(),
            }))
            .unwrap(),
        )
        .unwrap();

        let stderr_path = sandbox.path().join("setup.stderr");
        let mut command = isolated_hermes::isolated_hermes(sandbox.path());
        command
            .env("NO_PROXY", "127.0.0.1")
            .env("HERMES_NOUS_OAUTH_FILE", &source)
            .env("HERMES_PORTAL_BASE_URL", &portal)
            .env("NOUS_INFERENCE_BASE_URL", &inference_url)
            .env("HERMES_TOKEN_STORE_KEY_B64", &sealing_key)
            .stderr(Stdio::from(std::fs::File::create(&stderr_path).unwrap()));
        let stdout = run_authenticated_setup(
            command,
            &portal,
            "Nous",
            answer,
            Some("fixture-setup-model"),
        )
        .await;
        assert!(stdout.contains("Detected existing Nous OAuth session"));
        assert!(stdout.contains("Enable Nous managed tool-gateway integrations"));
        assert!(stdout.contains("Stored Nous key in encrypted vault"));
        assert!(stdout.contains("fixture-nous-model"));

        let requests = server.received_requests().await.unwrap();
        let exchanges: Vec<_> = requests
            .iter()
            .filter(|request| request.url.path() == "/api/oauth/token")
            .collect();
        assert_eq!(exchanges.len(), index + 1);
        let exchange = exchanges[index];
        let mut form_url = exchange.url.clone();
        form_url.set_query(Some(std::str::from_utf8(&exchange.body).unwrap()));
        let form: std::collections::HashMap<_, _> = form_url.query_pairs().into_owned().collect();
        assert_eq!(form.len(), 3);
        assert_eq!(form["grant_type"], "refresh_token");
        assert_eq!(form["client_id"], "setup-fixture-client");
        assert!(form["refresh_token"] == initial_refresh);
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.url.path() == "/inference/v1/models")
                .count(),
            index + 1
        );

        let config_path = home.join("config.yaml");
        let config = hermes_config::load_user_config_file(&config_path).unwrap();
        assert_eq!(config.model.as_deref(), Some("nous:fixture-setup-model"));
        let nous = &config.llm_providers["nous"];
        assert_eq!(nous.base_url.as_deref(), Some(inference_url.as_str()));
        assert_eq!(
            nous.oauth_token_url.as_deref(),
            Some(format!("{portal}/api/oauth/token").as_str())
        );
        assert_eq!(
            nous.oauth_client_id.as_deref(),
            Some("setup-fixture-client")
        );
        assert!(nous.api_key.is_none());
        assert!(home.join("auth/tokens.json").is_file());
        let generated_settings = std::fs::read_to_string(home.join(".env")).unwrap();
        assert!(generated_settings
            .lines()
            .filter_map(hermes_config::dotenv_assignment)
            .any(|(key, value)| key == "HERMES_ENABLE_NOUS_MANAGED_TOOLS" && value == setting));

        let stderr = std::fs::read_to_string(stderr_path).unwrap();
        let saved_config = std::fs::read_to_string(config_path).unwrap();
        for output in [&stdout, &stderr, &saved_config, &generated_settings] {
            for value in [
                original.as_str(),
                rotated.as_str(),
                initial_refresh,
                rotated_refresh,
            ] {
                assert!(
                    !output.contains(value),
                    "setup exposed a fixture credential"
                );
            }
        }

        let fresh = tokio::time::timeout(
            Duration::from_secs(15),
            isolated_hermes::isolated_hermes(sandbox.path())
                .env("HERMES_TOKEN_STORE_KEY_B64", &sealing_key)
                .env("HTTP_PROXY", &portal)
                .env("HTTPS_PROXY", &portal)
                .args(["secrets", "list"])
                .output(),
        )
        .await
        .expect("vault listing timed out")
        .unwrap();
        assert!(fresh.status.success(), "{fresh:?}");
        assert!(String::from_utf8_lossy(&fresh.stdout).contains("nous (env: NOUS_API_KEY)"));
    }
    server.verify().await;
}

#[tokio::test]
async fn quick_setup_keeps_provider_specific_authentication_prompts() {
    let proxy = MockServer::start().await;
    for (menu, provider, answer, guidance) in [
        (
            "Nous",
            "nous",
            "n\n\n",
            "Nous managed tool-gateway integrations require Nous OAuth login",
        ),
        (
            "AWS Bedrock",
            "bedrock",
            "",
            "AWS Bedrock uses AWS credential chain (env/profile/role). Skipping API key prompt.",
        ),
    ] {
        let sandbox = tempfile::tempdir().unwrap();
        let mut command = isolated_hermes::isolated_hermes(sandbox.path());
        command.env("AWS_REGION", "ap-southeast-2");
        let stdout =
            run_authenticated_setup(command, &proxy.uri(), menu, answer, Some("fixture-model"))
                .await;
        assert!(stdout.contains(guidance), "{stdout}");
        let home = sandbox.path().join("hermes");
        let config = hermes_config::load_user_config_file(&home.join("config.yaml")).unwrap();
        assert_eq!(
            config.model.as_deref(),
            Some(format!("{provider}:fixture-model").as_str())
        );
        assert!(config
            .llm_providers
            .get(provider)
            .is_none_or(|settings| settings.api_key.is_none()));
        assert!(!home.join("auth/tokens.json").exists());
    }
}

async fn run_authenticated_setup(
    mut command: tokio::process::Command,
    proxy: &str,
    provider: &str,
    answers: &str,
    model_after_picker: Option<&str>,
) -> String {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut child = command
            .env("HTTP_PROXY", proxy)
            .env("HTTPS_PROXY", proxy)
            .env("ALL_PROXY", proxy)
            .arg("setup")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut menu = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut input = child.stdin.take().unwrap();
        select(&mut menu, &mut input, "Quick setup").await;
        select(&mut menu, &mut input, provider).await;
        input.write_all(answers.as_bytes()).await.unwrap();
        let mut stdout = String::new();
        if let Some(model) = model_after_picker {
            stdout = select(&mut menu, &mut input, "Custom model ID").await;
            input
                .write_all(format!("{model}\n").as_bytes())
                .await
                .unwrap();
        }
        drop(input);
        menu.into_inner().read_to_string(&mut stdout).await.unwrap();
        assert!(child.wait().await.unwrap().success(), "{stdout}");
        assert!(stdout.contains("Setup complete!"), "{stdout}");
        stdout
    })
    .await
    .expect("authenticated setup timed out")
}

/// Opens a terminal for a child's input and returns the end the test types into.
#[cfg(unix)]
fn terminal_input() -> (std::fs::File, std::os::fd::OwnedFd) {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::ptr::null_mut;

    let (mut typing, mut terminal) = (-1, -1);
    // SAFETY: both descriptors are valid for writes, and null asks for the defaults.
    let opened = unsafe {
        libc::openpty(
            &mut typing,
            &mut terminal,
            null_mut(),
            null_mut(),
            null_mut(),
        )
    };
    assert_eq!(opened, 0, "{}", std::io::Error::last_os_error());
    // SAFETY: openpty succeeded, so both descriptors are open and owned only here.
    let (typing, terminal) =
        unsafe { (OwnedFd::from_raw_fd(typing), OwnedFd::from_raw_fd(terminal)) };
    (typing.into(), terminal)
}

/// Runs quick setup with a terminal for input. Nothing can reach a real provider.
#[cfg(unix)]
async fn setup_at_a_terminal(
    home: &std::path::Path,
    provider: &str,
    before_model: &[u8],
    after_model: &[u8],
) -> String {
    let proxy = MockServer::start().await;
    let (typing, terminal) = terminal_input();
    let mut typing = tokio::fs::File::from_std(typing);
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut child = isolated_hermes::isolated_hermes(home)
            .env("HTTP_PROXY", proxy.uri())
            .env("HTTPS_PROXY", proxy.uri())
            .env("NO_PROXY", "127.0.0.1")
            // Refuses every address that is not on this computer.
            .env("HERMES_CLOUD_ESCALATION", "never")
            .arg("setup")
            .stdin(terminal)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut menu = BufReader::new(child.stdout.take().unwrap()).lines();
        select(&mut menu, &mut typing, "Quick setup").await;
        select(&mut menu, &mut typing, provider).await;
        typing.write_all(before_model).await.unwrap();
        let mut stdout = select(&mut menu, &mut typing, "Custom model ID").await;
        typing.write_all(after_model).await.unwrap();
        menu.into_inner().read_to_string(&mut stdout).await.unwrap();
        assert!(child.wait().await.unwrap().success(), "{stdout}");
        stdout
    })
    .await
    .expect("setup timed out")
}

#[cfg(unix)]
#[tokio::test]
async fn an_accepted_key_keeps_its_address_when_config_is_overwritten() {
    let gateway = MockServer::start().await;
    let reply = serde_json::json!({
        "id": "1",
        "object": "chat.completion",
        "model": "fixture-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "ok"},
            "finish_reason": "stop"
        }]
    });
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(reply))
        .expect(1)
        .mount(&gateway)
        .await;
    let sandbox = tempfile::tempdir().unwrap();
    let config_path = sandbox.path().join("hermes/config.yaml");
    let saved = format!("{}/v1", gateway.uri());
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    let config = format!("llm_providers:\n  deepseek:\n    base_url: {saved}\n");
    std::fs::write(&config_path, config).unwrap();

    // Test the key, no vault, then overwrite config.yaml.
    let answers = b"fixture-key\ny\nn\n";
    let stdout =
        setup_at_a_terminal(sandbox.path(), "DeepSeek", answers, b"fixture-model\ny\n").await;

    assert!(
        stdout.contains("DeepSeek at 127.0.0.1 accepted the key."),
        "{stdout}"
    );
    let config = hermes_config::load_user_config_file(&config_path).unwrap();
    let deepseek = &config.llm_providers["deepseek"];
    assert!(deepseek.api_key.as_deref() == Some("fixture-key"));
    assert_eq!(deepseek.base_url.as_deref(), Some(saved.as_str()));
}

/// Starts the program with `terminal` for input. Nothing can reach a real service.
#[cfg(unix)]
fn start_at_a_terminal(
    home: &Path,
    proxy: &MockServer,
    args: &[&str],
    terminal: std::os::fd::OwnedFd,
) -> (tokio::process::Child, ChildStdout) {
    let mut child = isolated_hermes::isolated_hermes(home)
        .env("HTTPS_PROXY", proxy.uri())
        .args(args)
        .stdin(terminal)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let output = child.stdout.take().unwrap();
    (child, output)
}

/// Reads until `output` ends with `text`.
#[cfg(unix)]
async fn read_until(output: &mut (impl tokio::io::AsyncRead + Unpin), text: &str) -> String {
    let mut seen = Vec::new();
    while !seen.ends_with(text.as_bytes()) {
        let next = tokio::time::timeout(Duration::from_secs(30), output.read_u8()).await;
        seen.push(next.expect(text).expect(text));
    }
    String::from_utf8(seen).unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn a_token_is_not_shown_as_it_is_typed_at_a_terminal() {
    use std::io::{Read, Write};

    let sandbox = tempfile::tempdir().unwrap();
    let proxy = MockServer::start().await;
    let login = ["auth", "login", "telegram"];
    let (mut typing, terminal) = terminal_input();
    let ours = terminal.try_clone().unwrap();
    let (mut child, mut output) = start_at_a_terminal(sandbox.path(), &proxy, &login, ours);
    for (question, typed, reply) in [
        (
            "(from @BotFather): (hidden) ",
            "fixture-first-token",
            "19 characters read\n",
        ),
        ("Test this token with Telegram now?", "y", ""),
        (
            "keep this one: (hidden) ",
            "\x1afixture-second-token",
            "20 characters read\n",
        ),
        ("keep this one: (hidden) ", "", "\n"),
    ] {
        read_until(&mut output, question).await;
        writeln!(typing, "{typed}").unwrap();
        assert_eq!(read_until(&mut output, reply).await, reply);
    }

    let ended = tokio::time::timeout(Duration::from_secs(30), child.wait()).await;
    assert!(ended.unwrap().unwrap().success());
    let modes = rustix::termios::tcgetattr(&terminal).unwrap().local_modes;
    assert!(modes.contains(rustix::termios::LocalModes::ECHO));

    // The terminal showed the only visible answer, and shows what is typed next.
    writeln!(typing, "z").unwrap();
    let mut shown = [0; 6];
    typing.read_exact(&mut shown).unwrap();
    assert_eq!(String::from_utf8_lossy(&shown), "y\r\nz\r\n");
}

#[cfg(unix)]
#[tokio::test]
async fn setup_and_the_vault_hide_a_key_typed_at_a_terminal() {
    let sandbox = tempfile::tempdir().unwrap();
    let proxy = MockServer::start().await;
    let vault = ["secrets", "set", "openai"];
    let (_typing, terminal) = terminal_input();
    let (_child, mut output) = start_at_a_terminal(sandbox.path(), &proxy, &vault, terminal);
    read_until(&mut output, "'openai': (hidden) ").await;

    let (typing, terminal) = terminal_input();
    let (_child, output) = start_at_a_terminal(sandbox.path(), &proxy, &["setup"], terminal);
    let mut typing = tokio::fs::File::from_std(typing);
    let mut menu = BufReader::new(output).lines();
    select(&mut menu, &mut typing, "Quick setup").await;
    select(&mut menu, &mut typing, "OpenAI (OAuth/API key)").await;
    // No sign-in, so setup asks for a key.
    typing.write_all(b"n\n").await.unwrap();
    read_until(&mut menu.into_inner(), "to skip): (hidden) ").await;
}

/// Runs `auth login` with a terminal for input and returns what it printed.
#[cfg(unix)]
async fn sign_in_at_a_terminal(home: &Path, platform: &str, answers: &[u8]) -> String {
    // Refuses every tunnel, so no platform is reached.
    let proxy = MockServer::start().await;
    let (typing, terminal) = terminal_input();
    let mut typing = tokio::fs::File::from_std(typing);
    typing.write_all(answers).await.unwrap();
    let run = isolated_hermes::isolated_hermes(home)
        .env("HTTPS_PROXY", proxy.uri())
        .args(["auth", "login", platform])
        .stdin(terminal)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("sign-in timed out")
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{stdout}");
    stdout
}

#[cfg(unix)]
#[tokio::test]
async fn a_bot_token_typed_at_a_terminal_can_be_tested_before_it_is_saved() {
    for (platform, label) in [
        ("telegram", "Telegram"),
        ("discord", "Discord"),
        ("slack", "Slack"),
    ] {
        let sandbox = tempfile::tempdir().unwrap();
        // Test the first token, type a second and keep it, then skip the other questions.
        let answers = b"fixture-first-token\ny\nfixture-second-token\n\n\n\n\n";
        let stdout = sign_in_at_a_terminal(sandbox.path(), platform, answers).await;
        let question = format!("Test this token with {label} now?");
        assert!(stdout.contains(&question), "{stdout}");
        let failed = format!("Could not confirm the token. {label} could not be reached.");
        assert_eq!(stdout.matches(&failed).count(), 2, "{stdout}");
        assert!(!stdout.contains("fixture-"), "{stdout}");
        let config =
            hermes_config::load_user_config_file(&sandbox.path().join("hermes/config.yaml"))
                .unwrap();
        assert!(config.platforms[platform].token.as_deref() == Some("fixture-second-token"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_token_for_another_discord_address_is_saved_without_a_test() {
    let sandbox = tempfile::tempdir().unwrap();
    let config_path = sandbox.path().join("hermes/config.yaml");
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    let config = "platforms:\n  discord:\n    api_base_url: https://relay.example/api\n";
    std::fs::write(&config_path, config).unwrap();

    // Skips the 3 other questions. The spare lines let a wrongly offered test finish too.
    let answers = b"fixture-token\n\n\n\n\n\n";
    let stdout = sign_in_at_a_terminal(sandbox.path(), "discord", answers).await;

    assert!(!stdout.contains("Test this token"), "{stdout}");
    let config = hermes_config::load_user_config_file(&config_path).unwrap();
    assert!(config.platforms["discord"].token.as_deref() == Some("fixture-token"));
}

#[cfg(unix)]
#[tokio::test]
async fn setup_at_a_terminal_offers_to_test_the_key_before_saving_it() {
    let sandbox = tempfile::tempdir().unwrap();
    // No sign-in, first key, test it, second key, keep it, no vault.
    let answers = b"n\nfixture-first-key\ny\nfixture-second-key\n\nn\n";
    let stdout = setup_at_a_terminal(
        sandbox.path(),
        "OpenAI (OAuth/API key)",
        answers,
        b"fixture-model\n",
    )
    .await;

    assert!(
        stdout.contains("Test this key with OpenAI now?"),
        "{stdout}"
    );
    assert_eq!(
        stdout.matches("Could not confirm the key.").count(),
        2,
        "{stdout}"
    );
    assert!(stdout.contains("cloud_escalation=never"), "{stdout}");
    assert!(!stdout.contains("fixture-first-key"), "{stdout}");
    let config =
        hermes_config::load_user_config_file(&sandbox.path().join("hermes/config.yaml")).unwrap();
    assert!(config.llm_providers["openai"].api_key.as_deref() == Some("fixture-second-key"));
}

#[tokio::test]
async fn cancelling_setup_at_each_menu_leaves_the_profile_unconfigured() {
    let catalogue = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"id": "fixture-model"}]
        })))
        .expect(1)
        .mount(&catalogue)
        .await;

    for (steps, prompt) in [
        (2, "Select Ollama Local model"),
        (1, "Select provider"),
        (0, "Choose setup mode"),
    ] {
        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("hermes");
        let mut child = start_local_setup(sandbox.path(), &format!("{}/v1", catalogue.uri()));
        let mut menu = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut input = child.stdin.take().unwrap();
        let mut stdout = String::new();
        tokio::time::timeout(Duration::from_secs(15), async {
            for label in ["Quick setup", "Ollama Local"].into_iter().take(steps) {
                select(&mut menu, &mut input, label).await;
            }
            // The numbered menu returns the same unconfirmed selection as Esc.
            input.write_all(b"q\n").await.unwrap();
            menu.into_inner().read_to_string(&mut stdout).await.unwrap();
            assert!(child.wait().await.unwrap().success());
        })
        .await
        .expect("setup must stop without asking another question");
        assert!(stdout.contains(prompt), "{stdout}");
        assert!(stdout.contains("Setup cancelled."), "{stdout}");
        assert!(stdout.contains("reformed setup"), "{stdout}");
        assert!(!stdout.contains("Setup complete"), "{stdout}");
        assert!(!home.join("config.yaml").exists());
        assert!(!home.join("profiles/default.yaml").exists());
    }
}

#[tokio::test]
async fn setup_discovers_a_local_model_and_preserves_existing_configuration() {
    let service = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [
                {"id": "  fixture-catalog-model  "},
                {"id": "FIXTURE-CATALOG-MODEL"},
                {"id": ""},
                {"unknown": true}
            ]
        })))
        // The quick rerun reuses the persisted catalogue from full setup.
        .expect(1)
        .mount(&service)
        .await;
    let catalogue_url = format!("{}/v1", service.uri());
    let sandbox = tempfile::tempdir().expect("temporary CLI home");
    let home = sandbox.path().join("hermes");

    let full = run_setup(
        sandbox.path(),
        &catalogue_url,
        "Full setup",
        "ollama-local:fixture-catalog-model",
        "Fixture persona\nn\n",
        &[],
    )
    .await;
    assert!(full.contains("Wrote config.yaml"), "{full}");
    assert!(full.contains("Created default profile"), "{full}");
    assert!(full.contains("Created SOUL.md"), "{full}");
    let config_path = home.join("config.yaml");
    let config =
        hermes_config::load_user_config_file(&config_path).expect("generated configuration");
    assert_eq!(
        config.model.as_deref(),
        Some("ollama-local:fixture-catalog-model")
    );
    assert_eq!(config.personality.as_deref(), Some("Fixture persona"));
    assert_eq!(
        config.llm_providers["ollama-local"].base_url.as_deref(),
        Some("http://127.0.0.1:11434/v1")
    );
    let profile_path = home.join("profiles/default.yaml");
    let profile = std::fs::read_to_string(&profile_path).expect("generated profile");
    assert!(profile.contains("model: ollama-local:fixture-catalog-model"));
    assert!(profile.contains("personality: Fixture persona"));

    let original = std::fs::read(&config_path).expect("original configuration");
    let soul_path = home.join("SOUL.md");
    std::fs::write(&soul_path, "# Fixture prompt\n").expect("personalised prompt");
    // The last one is a script that stops before the final question.
    for answer in ["n\n", " NO \n", "maybe\n", ""] {
        let quick = run_setup(
            sandbox.path(),
            &catalogue_url,
            "Quick setup",
            "Custom model ID",
            &format!("fixture-other-model\n{answer}"),
            &[],
        )
        .await;
        assert!(
            quick.contains("Your provider and model were not changed."),
            "{quick}"
        );
        assert_eq!(
            std::fs::read(&config_path).expect("preserved configuration"),
            original,
            "{answer:?}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(profile_path).expect("preserved profile"),
        profile
    );
    assert_eq!(
        std::fs::read_to_string(soul_path).expect("preserved prompt"),
        "# Fixture prompt\n"
    );
}

async fn run_broken_setup(
    root: &Path,
    url: &str,
    legacy: &Path,
    answers: &Path,
) -> std::process::Output {
    tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes::isolated_hermes(root)
            .env("OLLAMA_BASE_URL", url)
            .env("HERMES_SETUP_IMPORT_ENV_PATH", legacy)
            .stdin(std::fs::File::open(answers).unwrap())
            .arg("setup")
            .output(),
    )
    .await
    .expect("invalid settings must fail without waiting for input")
    .unwrap()
}

#[tokio::test]
async fn setup_preserves_files_blocking_required_directories_and_retries() {
    for name in ["profiles", "sessions", "logs", "skills"] {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path();
        let home = root.join("hermes");
        tokio::fs::create_dir(&home).await.unwrap();
        let blocked = home.join(name);
        tokio::fs::write(&blocked, "keep").await.unwrap();
        let answers = root.join("answers.txt");
        tokio::fs::write(&answers, "q\n").await.unwrap();
        let legacy = root.join("absent");
        let setup = || run_broken_setup(root, "http://127.0.0.1:1", &legacy, &answers);

        let failed = setup().await;
        let error = String::from_utf8_lossy(&failed.stderr);
        assert!(
            !failed.status.success(),
            "{name} was accepted as a directory"
        );
        assert!(error.contains(&blocked.display().to_string()), "{error}");
        assert!(!String::from_utf8_lossy(&failed.stdout).contains("Choose setup mode"));
        assert_eq!(tokio::fs::read_to_string(&blocked).await.unwrap(), "keep");
        assert!(!tokio::fs::try_exists(home.join("config.yaml"))
            .await
            .unwrap());

        tokio::fs::rename(&blocked, root.join("saved"))
            .await
            .unwrap();
        let retry = setup().await;
        assert!(
            retry.status.success()
                && tokio::fs::metadata(&blocked)
                    .await
                    .is_ok_and(|m| m.is_dir())
        );
        assert!(String::from_utf8_lossy(&retry.stdout).contains("Setup cancelled."));
    }
}

#[tokio::test]
async fn setup_rejects_broken_settings_before_import_or_provider_selection() {
    let catalogue = MockServer::start().await;
    let url = format!("{}/v1", catalogue.uri());
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    let home = root.join("hermes");
    std::fs::create_dir(&home).unwrap();
    let config = home.join("config.yaml");
    let legacy = root.join("legacy.txt");
    std::fs::write(&legacy, "FIXTURE_SETTING=yes\n").unwrap();
    let answers = root.join("answers.txt");
    std::fs::write(&answers, "n\nq\n").unwrap();

    for invalid in [
        "model: [\n",
        "platforms:\n  telegram:\n    allowed_users: fixture\n",
        "max_turns: 0\n",
    ] {
        std::fs::write(&config, invalid).unwrap();
        let output = run_broken_setup(root, &url, &legacy, &answers).await;
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.contains("Import missing keys"), "{stdout}");
        assert!(!stdout.contains("Choose setup mode"), "{stdout}");
        assert!(!output.status.success(), "{stdout}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("Configuration error"));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), invalid);
        assert!(!home.join(".env").exists() && !home.join("profiles/default.yaml").exists());
    }
    assert!(catalogue.received_requests().await.unwrap().is_empty());

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"data": [{"id": "fixed"}]})),
        )
        .mount(&catalogue)
        .await;
    std::fs::write(&config, "max_turns: 40\n").unwrap();
    run_setup(root, &url, "Quick setup", "ollama-local:fixed", "y\n", &[]).await;
    assert_eq!(catalogue.received_requests().await.unwrap().len(), 1);
    let saved = hermes_config::load_user_config_file(&config).unwrap();
    assert_eq!(saved.model.as_deref(), Some("ollama-local:fixed"));
    assert_eq!(saved.max_turns, 40);
}

const OLD_SETTINGS: &str = "model: ollama-local:old\npersonality: Original\n";
const PROFILE_HEADER: &str = "# Default Hermes Profile\nname: default\n";

async fn full_rerun(root: &Path, answers: &str) -> String {
    run_setup(
        root,
        "fixture-invalid-url",
        "Full setup",
        "Custom model ID",
        answers,
        &[],
    )
    .await
}

#[tokio::test]
async fn setup_refreshes_the_generated_default_after_an_accepted_rerun() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    let home = root.join("hermes");
    quick_rerun(root, "old\n").await;
    let profile = home.join("profiles/default.yaml");
    let saved = full_rerun(root, "new\nRevised persona\ny\nn\n").await;
    assert!(saved.contains("Wrote config.yaml"), "{saved}");
    assert_eq!(
        std::fs::read_to_string(&profile).unwrap(),
        format!("{PROFILE_HEADER}model: ollama-local:new\npersonality: Revised persona\n")
    );
    let id = hermes_config::file_identity(&profile).unwrap();
    quick_rerun(root, "new\ny\n").await;
    assert_eq!(hermes_config::file_identity(&profile), Some(id));
    full_rerun(root, "latest\nRevised: user #1\ny\nn\n").await;
    let activated = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes::isolated_hermes(root)
            .args(["profile", "use", "default"])
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(activated.status.success(), "{activated:?}");
    let config = hermes_config::load_user_config_file(&home.join("config.yaml")).unwrap();
    assert_eq!(config.model.as_deref(), Some("ollama-local:latest"));
    assert_eq!(config.personality.as_deref(), Some("Revised: user #1"));
}

#[tokio::test]
async fn setup_keeps_custom_and_ambiguous_default_profiles() {
    let generated = format!("{PROFILE_HEADER}{OLD_SETTINGS}");
    for (settings, original) in [
        (OLD_SETTINGS, OLD_SETTINGS.to_owned()),
        (OLD_SETTINGS, format!("{generated}# keep this note\n")),
        (OLD_SETTINGS, format!("{generated}max_turns: 7\n")),
        (OLD_SETTINGS, generated.replace("old", "alt")),
        (OLD_SETTINGS, generated.replace("Original", "Personal")),
        (
            "model: ollama-local:old\npersonality: 'true'\n",
            generated.replace("Original", "'true'"),
        ),
        (
            "model: ollama-local:old\n",
            generated.replace("Original", "default"),
        ),
        ("", generated.clone()),
    ] {
        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("hermes");
        std::fs::create_dir_all(home.join("profiles")).unwrap();
        let profile = home.join("profiles/default.yaml");
        std::fs::write(&profile, &original).unwrap();
        std::fs::write(home.join("config.yaml"), settings).unwrap();
        quick_rerun(sandbox.path(), "new\ny\n").await;
        let config = hermes_config::load_user_config_file(&home.join("config.yaml")).unwrap();
        assert_eq!(config.model.as_deref(), Some("ollama-local:new"));
        assert_eq!(std::fs::read_to_string(profile).unwrap(), original);
    }
}

async fn quick_rerun(root: &Path, answers: &str) {
    run_setup(
        root,
        "fixture-invalid-url",
        "Quick setup",
        "Custom model ID",
        answers,
        &[],
    )
    .await;
}

#[tokio::test]
async fn declining_a_rerun_leaves_a_missing_default_absent() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    std::fs::create_dir(&home).unwrap();
    let config = home.join("config.yaml");
    std::fs::write(&config, OLD_SETTINGS).unwrap();
    quick_rerun(sandbox.path(), "new\nn\n").await;
    assert!(!home.join("profiles/default.yaml").exists());
    assert_eq!(std::fs::read_to_string(config).unwrap(), OLD_SETTINGS);
}

#[tokio::test]
async fn setup_does_not_shadow_or_split_an_existing_default() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    let profiles = home.join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    let alternate = profiles.join("default.yml");
    let profile = profiles.join("default.yaml");
    let config = home.join("config.yaml");
    let generated = format!("{PROFILE_HEADER}{OLD_SETTINGS}");
    std::fs::write(&config, OLD_SETTINGS).unwrap();
    std::fs::write(&alternate, &generated).unwrap();
    quick_rerun(sandbox.path(), "new\ny\n").await;
    assert!(!profile.exists());
    assert_eq!(std::fs::read_to_string(&alternate).unwrap(), generated);

    std::fs::write(&config, OLD_SETTINGS).unwrap();
    std::fs::rename(alternate, &profile).unwrap();
    std::fs::hard_link(&profile, home.join("copy.yaml")).unwrap();
    quick_rerun(sandbox.path(), "new\ny\n").await;
    assert_eq!(std::fs::read_to_string(&profile).unwrap(), generated);
    assert_eq!(hermes_config::file_identity(&profile).unwrap().links, 2);

    std::fs::remove_file(&profile).unwrap();
    std::fs::create_dir(&profile).unwrap();
    quick_rerun(sandbox.path(), "other\ny\n").await;
    assert!(profile.is_dir());
}

async fn change_during_setup(root: &Path, change: impl FnOnce()) -> std::process::ExitStatus {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut child = start_local_setup(root, "fixture-invalid-url");
        let mut menu = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut input = child.stdin.take().unwrap();
        select(&mut menu, &mut input, "Quick setup").await;
        change();
        select(&mut menu, &mut input, "Ollama Local").await;
        select(&mut menu, &mut input, "Custom model ID").await;
        input.write_all(b"new\ny\n").await.unwrap();
        drop(input);
        tokio::io::copy(&mut menu.into_inner(), &mut tokio::io::sink())
            .await
            .unwrap();
        child.wait().await.unwrap()
    })
    .await
    .expect("setup timed out")
}

#[tokio::test]
async fn replacing_config_with_identical_bytes_still_blocks_the_profile_update() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    std::fs::create_dir_all(home.join("profiles")).unwrap();
    let config = home.join("config.yaml");
    let profile = home.join("profiles/default.yaml");
    let generated = format!("{PROFILE_HEADER}{OLD_SETTINGS}");
    std::fs::write(&profile, &generated).unwrap();
    std::fs::write(&config, OLD_SETTINGS).unwrap();
    let status = change_during_setup(sandbox.path(), || {
        std::fs::rename(&config, home.join("previous.yaml")).unwrap();
        std::fs::write(&config, OLD_SETTINGS).unwrap();
    })
    .await;
    assert!(!status.success());
    assert!(!home.join(".env").exists());
    assert_eq!(std::fs::read_to_string(config).unwrap(), OLD_SETTINGS);
    assert_eq!(std::fs::read_to_string(profile).unwrap(), generated);
}

fn apply_mid_setup_change(
    change: &str,
    home: &Path,
    config: &Path,
    profile: &Path,
    generated: &str,
) {
    match change {
        "config" => std::fs::write(config, "model: ollama-local:other\n").unwrap(),
        "comment" => {
            std::fs::write(config, format!("{OLD_SETTINGS}# concurrent comment\n")).unwrap()
        }
        "profile" | "created" => std::fs::write(profile, "model: personal\n").unwrap(),
        "removed" => std::fs::remove_file(profile).unwrap(),
        "alternate" => std::fs::write(profile.with_extension("yml"), "name: other\n").unwrap(),
        "dir_replaced" => {
            let profiles = home.join("profiles");
            std::fs::rename(&profiles, home.join("profiles_old")).unwrap();
            std::fs::create_dir(&profiles).unwrap();
        }
        _ => {
            std::fs::rename(profile, home.join("previous.yaml")).unwrap();
            std::fs::write(profile, generated).unwrap();
        }
    }
}

fn assert_mid_setup_outcome(
    change: &str,
    status: std::process::ExitStatus,
    home: &Path,
    generated: &str,
) {
    let config = home.join("config.yaml");
    let profile = home.join("profiles/default.yaml");
    if matches!(change, "config" | "comment") {
        let expected_config = if change == "config" {
            "model: ollama-local:other\n".to_string()
        } else {
            format!("{OLD_SETTINGS}# concurrent comment\n")
        };
        assert!(!status.success() && !home.join(".env").exists());
        assert_eq!(std::fs::read_to_string(&config).unwrap(), expected_config);
    } else {
        assert!(status.success(), "{change}");
        let saved = hermes_config::load_user_config_file(&config).unwrap();
        assert_eq!(saved.model.as_deref(), Some("ollama-local:new"));
    }
    match change {
        "removed" | "dir_replaced" => assert!(!profile.exists()),
        "profile" | "created" => {
            assert_eq!(
                std::fs::read_to_string(profile).unwrap(),
                "model: personal\n"
            );
        }
        _ => assert_eq!(std::fs::read_to_string(profile).unwrap(), generated),
    }
}

#[tokio::test]
async fn setup_preserves_edits_made_during_the_prompts() {
    let generated = format!("{PROFILE_HEADER}{OLD_SETTINGS}");
    for change in [
        "config",
        "comment",
        "profile",
        "removed",
        "replaced",
        "created",
        "alternate",
        "dir_replaced",
    ] {
        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("hermes");
        std::fs::create_dir_all(home.join("profiles")).unwrap();
        let profile = home.join("profiles/default.yaml");
        let config = home.join("config.yaml");
        if !matches!(change, "created" | "dir_replaced") {
            std::fs::write(&profile, &generated).unwrap();
        }
        std::fs::write(&config, OLD_SETTINGS).unwrap();
        let status = change_during_setup(sandbox.path(), || {
            apply_mid_setup_change(change, &home, &config, &profile, &generated);
        })
        .await;
        assert_mid_setup_outcome(change, status, &home, &generated);
    }
}

async fn run_cancelled_openai_oauth_setup(root: &Path, fixture: &Path, proxy_uri: &str) -> String {
    let mut cmd = isolated_hermes::isolated_hermes(root);
    cmd.envs([
        ("HERMES_CODEX_AUTH_FILE", fixture.to_string_lossy().as_ref()),
        ("HTTP_PROXY", proxy_uri),
        ("HTTPS_PROXY", proxy_uri),
        ("NO_PROXY", ""),
    ])
    .arg("setup")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped());
    let mut child = cmd.spawn().expect("start OAuth setup");
    let mut menu = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut input = child.stdin.take().unwrap();
    select(&mut menu, &mut input, "Quick setup").await;
    select(&mut menu, &mut input, "OpenAI (OAuth/API key)").await;
    input.write_all(b"y\nq\n").await.unwrap();
    drop(input);
    let mut out = String::new();
    menu.into_inner().read_to_string(&mut out).await.unwrap();
    assert!(child.wait().await.unwrap().success(), "{out}");
    out
}

#[tokio::test]
async fn cancelling_oauth_model_selection_leaves_credentials_unwritten() {
    let proxy = MockServer::start().await;
    let sandbox = tempfile::tempdir().unwrap();
    let fixture = sandbox.path().join("fixture-import.json");
    tokio::fs::write(
        &fixture,
        r#"{"tokens":{"access_token":"local-oauth-cancel-fixture"}}"#,
    )
    .await
    .unwrap();
    let stdout = tokio::time::timeout(
        Duration::from_secs(30),
        run_cancelled_openai_oauth_setup(sandbox.path(), &fixture, &proxy.uri()),
    )
    .await
    .expect("OAuth cancel setup timed out");
    for expected in [
        "Detected existing OpenAI OAuth session",
        "Select OpenAI model",
        "Setup cancelled.",
    ] {
        assert!(stdout.contains(expected), "{stdout}");
    }
    assert!(!stdout.contains("Saved OpenAI OAuth state"), "{stdout}");
    let home = sandbox.path().join("hermes");
    for rel in ["auth.json", "auth/tokens.json", "config.yaml", ".env"] {
        assert!(
            !tokio::fs::try_exists(home.join(rel)).await.unwrap(),
            "{rel}"
        );
    }
}

#[tokio::test]
async fn setup_stops_without_writing_config_when_env_cannot_be_decoded() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    std::fs::create_dir(&home).unwrap();
    let env_path = home.join(".env");
    let invalid = b"OTHER=\xff\n";
    std::fs::write(&env_path, invalid).unwrap();
    let status = tokio::time::timeout(Duration::from_secs(30), async {
        let mut child = start_local_setup(sandbox.path(), "fixture-invalid-url");
        let mut menu = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut input = child.stdin.take().unwrap();
        select(&mut menu, &mut input, "Quick setup").await;
        select(&mut menu, &mut input, "Ollama Local").await;
        select(&mut menu, &mut input, "Custom model ID").await;
        input.write_all(b"new\n").await.unwrap();
        drop(input);
        tokio::io::copy(&mut menu.into_inner(), &mut tokio::io::sink())
            .await
            .unwrap();
        child.wait().await.unwrap()
    })
    .await
    .expect("setup timed out");
    assert!(!status.success());
    assert_eq!(std::fs::read(&env_path).unwrap(), invalid);
    assert!(!home.join("config.yaml").exists() && !home.join("profiles/default.yaml").exists());
}

#[tokio::test]
async fn setup_rerun_saves_the_new_model_and_keeps_the_other_settings() {
    // Enter and YES accept the saved personality and the new model in quick/full reruns.
    for (mode, answers) in [
        ("Quick setup", "fixture-new-model\n\n"),
        ("Quick setup", "fixture-new-model\nYES\n"),
        ("Full setup", "fixture-new-model\n\n\nn\n"),
    ] {
        let sandbox = tempfile::tempdir().unwrap();
        let config_path = sandbox.path().join("hermes/config.yaml");
        std::fs::create_dir(config_path.parent().unwrap()).unwrap();
        std::fs::write(
            &config_path,
            "model: ollama-local:fixture-old-model\npersonality: Fixture persona\nmax_turns: 40\n\
             llm_providers:\n  ollama-local:\n    base_url: http://127.0.0.1:9/v1\n",
        )
        .unwrap();

        let stdout = run_setup(
            sandbox.path(),
            "fixture-invalid-url",
            mode,
            "Custom model ID",
            answers,
            &[],
        )
        .await;

        assert!(!stdout.contains("were not changed"), "{stdout}");
        assert!(
            !stdout.contains("Quick setup: using default personality."),
            "{stdout}"
        );
        let config = hermes_config::load_user_config_file(&config_path).unwrap();
        assert_eq!(
            config.model.as_deref(),
            Some("ollama-local:fixture-new-model"),
            "{mode}"
        );
        assert_eq!(config.personality.as_deref(), Some("Fixture persona"));
        assert_eq!(config.max_turns, 40);
        assert_eq!(
            config.llm_providers["ollama-local"].base_url.as_deref(),
            Some("http://127.0.0.1:9/v1")
        );
    }
}

#[tokio::test]
async fn signing_in_again_replaces_an_address_the_sign_in_cannot_use() {
    let proxy = MockServer::start().await;
    let sandbox = tempfile::tempdir().unwrap();
    let fixture = sandbox.path().join("fixture-import.json");
    std::fs::write(&fixture, r#"{"tokens": {"access_token": "fixture"}}"#).unwrap();
    let config_path = sandbox.path().join("hermes/config.yaml");
    std::fs::create_dir(config_path.parent().unwrap()).unwrap();
    std::fs::write(
        &config_path,
        "llm_providers:\n  openai:\n    base_url: https://old.example/v1\n",
    )
    .unwrap();
    let mut command = isolated_hermes::isolated_hermes(sandbox.path());
    command.env("HERMES_CODEX_AUTH_FILE", &fixture);

    run_authenticated_setup(
        command,
        &proxy.uri(),
        "OpenAI (OAuth/API key)",
        "y\n",
        Some("fixture-model\n"),
    )
    .await;

    let config = hermes_config::load_user_config_file(&config_path).unwrap();
    assert_eq!(config.model.as_deref(), Some("openai:fixture-model"));
    assert_eq!(
        config.llm_providers["openai"].base_url.as_deref(),
        Some(hermes_cli::auth::DEFAULT_CODEX_BASE_URL)
    );
}

#[tokio::test]
async fn setup_preserves_the_local_key_source_and_accepts_a_qualified_model() {
    let catalogue = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"id": "fixture-catalog-model"}]
        })))
        .expect(2)
        .mount(&catalogue)
        .await;
    let catalogue_url = format!("{}/v1", catalogue.uri());
    let model = "ollama-local:fixture-manual-model";

    for (answers, expected_key) in [
        ("\n", None),
        ("fixture-manual-value\nn\n", Some("fixture-manual-value")),
    ] {
        let sandbox = tempfile::tempdir().expect("temporary CLI home");
        let mut command = isolated_hermes::isolated_hermes(sandbox.path());
        command
            .env("OLLAMA_BASE_URL", &catalogue_url)
            .env("OLLAMA_API_KEY", "fixture-environment-value")
            .env("NO_PROXY", "127.0.0.1");

        let stdout = run_authenticated_setup(
            command,
            "http://127.0.0.1:1",
            "Ollama Local",
            answers,
            Some(model),
        )
        .await;
        assert!(
            stdout.contains("Ollama Local API key (optional"),
            "{stdout}"
        );
        let config =
            hermes_config::load_user_config_file(&sandbox.path().join("hermes/config.yaml"))
                .expect("generated configuration");
        assert_eq!(config.model.as_deref(), Some(model));
        assert!(config.llm_providers["ollama-local"].api_key.as_deref() == expected_key);
    }
}

#[tokio::test]
async fn setup_saves_a_custom_model_when_the_local_catalogue_is_unavailable() {
    let catalogue = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&catalogue)
        .await;
    let sandbox = tempfile::tempdir().expect("temporary CLI home");

    let result = run_setup(
        sandbox.path(),
        &format!("{}/v1", catalogue.uri()),
        "Full setup",
        "Custom model ID",
        "  fixture-model  \nfixture-personality\nn\n",
        &[],
    )
    .await;
    assert!(
        result.contains("personalities/fixture-personality.md"),
        "{result}"
    );
    let home = sandbox.path().join("hermes");
    let config = hermes_config::load_user_config_file(&home.join("config.yaml"))
        .expect("generated configuration");
    assert_eq!(config.model.as_deref(), Some("ollama-local:fixture-model"));
    assert_eq!(config.personality.as_deref(), Some("fixture-personality"));
    let profile =
        std::fs::read_to_string(home.join("profiles/default.yaml")).expect("generated profile");
    let profile: serde_yaml::Value = serde_yaml::from_str(&profile).expect("parse profile");
    assert_eq!(
        profile["model"].as_str(),
        Some("ollama-local:fixture-model")
    );
    assert_eq!(profile["personality"].as_str(), Some("fixture-personality"));
}

#[tokio::test]
async fn vertex_setup_saves_custom_models_and_uses_or_replaces_project_defaults() {
    let sandbox = tempfile::tempdir().expect("temporary CLI home");
    let home = sandbox.path().join("hermes");
    std::fs::create_dir(&home).unwrap();
    let config_path = home.join("config.yaml");
    std::fs::write(
        &config_path,
        "vertex:\n  project_id: fixture-existing-project\n  region: us-central1\nmax_turns: 12\n",
    )
    .unwrap();
    for (project, entered_region, region, custom_model, credential_path) in [
        ("", "", "us-central1", "fixture-gemini-standard", None),
        (
            "fixture-new-project",
            "europe-west4",
            "europe-west4",
            "vertex:fixture-gemini-advanced",
            Some(sandbox.path().join("nonexistent-fixture-credentials.json")),
        ),
    ] {
        let expected_project = if project.is_empty() {
            "fixture-existing-project"
        } else {
            project
        };
        let expected_model = if custom_model.contains(':') {
            custom_model.to_string()
        } else {
            format!("vertex:{custom_model}")
        };
        tokio::time::timeout(Duration::from_secs(30), async {
            let mut command = isolated_hermes::isolated_hermes(sandbox.path());
            command
                .env("HTTP_PROXY", "http://127.0.0.1:1")
                .env("HTTPS_PROXY", "http://127.0.0.1:1")
                .arg("setup")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            if let Some(path) = credential_path {
                command.env("VERTEX_CREDENTIALS_PATH", path);
            }
            let mut child = command.spawn().expect("start Vertex setup");
            let mut menu = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut input = child.stdin.take().unwrap();
            select(&mut menu, &mut input, "Quick setup").await;
            select(&mut menu, &mut input, "Google Vertex AI").await;
            input
                .write_all(format!("{project}\n{entered_region}\n").as_bytes())
                .await
                .unwrap();
            select(&mut menu, &mut input, "Custom model ID").await;
            input
                .write_all(format!("{custom_model}\ny\n").as_bytes())
                .await
                .unwrap();
            drop(input);
            let mut stdout = String::new();
            menu.into_inner().read_to_string(&mut stdout).await.unwrap();
            assert!(child.wait().await.unwrap().success(), "{stdout}");
            assert!(stdout.contains("Wrote config.yaml"), "{stdout}");
            assert!(stdout.contains("Setup complete!"), "{stdout}");
        })
        .await
        .expect("Vertex setup timed out");
        let config = hermes_config::load_user_config_file(&config_path).unwrap();
        assert_eq!(config.vertex.project_id.as_deref(), Some(expected_project));
        assert_eq!(config.vertex.region.as_deref(), Some(region));
        assert_eq!(config.model.as_deref(), Some(expected_model.as_str()));
        assert_eq!(config.personality.as_deref(), Some("default"));
        assert_eq!(config.max_turns, 12);
    }
}

#[tokio::test]
async fn full_setup_can_skip_all_preselected_optional_sections() {
    let catalogue = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"id": "fixture-catalog-model"}]
        })))
        .expect(1)
        .mount(&catalogue)
        .await;

    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    let memories = home.join("memories");
    std::fs::create_dir_all(&memories).unwrap();
    std::fs::write(memories.join("MEMORY.md"), "Keep my working notes.\n").unwrap();
    std::fs::write(memories.join("USER.md"), "Keep my preferences.\n").unwrap();
    let config_path = home.join("config.yaml");
    let original = "\
platforms:
  telegram:
    enabled: true
tools_config:
  disabled: [todo]
mcp_servers:
  - name: Sentrux
    url: http://127.0.0.1:1
";
    std::fs::write(&config_path, original).unwrap();

    let result = run_setup(
        sandbox.path(),
        &format!("{}/v1", catalogue.uri()),
        "Full setup",
        "ollama-local:fixture-catalog-model",
        "\nn\n\n1\n2\n3\n4\n\n",
        &[],
    )
    .await;

    for label in [
        "Messaging platforms",
        "Tools (interactive",
        "Memory backend setup",
        "Sentrux MCP setup",
    ] {
        let first_row = result.lines().find(|line| line.contains(label)).unwrap();
        assert!(first_row.contains("[✓]"), "{first_row}");
    }
    assert!(result.contains("none selected"), "{result}");
    assert!(!result.contains("Opening "), "{result}");
    assert_eq!(std::fs::read_to_string(config_path).unwrap(), original);
    assert_eq!(
        std::fs::read_to_string(memories.join("MEMORY.md")).unwrap(),
        "Keep my working notes.\n"
    );
    assert_eq!(
        std::fs::read_to_string(memories.join("USER.md")).unwrap(),
        "Keep my preferences.\n"
    );
}

#[tokio::test]
async fn full_setup_keeps_disabled_tools_and_initialises_selected_backends() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    let memories = home.join("memories");
    std::fs::create_dir_all(&memories).unwrap();
    std::fs::write(memories.join("MEMORY.md"), "Keep these notes.\n").unwrap();
    std::fs::write(home.join(".memory_disabled"), "").unwrap();
    let config_path = home.join("config.yaml");
    std::fs::write(
        &config_path,
        "tools_config:\n  disabled: [fixture_custom_disabled, todo]\n",
    )
    .unwrap();

    let output = run_setup(
        sandbox.path(),
        "fixture-invalid-url",
        "Full setup",
        "Custom model ID",
        "ollama-local:fixture-model\n\nn\n\n3\n4\n\n\n",
        &[],
    )
    .await;
    for message in [
        "Updated tools setup:",
        "Initialized file memory backend.",
        "Configured MCP server 'sentrux'",
    ] {
        assert!(output.contains(message), "{output}");
    }
    let config = hermes_config::load_user_config_file(&config_path).unwrap();
    // Confirming without a change saves none: `disabled` would reach chat platforms.
    assert_eq!(config.tools_config.enabled, Vec::<String>::new());
    assert_eq!(
        config.tools_config.disabled,
        ["fixture_custom_disabled", "todo"]
    );
    assert_eq!(
        std::fs::read_to_string(memories.join("MEMORY.md")).unwrap(),
        "Keep these notes.\n"
    );
    assert!(std::fs::read_to_string(memories.join("USER.md"))
        .unwrap()
        .starts_with("# Hermes USER\n"));
    assert!(!home.join(".memory_disabled").exists());

    let sentrux = config
        .mcp_servers
        .iter()
        .find(|entry| entry.name == "sentrux")
        .unwrap();
    assert_eq!(sentrux.command.as_deref(), Some("sentrux --mcp"));
    assert!(sentrux.supports_parallel_tool_calls);
    let servers: serde_json::Value =
        serde_json::from_slice(&std::fs::read(home.join("mcp_servers.json")).unwrap()).unwrap();
    assert_eq!(servers["sentrux"]["command"], "sentrux");
    assert_eq!(servers["sentrux"]["args"], serde_json::json!(["--mcp"]));
    assert_eq!(servers["sentrux"]["enabled"], true);
    assert_eq!(servers["sentrux"]["supports_parallel_tool_calls"], true);
}

#[tokio::test]
async fn full_setup_changes_known_tools_and_preserves_custom_keys() {
    let catalogue = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"id": "fixture-catalog-model"}]
        })))
        .expect(1)
        .mount(&catalogue)
        .await;
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    std::fs::create_dir(&home).unwrap();
    let config_path = home.join("config.yaml");
    std::fs::write(
        &config_path,
        "tools_config:\n  enabled: [fixture_custom_enabled, read_file]\n  disabled: [fixture_custom_disabled, todo]\n",
    )
    .unwrap();

    let result = run_setup(
        sandbox.path(),
        &format!("{}/v1", catalogue.uri()),
        "Full setup",
        "ollama-local:fixture-catalog-model",
        "\nn\n\n\n",
        &["read_file enabled ", "todo disabled "],
    )
    .await;
    assert!(result.contains("Updated tools setup:"), "{result}");
    let config = hermes_config::load_user_config_file(&config_path).unwrap();
    assert_eq!(
        config.tools_config.enabled,
        ["fixture_custom_enabled", "todo"]
    );
    assert_eq!(
        config.tools_config.disabled,
        ["fixture_custom_disabled", "read_file"]
    );
}

#[tokio::test]
async fn gateway_setup_turns_off_unticked_platforms_and_keeps_their_settings() {
    let sandbox = tempfile::tempdir().unwrap();
    let config_path = sandbox.path().join("hermes/config.yaml");
    std::fs::create_dir(config_path.parent().unwrap()).unwrap();
    std::fs::write(
        &config_path,
        r"platforms:
  discord: {enabled: true, token: fixture-discord, home_channel: fixture-room}
  slack: {enabled: true, token: fixture-slack}
  telegram: {enabled: false, token: fixture-telegram}
",
    )
    .unwrap();

    // Slack stays ticked in the first run and asks its questions. Nothing is ticked in the second.
    for (platform, slack_enabled) in [("Discord", true), ("Slack", false)] {
        let stdout = tokio::time::timeout(Duration::from_secs(30), async {
            let mut child = isolated_hermes::isolated_hermes(sandbox.path())
                .args(["gateway", "setup"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut menu = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut input = child.stdin.take().unwrap();
            select(&mut menu, &mut input, platform).await;
            input.write_all(b"\n\n\n\n").await.unwrap();
            drop(input);
            let mut stdout = String::new();
            menu.into_inner().read_to_string(&mut stdout).await.unwrap();
            assert!(child.wait().await.unwrap().success(), "{stdout}");
            stdout
        })
        .await
        .expect("gateway setup timed out");

        assert_eq!(stdout.matches("Turned off ").count(), 1, "{stdout}");
        let notice = format!("Turned off {platform}.");
        assert!(stdout.contains(&notice), "{stdout}");
        let platforms = hermes_config::load_user_config_file(&config_path)
            .unwrap()
            .platforms;
        let discord = &platforms["discord"];
        assert!(!discord.enabled);
        assert_eq!(discord.token.as_deref(), Some("fixture-discord"));
        assert_eq!(discord.home_channel.as_deref(), Some("fixture-room"));
        let slack = &platforms["slack"];
        assert_eq!(slack.enabled, slack_enabled);
        assert_eq!(slack.token.as_deref(), Some("fixture-slack"));
    }
}
