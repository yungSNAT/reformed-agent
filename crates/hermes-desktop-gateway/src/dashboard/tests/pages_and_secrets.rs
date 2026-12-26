// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use crate::dashboard::settings as dash_settings;

#[test]
fn every_template_is_named_html_so_it_is_escaped() {
    let dashboard = Dashboard::new(".".into(), "127.0.0.1:9119".parse().unwrap(), stopped);
    let names: Vec<&str> = dashboard
        .templates
        .templates()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names.len(), TEMPLATES.len());
    for name in names {
        assert!(name.ends_with(".html"), "{name}");
    }
    assert_eq!(dashboard.home, std::env::current_dir().unwrap());
    let missing = dashboard.page(StatusCode::OK, "absent.html", context! {});
    assert_eq!(missing.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn the_launch_page_holds_no_credential_and_allows_only_its_script() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let ticket = served.ticket(false);
    let page = served.call("GET", "/launch", &[]).await;
    assert_eq!(page.status, 200);
    page.assert_hardened("no-referrer");
    assert_eq!(page.header("content-type").as_deref(), Some(HTML));
    let policy = page.header("content-security-policy").unwrap();
    assert!(
        policy.starts_with("default-src 'none'; script-src 'nonce-"),
        "{policy}"
    );
    assert!(policy.contains("form-action 'none'"), "{policy}");
    assert!(policy.contains("frame-ancestors 'none'"), "{policy}");
    assert!(page.body.contains("fetch('/launch/redeem'"));
    assert!(page.body.contains("history.replaceState(null, '', '/')"));
    // A refused, unusable or unsent ticket loads the dashboard too: only the server knows whether
    // this browser still has a session.
    assert!(page.body.contains("const enter = () => location.reload();"));
    assert!(page.body.contains(".then(enter, enter);"));
    assert!(page.body.contains("} else {\n  enter();\n}"));
    assert!(page.body.contains("This page needs JavaScript."));
    assert!(!page.body.contains(&ticket));
    served.stop().await;
}

#[test]
fn a_config_removed_after_the_size_check_is_unavailable() {
    let dir = tempfile::tempdir().expect("empty profile");
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, "model: example\n").expect("fixture");
    assert!(path.metadata().expect("metadata").is_file());
    assert!(hermes_config::load_user_config_file(&path).is_ok());
    std::fs::remove_file(&path).expect("remove fixture");
    assert!(hermes_config::loader::load_existing_user_config_file(&path).is_err());
    assert!(hermes_config::load_user_config_file(&path).is_ok());
}

/// Signs in to a dashboard serving `config` and returns its status page; the listener is stopped.
async fn status_page(config: &str, gateway: GatewayProbe) -> Reply {
    let served = Served::start(config, gateway).await;
    let cookie = served.sign_in().await;
    let page = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    served.stop().await;
    page
}

async fn assert_status_page_escapes_config() {
    let config = "model: \"<script>alert(1)</script>\"\n\
                  platforms:\n  \"<b>chat</b>\":\n    enabled: true\n  webhook:\n    enabled: false\n";
    let page = status_page(config, running).await;
    assert_eq!(page.status, 200, "{}", page.body);
    page.assert_strict();
    // A meta referrer policy would override the header for the sign-out POST.
    assert!(!page.body.contains("name=\"referrer\""));
    assert_eq!(page.header("content-type").as_deref(), Some(HTML));
    assert!(
        page.body.contains("<dd>Running (PID 4242)</dd>"),
        "{}",
        page.body
    );
    assert!(page.body.contains(env!("CARGO_PKG_VERSION")));
    assert!(
        page.body.contains("&lt;script&gt;alert(1)"),
        "{}",
        page.body
    );
    assert!(page.body.contains("&lt;b&gt;chat"), "{}", page.body);
    assert!(!page.body.contains("<script>alert"));
    assert!(!page.body.contains("<b>chat"));
    assert!(
        !page.body.contains("webhook"),
        "a disabled platform is not listed"
    );
    assert!(page.body.contains("action=\"/logout\""));
}

async fn assert_status_page_sorts_platforms() {
    // Enabled platforms are listed in name order, whatever order the map holds them in.
    let sorted = "model: status-model\nplatforms:\n  echo: {enabled: true}\n  \
                  charlie: {enabled: true}\n  alpha: {enabled: true}\n  \
                  delta: {enabled: true}\n  bravo: {enabled: true}\n";
    let page = status_page(sorted, stopped).await;
    assert!(
        page.body
            .contains("<dd>Not running. Start it with <code>reformed gateway run</code>."),
        "{}",
        page.body
    );
    assert!(page.body.contains("status-model"));
    assert!(
        page.body.contains("alpha, bravo, charlie, delta, echo"),
        "{}",
        page.body
    );
    // Known platforms go by their product names, in the order of those names.
    let named = "platforms:\n  teams: {enabled: true}\n  sms: {enabled: true}\n  \
                 slack: {enabled: true}\n";
    let named = status_page(named, stopped).await;
    assert!(
        named.body.contains("<dd>Microsoft Teams, Slack, SMS</dd>"),
        "{}",
        named.body
    );
    assert!(!page.body.contains("could not be read"));
    assert!(page
        .body
        .contains("The platforms come from <code>config.yaml</code>."));
    assert!(page.body.contains(
        "The settings come from <code>config.yaml</code> and the <code>.env</code> file"
    ));
}

#[tokio::test]
async fn the_status_page_shows_the_gateway_and_escapes_what_config_sets() {
    assert_status_page_escapes_config().await;
    assert_status_page_sorts_platforms().await;

    let page = status_page("model: [unclosed\n", stopped).await;
    assert_eq!(page.status, 200);
    assert!(
        page.body.contains("could not be read here"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("<dt>Model</dt>"));
    assert!(!page.body.contains("<dt>Platforms enabled</dt>"));
    assert!(page
        .body
        .contains(r#"<p class="note">This page is read-only. Reload it to update.</p>"#));
    let page = status_page("platforms: {}\n", stopped).await;
    assert!(page.body.contains("None named. The gateway uses gpt-5.5."));
    assert!(page
        .body
        .contains("<dd>None in <code>config.yaml</code></dd>"));
}

#[tokio::test]
async fn a_missing_config_is_not_shown_as_a_fault() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let cookie = served.sign_in().await;
    std::fs::remove_file(served.home.path().join("config.yaml")).unwrap();
    let page = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    served.stop().await;
    assert_eq!(page.status, 200);
    assert!(
        page.body.contains("Run <code>reformed setup</code>"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("Warning:"));
    assert!(!page.body.contains("<dt>Model</dt>"));
    // Any other failure to find the file is a fault.
    assert_eq!(
        dash_settings::read_config(Path::new("bad\0home")).err(),
        Some("unreadable")
    );
}

/// Reading a device or pipe could block or never end.
#[cfg(unix)]
#[test]
fn a_config_that_is_not_a_regular_file_is_not_read() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.yaml");
    std::fs::write(&config, "").unwrap();
    assert!(dash_settings::read_config(home.path()).is_ok());
    std::fs::remove_file(&config).unwrap();
    std::os::unix::fs::symlink("/dev/null", config).unwrap();
    assert_eq!(
        dash_settings::read_config(home.path()).err(),
        Some("unreadable")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn status_probe_leaves_the_async_worker_free() {
    thread_local! {
        static ON_RUNTIME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    ON_RUNTIME.set(true);
    let page = status_page(PLAIN_CONFIG, |_| Ok((!ON_RUNTIME.get()).then_some(4242))).await;
    assert_eq!(page.status, 200);
    assert!(
        page.body.contains("Running (PID 4242)"),
        "status probe ran on the async worker"
    );
}

#[tokio::test]
async fn status_reads_the_exact_config_limit_and_skips_one_extra_byte() {
    let mut config = String::from("model: size-boundary\n# ");
    config.extend(std::iter::repeat_n(
        'x',
        dash_settings::MAX_CONFIG_BYTES as usize - config.len(),
    ));
    let page = status_page(&config, stopped).await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("size-boundary"));
    config.push('x');
    let page = status_page(&config, stopped).await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("is larger than 1 MiB"));
    assert!(!page.body.contains("could not be read here"));
    assert!(!page.body.contains("size-boundary"));
}

#[tokio::test]
async fn a_failed_probe_never_reports_the_gateway_as_stopped() {
    let probes: [(GatewayProbe, u16); 2] = [
        (|_| panic!("fixture probe failed"), 500),
        (|_| Err(std::io::Error::other("fixture probe failed")), 200),
    ];
    for (probe, status) in probes {
        let page = status_page(PLAIN_CONFIG, probe).await;
        assert_eq!(page.status, status);
        assert!(!page.body.contains("Not running"));
        assert!(!page.body.contains("fixture probe failed"));
        // The rest of the page survives a probe that reports an error.
        let rendered = status == 200;
        let advice = "<dd>Could not be checked. Run <code>reformed doctor --deep</code>.</dd>";
        assert_eq!(page.body.contains(advice), rendered);
        assert_eq!(page.body.contains("status-model"), rendered);
        assert_eq!(page.body.contains("Sign out"), rendered);
    }
}

#[tokio::test]
async fn status_skips_a_directory_and_head_has_no_body() {
    let served = Served::start(PLAIN_CONFIG, running).await;
    let cookie = served.sign_in().await;
    let headers = [("Cookie", cookie.as_str())];
    let head = served.call("HEAD", "/", &headers).await;
    let config = served.home.path().join("config.yaml");
    std::fs::rename(&config, served.home.path().join("aside.yaml")).unwrap();
    std::fs::create_dir(config).unwrap();
    let page = served.call("GET", "/", &headers).await;
    served.stop().await;
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(page.status, 200);
    assert!(page.body.contains("could not be read"));
    assert!(page.body.contains("Running (PID 4242)"));
}

/// Every path the secrets test fetches with a valid session.
const SECRET_PATHS: [&str; 11] = [
    "/",
    "/jobs",
    "/launch",
    "/static/dashboard.css",
    "/static/../config.yaml",
    "/static/%2e%2e/config.yaml",
    "/static/..%2f.env",
    "/C:/Windows/win.ini",
    "/..%5cconfig.yaml",
    "/.env",
    "/config.yaml",
];

/// The bodies of [`SECRET_PATHS`], each refused with 404 unless it is a real page.
async fn fetch_secret_paths(served: &Served, cookie: &str) -> Vec<String> {
    let mut bodies = Vec::new();
    for path in SECRET_PATHS {
        let reply = served.call("GET", path, &[("Cookie", cookie)]).await;
        if !["/", "/jobs", "/launch", "/static/dashboard.css"].contains(&path) {
            assert_eq!(reply.status, 404, "{path}");
            reply.assert_strict();
        }
        bodies.push(reply.body);
    }
    bodies
}

#[tokio::test]
async fn no_page_shows_a_secret_from_config_or_env() {
    let config = format!(
        "model: canary-free-model\n\
         llm_providers:\n  planted:\n    base_url: http://127.0.0.1:1\n    api_key: {CANARY}\n\
         platforms:\n  api_server:\n    enabled: true\n    token: {CANARY}\n"
    );
    let served = Served::start(&config, stopped).await;
    tokio::fs::write(
        served.home.path().join(".env"),
        format!(
            "OPENAI_API_KEY={CANARY}\n\
             API_SERVER_KEY={CANARY}\n\
             {CANARY}=value\n\
             UNKNOWN_KEY={CANARY}\n\
             TERMINAL_ENV={CANARY}\n\
             TERMINAL_BACKEND={CANARY}\n\
             TERMINAL_TIMEOUT={CANARY}\n\
             HERMES_MAX_TURNS={CANARY}\n\
             HERMES_MAX_TURNS_UNLIMITED={CANARY}\n"
        ),
    )
    .await
    .unwrap();
    let folder = served.home.path().join("cron");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("planted.json"), super::jobs::planted_job()).unwrap();
    let ticket = served.ticket(false);
    let cookie = served.sign_in().await;
    let id = cookie
        .strip_prefix(&format!("ra_dashboard_{}=", served.addr.port()))
        .unwrap()
        .to_string();
    let signed_in = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    assert!(
        signed_in.body.contains("canary-free-model"),
        "config was read"
    );
    assert!(signed_in.body.contains("<dd>API Server</dd>"));
    let mut bodies = vec![signed_in.body];
    bodies.extend(fetch_secret_paths(&served, &cookie).await);
    assert!(bodies.iter().any(|body| body.contains("Planted job")));
    for body in &bodies {
        assert!(
            !body.contains(CANARY),
            "a page showed the canary from config, env or a job"
        );
        assert!(
            !body.contains(ticket.as_str()),
            "a page showed the sign-in ticket"
        );
        assert!(!body.contains(id.as_str()), "a page showed the session id");
    }
    served.stop().await;
}

#[tokio::test]
async fn the_stylesheet_is_compiled_in() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let reply = served.call("GET", "/static/dashboard.css", &[]).await;
    assert_eq!(reply.status, 200);
    reply.assert_strict();
    assert_eq!(
        reply.header("content-type").as_deref(),
        Some("text/css; charset=utf-8")
    );
    assert_eq!(reply.body, STYLESHEET);
    // Text follows the browser's own size, and links take the text colour.
    assert!(STYLESHEET.contains("font: 1rem/1.5 "));
    // A Windows checkout can give the file CRLF line endings.
    assert!(STYLESHEET
        .replace('\r', "")
        .contains("main a {\n  color: inherit;"));
    served.stop().await;
}

#[tokio::test]
async fn an_icon_request_is_answered_without_a_body() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let reply = served.call("GET", "/favicon.ico", &[]).await;
    served.stop().await;
    assert_eq!(reply.status, 204);
    assert!(reply.body.is_empty());
    reply.assert_strict();
}

#[tokio::test]
async fn an_unknown_address_shows_the_same_page_to_everyone() {
    let served = Served::start(PLAIN_CONFIG, running).await;
    let cookie = served.sign_in().await;
    let stranger = served.call("GET", "/absent", &[]).await;
    let signed_in = served
        .call("GET", "/absent", &[("Cookie", cookie.as_str())])
        .await;
    served.stop().await;
    assert_eq!(stranger.status, 404);
    assert_eq!(signed_in.status, 404);
    stranger.assert_strict();
    assert_eq!(stranger.header("content-type").as_deref(), Some(HTML));
    assert_eq!(stranger.body, signed_in.body);
    for shown in [
        "<title>Page not found · Reformed Agent</title>",
        "<span class=\"brand\">Reformed Agent</span>",
        "<h1>Page not found</h1>",
        "at this address, but you can open <a href=\"/\">Status</a>.</p>",
    ] {
        assert!(stranger.body.contains(shown), "{}", stranger.body);
    }
    for hidden in ["absent", env!("CARGO_PKG_VERSION"), "status-model", "4242"] {
        assert!(!stranger.body.contains(hidden), "{}", stranger.body);
    }
}
