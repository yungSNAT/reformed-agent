// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::time::{Duration, SystemTime};

use super::*;
use crate::dashboard::settings as dash_settings;

async fn status_with_env(
    config: &str,
    env: Option<&str>,
    gateway: GatewayProbe,
) -> (tempfile::TempDir, Reply) {
    let served = Served::start(config, gateway).await;
    if let Some(env_text) = env {
        tokio::fs::write(served.home.path().join(".env"), env_text)
            .await
            .unwrap();
    }
    let cookie = served.sign_in().await;
    let page = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    let dir = served.home;
    served.stop.send(()).unwrap();
    served.task.await.unwrap().unwrap();
    (dir, page)
}

async fn status_home(home: &Path, gateway: GatewayProbe) -> Reply {
    let listener = bind("127.0.0.1", 0).unwrap();
    let addr = listener.local_addr().unwrap();
    let dashboard = Arc::new(Dashboard::new(home.to_path_buf(), addr, gateway));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(serve(listener, Arc::clone(&dashboard), async move {
        let _ = stopped.await;
    }));
    let link = dashboard.launch_link(false).unwrap();
    let ticket = link.split_once("#ticket=").unwrap().1.to_string();
    let origin = format!("http://{addr}");
    let host = addr.to_string();
    let redeem = send(
        addr,
        "POST",
        "/launch/redeem",
        &[
            ("Host", &host),
            ("Origin", &origin),
            ("X-Dashboard-Ticket", &ticket),
        ],
    )
    .await;
    let cookie = redeem
        .header("set-cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let reply = send(addr, "GET", "/", &[("Host", &host), ("Cookie", &cookie)]).await;
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
    reply
}

#[tokio::test]
async fn settings_show_sources_precedence_and_defaults() {
    let (_, page) = status_with_env("platforms: {}\n", None, stopped).await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("<h2>Settings</h2>"));
    assert!(page.body.contains("None named. The gateway uses gpt-5.5."));
    assert!(page
        .body
        .contains("Default. <code>model</code> is not set in <code>config.yaml</code>."));
    assert!(page.body.contains("Where the gateway runs (local)"));
    assert!(page.body.contains(
        "Default. <code>terminal.backend</code> is not set in <code>config.yaml</code>."
    ));
    assert!(page.body.contains("120 seconds"));
    assert!(page.body.contains(
        "Default. <code>terminal.timeout</code> is not set in <code>config.yaml</code>."
    ));
    assert!(page.body.contains("250"));
    assert!(page
        .body
        .contains("Default. <code>agent.max_turns</code> is not set in <code>config.yaml</code>."));
    assert!(page
        .body
        .contains("The gateway reads these settings when it starts."));

    // Setting values equal to defaults still reports `From` rather than `Default`.
    let defaults =
        "model: gpt-5.5\nterminal:\n  backend: local\n  timeout: 120\nagent:\n  max_turns: 250\n";
    let (_, page) = status_with_env(defaults, None, stopped).await;
    for key in [
        "model",
        "terminal.backend",
        "terminal.timeout",
        "agent.max_turns",
    ] {
        assert!(
            page.body.contains(&format!(
                "From <code>{key}</code> in <code>config.yaml</code>."
            )),
            "{key}: {}",
            page.body
        );
    }
    assert!(!page.body.contains("Default."));

    // Matching `.env` values do not say `replaces`.
    let matching_env =
        "HERMES_MODEL=gpt-5.5\nTERMINAL_ENV=local\nTERMINAL_TIMEOUT=120\nHERMES_MAX_TURNS=250\n";
    let (_, page) = status_with_env(defaults, Some(matching_env), stopped).await;
    assert!(!page.body.contains("It replaces"));
}

#[tokio::test]
async fn settings_name_alias_and_top_level_yaml_keys() {
    // `max_turns` null counts as absent so `agent.max_turns` is named; `env_type` is named too.
    let alt = "max_turns: null\nagent:\n  max_turns: 77\nterminal:\n  env_type: docker\n";
    let (_, page) = status_with_env(alt, None, stopped).await;
    assert!(page.body.contains("<dd>77<br>"));
    assert!(page
        .body
        .contains("From <code>agent.max_turns</code> in <code>config.yaml</code>."));
    assert!(page.body.contains("In Docker (docker)"));
    assert!(page
        .body
        .contains("From <code>terminal.env_type</code> in <code>config.yaml</code>."));

    // Top-level `max_turns` wins over `agent.max_turns`.
    let top = "max_turns: 55\nagent:\n  max_turns: 77\n";
    let (_, page) = status_with_env(top, None, stopped).await;
    assert!(page.body.contains("<dd>55<br>"));
    assert!(page
        .body
        .contains("From <code>max_turns</code> in <code>config.yaml</code>."));
}

#[tokio::test]
async fn settings_env_overrides_and_invalid_values() {
    let config =
        "model: yaml-model\nterminal:\n  backend: docker\n  timeout: 90\nagent:\n  max_turns: 40\n";
    let env = "export HERMES_MODEL=\"env-model\"\n\
               TERMINAL_ENV=local\n\
               TERMINAL_BACKEND=ssh\n\
               TERMINAL_TIMEOUT=\" 1 \"\n\
               HERMES_MAX_TURNS=12\n";
    let (_, page) = status_with_env(config, Some(env), stopped).await;
    assert!(page.body.contains(
        "From <code>HERMES_MODEL</code> in the <code>.env</code> file. It replaces <code>model</code> in <code>config.yaml</code>, which says: yaml-model."
    ));
    assert!(page.body.contains(
        "From <code>TERMINAL_ENV</code> in the <code>.env</code> file. It replaces <code>terminal.backend</code> in <code>config.yaml</code>, which says: In Docker (docker)."
    ));
    assert!(page
        .body
        .contains("<code>TERMINAL_BACKEND</code> in the <code>.env</code> file is not used."));
    assert!(page.body.contains("1 second<br>"));
    assert!(page.body.contains(
        "From <code>TERMINAL_TIMEOUT</code> in the <code>.env</code> file. It replaces <code>terminal.timeout</code> in <code>config.yaml</code>, which says: 90 seconds."
    ));
    assert!(page.body.contains(
        "From <code>HERMES_MAX_TURNS</code> in the <code>.env</code> file. It replaces <code>agent.max_turns</code> in <code>config.yaml</code>, which says: 40."
    ));

    // Concatenated lines, quotes, last line wins, blank/provider-only replaced model, HTML escape,
    // untrimmed HERMES_MAX_TURNS, empty TERMINAL_TIMEOUT, and unlimited flag.
    let env2 = "HERMES_MODEL=first HERMES_MODEL='provider:'\n\
                TERMINAL_TIMEOUT=\n\
                HERMES_MAX_TURNS=\" 12 \"\n\
                HERMES_MAX_TURNS_UNLIMITED=TRUE\n";
    let (_, page) = status_with_env("model: \"\"\n", Some(env2), stopped).await;
    assert!(page.body.contains("A provider is named, but no model."));
    assert!(page.body.contains("which says: blank."));
    assert!(!page.body.contains(".."));
    assert!(!page.body.contains(
        "<code>TERMINAL_TIMEOUT</code> in the <code>.env</code> file is not a valid number"
    ));
    assert!(page.body.contains(
        "<code>HERMES_MAX_TURNS</code> in the <code>.env</code> file is not a valid number, so the gateway ignores it."
    ));
    assert!(page.body.contains("No limit<br>"));
    assert!(page
        .body
        .contains("<code>HERMES_MAX_TURNS_UNLIMITED</code> is on in the <code>.env</code> file."));
}

#[tokio::test]
async fn settings_escape_replaced_model_and_flag_invalid_env_numbers() {
    // Replacing a provider-only `config.yaml` model emits a single full stop, and HTML is escaped.
    let (_, page) = status_with_env(
        "model: \"org:\"\n",
        Some("HERMES_MODEL=<script>x</script>\n"),
        stopped,
    )
    .await;
    assert!(page.body.contains("&lt;script&gt;x&lt;&#x2f;script&gt;"));
    assert!(!page.body.contains("<script>x"));
    assert!(page.body.contains("which says: a provider with no model."));
    assert!(!page.body.contains(".."));

    // Invalid `TERMINAL_TIMEOUT` text is ignored and empty `HERMES_MAX_TURNS` warns.
    let (_, page) = status_with_env(
        "platforms: {}\n",
        Some("TERMINAL_TIMEOUT=abc\nHERMES_MAX_TURNS=\n"),
        stopped,
    )
    .await;
    assert!(page.body.contains(
        "<code>TERMINAL_TIMEOUT</code> in the <code>.env</code> file is not a valid number, so the gateway ignores it."
    ));
    assert!(page.body.contains(
        "<code>HERMES_MAX_TURNS</code> in the <code>.env</code> file is not a valid number, so the gateway ignores it."
    ));

    // Zero or unknown `.env` values stop the gateway even if unlimited is set.
    let env0 = "TERMINAL_ENV=bogus\n\
                TERMINAL_TIMEOUT=0\n\
                HERMES_MAX_TURNS=0\n\
                HERMES_MAX_TURNS_UNLIMITED=1\n";
    let (_, page) = status_with_env("platforms: {}\n", Some(env0), stopped).await;
    for name in ["TERMINAL_ENV", "TERMINAL_TIMEOUT", "HERMES_MAX_TURNS"] {
        assert!(
            page.body.contains(&format!(
                "<code>{name}</code> in the <code>.env</code> file is not valid, so the gateway does not start. Fix or remove it."
            )),
            "{name}: {}",
            page.body
        );
    }
    assert!(!page.body.contains("No limit"));
}

#[tokio::test]
async fn settings_handle_backend_precedence_and_model_masking() {
    // Non-local `config.yaml` backend beats `TERMINAL_BACKEND`, even an invalid value, because
    // `bridge_terminal_config_to_env` sets `TERMINAL_ENV` before `check_terminal_backend_env`.
    let (_, page) = status_with_env(
        "terminal:\n  backend: docker\n",
        Some("TERMINAL_BACKEND=bogus\n"),
        stopped,
    )
    .await;
    assert!(page.body.contains("In Docker (docker)"));
    assert!(page
        .body
        .contains("<code>TERMINAL_BACKEND</code> in the <code>.env</code> file is not used."));
    assert!(!page.body.contains("is not valid"));

    // Invalid `TERMINAL_BACKEND` stops the gateway when `config.yaml` is local.
    let (_, page) = status_with_env(
        "terminal:\n  backend: local\n",
        Some("TERMINAL_BACKEND=bogus\n"),
        stopped,
    )
    .await;
    assert!(page
        .body
        .contains("<code>TERMINAL_BACKEND</code> in the <code>.env</code> file is not valid"));

    // Valid `TERMINAL_BACKEND` replaces explicit `terminal.backend: local`.
    let (_, page) = status_with_env(
        "terminal:\n  backend: local\n",
        Some("TERMINAL_BACKEND=ssh\n"),
        stopped,
    )
    .await;
    assert!(page.body.contains("On another computer, over SSH (ssh)"));
    assert!(page.body.contains(
        "From <code>TERMINAL_BACKEND</code> in the <code>.env</code> file. It replaces <code>terminal.backend</code> in <code>config.yaml</code>, which says: Where the gateway runs (local)."
    ));
}

#[tokio::test]
async fn settings_mark_unused_or_default_terminal_backend() {
    // Valid `TERMINAL_BACKEND` differing from config docker is marked unused.
    let (_, page) = status_with_env(
        "terminal:\n  backend: docker\n",
        Some("TERMINAL_BACKEND=ssh\n"),
        stopped,
    )
    .await;
    assert!(page.body.contains("In Docker (docker)"));
    assert!(page
        .body
        .contains("<code>TERMINAL_BACKEND</code> in the <code>.env</code> file is not used."));

    // Valid `TERMINAL_BACKEND` matching config docker is not marked unused.
    let (_, page) = status_with_env(
        "terminal:\n  backend: docker\n",
        Some("TERMINAL_BACKEND=docker\n"),
        stopped,
    )
    .await;
    assert!(!page.body.contains("not used"));

    // Valid `TERMINAL_BACKEND` wins over local default.
    let (_, page) =
        status_with_env("platforms: {}\n", Some("TERMINAL_BACKEND=modal\n"), stopped).await;
    assert!(page.body.contains("In Modal (modal)"));
    assert!(page
        .body
        .contains("From <code>TERMINAL_BACKEND</code> in the <code>.env</code> file."));
}

#[tokio::test]
async fn settings_backend_labels_gateway_json_and_model_truncation() {
    // Remaining backend labels.
    for (name, label) in [
        ("ssh", "On another computer, over SSH (ssh)"),
        ("daytona", "In Daytona (daytona)"),
        ("singularity", "In Singularity (singularity)"),
    ] {
        let (_, page) =
            status_with_env(&format!("terminal:\n  backend: {name}\n"), None, stopped).await;
        assert!(page.body.contains(label), "{name}");
    }

    // `gateway.json` hint shows only when neither `.env` nor `config.yaml` sets a model.
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.yaml"), "platforms: {}\n").unwrap();
    std::fs::write(home.path().join("gateway.json"), "{}\n").unwrap();
    let page = status_home(home.path(), stopped).await;
    assert!(page
        .body
        .contains("Not set here. <code>gateway.json</code> can name one."));

    // Blank `HERMES_MODEL=` or `model: ""` falls back to `gpt-5.5`, not `gateway.json`.
    std::fs::write(home.path().join(".env"), "HERMES_MODEL=\n").unwrap();
    let page = status_home(home.path(), stopped).await;
    assert!(page.body.contains("None named. The gateway uses gpt-5.5."));
    assert!(!page
        .body
        .contains("<code>gateway.json</code> can name one."));

    std::fs::remove_file(home.path().join(".env")).unwrap();
    std::fs::write(home.path().join("config.yaml"), "model: \"\"\n").unwrap();
    let page = status_home(home.path(), stopped).await;
    assert!(page.body.contains("None named. The gateway uses gpt-5.5."));
    assert!(!page
        .body
        .contains("<code>gateway.json</code> can name one."));

    let long_model = "m".repeat(101);
    std::fs::write(
        home.path().join(".env"),
        format!("HERMES_MODEL={long_model}\n"),
    )
    .unwrap();
    let page = status_home(home.path(), stopped).await;
    assert!(page.body.contains(&format!("{}… (cut)", "m".repeat(100))));

    let exact_model = "n".repeat(100);
    std::fs::write(
        home.path().join(".env"),
        format!("HERMES_MODEL={exact_model}\n"),
    )
    .unwrap();
    let page = status_home(home.path(), stopped).await;
    assert!(page.body.contains(&exact_model));
    assert!(!page.body.contains("… (cut)"));
}

#[tokio::test]
async fn settings_hide_when_env_unreadable_too_large_managed_or_cli_config() {
    // `.env` over 64 KiB, cut inside a multi-byte character.
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.yaml"), "model: hidden-model\n").unwrap();
    let mut big = vec![b'x'; dash_settings::MAX_ENV_BYTES as usize - 1];
    big.extend_from_slice("é".as_bytes());
    std::fs::write(home.path().join(".env"), &big).unwrap();
    let page = status_home(home.path(), stopped).await;
    assert!(page.body.contains("larger than 64 KiB"));
    assert!(!page.body.contains("hidden-model"));

    // `.env` directory fails `read_bounded` with `unreadable`.
    std::fs::remove_file(home.path().join(".env")).unwrap();
    std::fs::create_dir(home.path().join(".env")).unwrap();
    assert_eq!(
        dash_settings::read_bounded(&home.path().join(".env"), dash_settings::MAX_ENV_BYTES).err(),
        Some("unreadable")
    );
    std::fs::remove_dir(home.path().join(".env")).unwrap();

    // `config.yaml` over 1 MiB cut inside a multi-byte character still says larger than 1 MiB.
    let mut big_cfg = b"model: x\n# ".to_vec();
    big_cfg.resize(dash_settings::MAX_CONFIG_BYTES as usize - 1, b'x');
    big_cfg.extend_from_slice("é".as_bytes());
    std::fs::write(home.path().join("config.yaml"), &big_cfg).unwrap();
    let page = status_home(home.path(), stopped).await;
    assert!(page.body.contains("is larger than 1 MiB"));
    assert!(!page.body.contains("<h2>Settings</h2>"));

    // Non-UTF-8 `.env` hides settings.
    std::fs::write(home.path().join("config.yaml"), "model: hidden-model\n").unwrap();
    std::fs::write(home.path().join(".env"), [0xff, 0xfe]).unwrap();
    let page = status_home(home.path(), stopped).await;
    assert!(page
        .body
        .contains("could not be read here or is larger than 64 KiB"));
    assert!(!page.body.contains("hidden-model"));
}

#[tokio::test]
async fn settings_hide_for_cli_config_and_managed_scope() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.yaml"), "model: hidden-model\n").unwrap();

    // `cli-config.yaml` hides settings without showing its contents.
    std::fs::write(
        home.path().join("cli-config.yaml"),
        format!("model: {CANARY}\n"),
    )
    .unwrap();
    let page = status_home(home.path(), stopped).await;
    assert!(page
        .body
        .contains("<code>cli-config.yaml</code> is also in the home folder"));
    assert!(!page.body.contains("hidden-model"));
    assert!(!page.body.contains(CANARY));
}

#[tokio::test]
async fn settings_hide_for_managed_scope_and_env_precedence() {
    let home = tempfile::tempdir().unwrap();
    // Managed scope hides settings without showing its path (rendered via template too).
    let raw = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let ctx = dash_settings::status_context(
        home.path(),
        &raw,
        &hermes_config::GatewayConfig::default(),
        None,
        &Ok(None),
        true,
    );
    assert_eq!(
        ctx.get_attr("settings_hidden").unwrap().as_str(),
        Some("managed")
    );
    let dashboard = Dashboard::new(
        home.path().to_path_buf(),
        "127.0.0.1:9119".parse().unwrap(),
        stopped,
    );
    let rendered = dashboard
        .templates
        .get_template("status.html")
        .unwrap()
        .render(context! {
            title => "Status",
            signed_in => true,
            version => "0.25.3",
            home => home.path().display().to_string(),
            gateway_checked => true,
            gateway_pid => Option::<u32>::None,
            config_problem => Option::<&str>::None,
            platforms => Vec::<&str>::new(),
            ..ctx
        })
        .unwrap();
    assert!(rendered.contains("Managed settings are in use on this computer and can replace them."));
}

#[tokio::test]
async fn settings_env_problem_takes_precedence_over_managed_scope() {
    let home = tempfile::tempdir().unwrap();
    let raw = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    std::fs::write(home.path().join(".env"), [0xff]).unwrap();
    let ctx = dash_settings::status_context(
        home.path(),
        &raw,
        &hermes_config::GatewayConfig::default(),
        None,
        &Ok(None),
        true,
    );
    assert_eq!(
        ctx.get_attr("settings_hidden").unwrap().as_str(),
        Some("env")
    );
}

#[tokio::test]
async fn settings_restart_state_renders_each_case() {
    let home = tempfile::tempdir().unwrap();
    let pid = hermes_config::paths::gateway_pid_path_in(home.path());
    let cfg = home.path().join("config.yaml");
    let env = home.path().join(".env");
    let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let later = base + Duration::from_secs(10);

    let set_mtime = |path: &Path, at: SystemTime| {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(at).unwrap();
    };

    std::fs::write(&cfg, "platforms: {}\n").unwrap();
    let page = status_home(home.path(), stopped).await;
    assert!(page
        .body
        .contains("The gateway reads these settings when it starts."));

    let page = status_home(home.path(), running).await;
    assert!(page.body.contains(
        "This page cannot tell whether a settings file was saved after the gateway started."
    ));

    std::fs::write(&pid, "4242").unwrap();
    set_mtime(&pid, base);
    set_mtime(&cfg, base);
    let page = status_home(home.path(), running).await;
    assert!(page
        .body
        .contains("No settings file has been saved since the gateway started."));

    set_mtime(&cfg, later);
    let page = status_home(home.path(), running).await;
    assert!(page
        .body
        .contains("<code>config.yaml</code> was saved after the gateway started."));

    std::fs::write(&env, "# comment\n\nHERMES_MODEL=a\n").unwrap();
    set_mtime(&env, later);
    let page = status_home(home.path(), running).await;
    assert!(page
        .body
        .contains("<code>config.yaml</code> and the <code>.env</code> file were saved after the gateway started."));

    set_mtime(&cfg, base);
    let page = status_home(home.path(), running).await;
    assert!(page
        .body
        .contains("The <code>.env</code> file was saved after the gateway started."));

    set_mtime(&env, base);
    let page = status_home(home.path(), running).await;
    assert!(page
        .body
        .contains("No settings file has been saved since the gateway started."));
}

#[test]
fn settings_managed_dir_and_missing_mtimes() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!dash_settings::managed_dir_has_settings(dir.path()));

    std::fs::write(dir.path().join("config.yaml"), "platforms: {}\n").unwrap();
    assert!(dash_settings::managed_dir_has_settings(dir.path()));
    std::fs::remove_file(dir.path().join("config.yaml")).unwrap();

    std::fs::write(dir.path().join(".env"), "HERMES_MODEL=a\n").unwrap();
    assert!(dash_settings::managed_dir_has_settings(dir.path()));

    let pid = hermes_config::paths::gateway_pid_path_in(dir.path());
    std::fs::write(&pid, "4242").unwrap();
    let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    assert_eq!(
        dash_settings::restart_state(dir.path(), None, false, None, &Ok(Some(4242))),
        "unknown"
    );
    assert_eq!(
        dash_settings::restart_state(dir.path(), Some(base), true, None, &Ok(Some(4242))),
        "unknown"
    );
}
