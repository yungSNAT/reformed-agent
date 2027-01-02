// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

async fn seed_import_source(root: &Path) -> String {
    let src_dir = root.join("src");
    tokio::fs::create_dir_all(&src_dir).await.unwrap();
    let src = src_dir.join("team.yaml");
    tokio::fs::write(&src, "name: orig\nmodel: m\n")
        .await
        .unwrap();
    src.to_str().unwrap().to_owned()
}

#[tokio::test]
async fn profile_import_error_and_initial_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let m = config_err(profile(tmp.path(), "import", ProfileArgs::default()).await);
    assert!(m.contains("profile import usage"));
    let missing = tmp.path().join("nope.yaml");
    let bad = ProfileArgs {
        name: s(missing.to_str().unwrap()),
        ..Default::default()
    };
    let m = config_err(profile(tmp.path(), "import", bad).await);
    assert!(m.contains("source not found"));

    let src_str = seed_import_source(tmp.path()).await;
    let first = ProfileArgs {
        name: Some(src_str),
        alias_name: s(" tm "),
        ..Default::default()
    };
    profile(tmp.path(), "import", first).await.unwrap();
    let v = load_profile_yaml(&pdir(tmp.path()).join("team.yaml")).unwrap();
    assert_eq!(
        (v["name"].as_str(), v["model"].as_str()),
        (Some("team"), Some("m"))
    );
    assert_eq!(
        read_aliases(tmp.path()).get("tm").map(String::as_str),
        Some("team")
    );
}

#[tokio::test]
async fn profile_import_overwrite_and_no_alias_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let src_str = seed_import_source(tmp.path()).await;
    let base = ProfileArgs {
        name: Some(src_str.clone()),
        ..Default::default()
    };
    profile(tmp.path(), "import", base).await.unwrap();

    let dup = ProfileArgs {
        name: Some(src_str.clone()),
        ..Default::default()
    };
    let m = config_err(profile(tmp.path(), "import", dup).await);
    assert!(m.contains("re-run with -y"));

    let force = ProfileArgs {
        name: Some(src_str.clone()),
        import_name: s("team"),
        yes: true,
        ..Default::default()
    };
    profile(tmp.path(), "import", force).await.unwrap();

    let other = ProfileArgs {
        name: Some(src_str),
        import_name: s("other"),
        secondary: s("zz"),
        no_alias: true,
        ..Default::default()
    };
    profile(tmp.path(), "import", other).await.unwrap();
    assert!(pdir(tmp.path()).join("other.yaml").exists());
    assert!(!read_aliases(tmp.path()).contains_key("zz"));
}

#[tokio::test]
async fn profile_unknown_action_is_ok_and_noop() {
    let tmp = tempfile::tempdir().unwrap();
    profile(tmp.path(), "frobnicate", ProfileArgs::default())
        .await
        .unwrap();
    assert!(!pdir(tmp.path()).exists());
}

#[tokio::test]
async fn logs_missing_and_present() {
    let tmp = tempfile::tempdir().unwrap();
    run_logs(cli_for(tmp.path()), 10, false).await.unwrap();

    let logs = tmp.path().join("logs");
    tokio::fs::create_dir_all(&logs).await.unwrap();
    tokio::fs::write(logs.join("hermes.log"), "one\ntwo\nthree\n")
        .await
        .unwrap();
    run_logs(cli_for(tmp.path()), 2, false).await.unwrap();
    run_logs(cli_for(tmp.path()), 100, false).await.unwrap();
}

#[tokio::test]
async fn dashboard_refuses_a_non_loopback_bind_and_a_taken_port() {
    let tmp = tempfile::tempdir().unwrap();
    for host in [" 0.0.0.0 ", "192.0.2.1", "::"] {
        let m = config_err(run_dashboard(cli_for(tmp.path()), host.into(), 0, true).await);
        assert!(m.contains("loopback only"), "{host}: {m}");
    }
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let m = config_err(run_dashboard(cli_for(tmp.path()), "127.0.0.1".into(), port, true).await);
    assert!(m.contains("cannot bind the dashboard"), "{m}");
    assert!(!tmp.path().join("config.yaml").exists());
}

/// The dashboard serves until stopped and leaves `config.yaml` alone: it no longer turns the API
/// server on.
#[tokio::test]
async fn dashboard_serves_without_writing_the_api_server_into_config() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.yaml");
    let initial = "model: m\nplatforms:\n  api_server:\n    enabled: false\n";
    tokio::fs::write(&config, initial).await.unwrap();
    let served = tokio::time::timeout(
        std::time::Duration::from_millis(300),
        run_dashboard(cli_for(tmp.path()), "localhost".into(), 0, true),
    )
    .await;
    assert!(
        served.is_err(),
        "the dashboard was still serving: {served:?}"
    );
    assert_eq!(tokio::fs::read_to_string(&config).await.unwrap(), initial);
}

#[cfg(unix)]
#[test]
fn the_dashboard_finds_a_live_gateway_by_its_pid_file() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(
        running_gateway_pid(home.path()).unwrap(),
        None,
        "no pid file"
    );
    std::fs::write(gateway_pid_path_in(home.path()), "invalid").unwrap();
    assert_eq!(
        running_gateway_pid(home.path()).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    // Block in a shell builtin until wait closes stdin, leaving no child process.
    let mut gateway = std::process::Command::new("sh")
        .args(["-c", "read -r line || :", "reformed gateway"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::fs::write(
        gateway_pid_path_in(home.path()),
        format!("{}\n", gateway.id()),
    )
    .unwrap();
    let live_pid = running_gateway_pid(home.path());
    assert!(gateway.wait().unwrap().success());
    assert_eq!(live_pid.unwrap(), Some(gateway.id()));
    assert_eq!(
        running_gateway_pid(home.path()).unwrap(),
        None,
        "a dead pid"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod local_operator_commands {
    use super::*;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        process::{Command, Stdio},
    };

    fn isolated(test: &str, run: impl FnOnce(&Path)) {
        const ROOT: &str = "HERMES_STATUS_FIXTURE_ROOT";

        if let Some(path) = std::env::var_os(ROOT) {
            let root = Path::new(&path);
            assert_eq!(root, std::env::current_dir().unwrap().as_path());
            run(root);
            return;
        }

        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path().canonicalize().unwrap();
        let (_, module) = module_path!().split_once("::").unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap()); // nosemgrep: rust.lang.security.current-exe.current-exe
        child
            .args(["--exact", &format!("{module}::{test}"), "--nocapture"])
            .current_dir(&root)
            .stdin(Stdio::null())
            .env_clear()
            .env(ROOT, &root)
            .env("HOME", &root)
            .env("HERMES_HOME", &root)
            .env("PATH", &root)
            .env("TMPDIR", &root);
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            child.env(
                "LLVM_PROFILE_FILE",
                std::env::current_dir().unwrap().join(profile),
            );
        }

        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("running 1 test"),
            "{test}: {}\n{stdout}\n{stderr}",
            output.status
        );
    }

    fn write_executable(path: &Path, script: &str) {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    struct NoBrowserGuard(Option<std::ffi::OsString>);

    impl NoBrowserGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var_os("HERMES_NO_BROWSER");
            if let Some(v) = val {
                std::env::set_var("HERMES_NO_BROWSER", v);
            } else {
                std::env::remove_var("HERMES_NO_BROWSER");
            }
            Self(prev)
        }
    }

    impl Drop for NoBrowserGuard {
        fn drop(&mut self) {
            if let Some(prev) = self.0.take() {
                std::env::set_var("HERMES_NO_BROWSER", prev);
            } else {
                std::env::remove_var("HERMES_NO_BROWSER");
            }
        }
    }

    #[test]
    fn dashboard_opener_passes_one_url_argument_and_reports_errors() {
        use hermes_cli::try_open_url;

        isolated(
            "dashboard_opener_passes_one_url_argument_and_reports_errors",
            |root| {
                let _clear = NoBrowserGuard::set(None);
                #[cfg(target_os = "macos")]
                let opener = root.join("open");
                #[cfg(target_os = "linux")]
                let opener = root.join("xdg-open");
                let url = "http://127.0.0.1:24680/?case=wattle&theme=dark";
                assert!(matches!(
                    try_open_url(url),
                    Err(AgentError::Io(message)) if message.contains("open browser command failed")
                ));
                hermes_cli::spawn_open_url(url);

                write_executable(
                    &opener,
                    "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$HOME/browser-url\"\n",
                );
                try_open_url(url).unwrap();
                assert_eq!(
                    fs::read_to_string(root.join("browser-url")).unwrap(),
                    format!("{url}\n")
                );

                write_executable(&opener, "#!/bin/sh\nexit 37\n");
                assert!(matches!(
                    try_open_url(url),
                    Err(AgentError::Io(message)) if message.contains("open browser command exited") && message.contains("37")
                ));

                {
                    let _disabled = NoBrowserGuard::set(Some("1"));
                    try_open_url(url).unwrap();
                    let _re_enabled = NoBrowserGuard::set(None);
                    assert!(try_open_url(url).is_err());
                }
            },
        );
    }

    #[test]
    fn debug_report_lists_enabled_platforms_and_preserves_the_tail_with_invalid_config() {
        isolated(
            "debug_report_lists_enabled_platforms_and_preserves_the_tail_with_invalid_config",
            |root| {
                let cli = cli_for(root);
                assert_eq!(hermes_state_root(&cli), root);
                let config = root.join("config.yaml");
                fs::write(
                    &config,
                    "platforms:\n  telegram:\n    enabled: true\n  discord:\n    enabled: false\n  slack:\n    enabled: true\n",
                )
                .unwrap();
                let logs = root.join("logs");
                fs::create_dir(&logs).unwrap();
                fs::write(
                    logs.join("hermes.log"),
                    "older fixture line\nnewest fixture line\n",
                )
                .unwrap();

                #[cfg(target_os = "macos")]
                {
                    let plist = gateway_launchd_plist_path().unwrap();
                    assert!(plist.starts_with(root));
                    fs::create_dir_all(plist.parent().unwrap()).unwrap();
                    fs::write(plist, "fixture\n").unwrap();
                    write_executable(&root.join("launchctl"), "#!/bin/sh\n[ \"$1\" = print ]\n");
                }

                let report = collect_debug_report(&cli, 1).unwrap();
                assert!(report.contains("- enabled_platforms: slack, telegram\n"));
                assert!(report.contains("newest fixture line"));
                assert!(!report.contains("older fixture line"));
                #[cfg(target_os = "macos")]
                assert!(report.contains("- gateway_service: Gateway service: installed"));

                fs::write(&config, "[invalid YAML").unwrap();
                let report = collect_debug_report(&cli, 1).unwrap();
                assert!(report.contains("- enabled_platforms: (none)\n"));
                assert!(report.contains("newest fixture line"));

                fs::write(&config, "max_turns: 0\n").unwrap();
                let report = collect_debug_report(&cli, 1).unwrap();
                assert!(!report.contains("## Config Summary"));

                fs::write(&config, "model: openai:gpt-5.5\n").unwrap();
                fs::create_dir_all(root.join("profiles")).unwrap();
                run_status(cli_for(root)).unwrap();
            },
        );
    }
}

fn debug_args(action: &str, url: Option<String>, expire: u32) -> hermes_cli::cli::DebugArgs {
    hermes_cli::cli::DebugArgs {
        action: Some(action.into()),
        url,
        lines: 5,
        expire,
        local: true,
        yes: false,
    }
}

#[tokio::test]
async fn debug_actions() {
    let tmp = tempfile::tempdir().unwrap();
    let cli = cli_for(tmp.path());
    let reports = debug_reports_dir_for_cli(&cli);
    assert!(reports.starts_with(tmp.path()));

    run_debug(cli_for(tmp.path()), debug_args("list", None, 30))
        .await
        .unwrap();
    assert!(reports.exists());

    let keep = reports.join("keep.md");
    tokio::fs::write(&keep, "x").await.unwrap();
    run_debug(cli_for(tmp.path()), debug_args("list", None, 30))
        .await
        .unwrap();
    assert!(keep.exists());

    let m = config_err(run_debug(cli_for(tmp.path()), debug_args("delete", None, 30)).await);
    assert!(m.contains("debug delete requires"));

    let target = tmp.path().join("report.md");
    tokio::fs::write(&target, "r").await.unwrap();
    run_debug(
        cli_for(tmp.path()),
        debug_args("delete", Some(format!("file://{}", target.display())), 30),
    )
    .await
    .unwrap();
    assert!(!target.exists());
    run_debug(
        cli_for(tmp.path()),
        debug_args("delete", Some(target.to_str().unwrap().to_string()), 30),
    )
    .await
    .unwrap();

    let m = config_err(run_debug(cli_for(tmp.path()), debug_args("bogus", None, 30)).await);
    assert!(m.contains("Unknown debug action 'bogus'"));
}

#[tokio::test]
async fn debug_share_local_prunes_and_writes_report() {
    let tmp = tempfile::tempdir().unwrap();
    let cli = cli_for(tmp.path());
    let reports = debug_reports_dir_for_cli(&cli);
    assert!(reports.starts_with(tmp.path()));
    let pid_path = gateway_pid_path_for_cli(&cli);
    assert!(pid_path.starts_with(tmp.path()));
    if let Some(parent) = pid_path.parent() {
        tokio::fs::create_dir_all(parent).await.unwrap();
    }
    tokio::fs::write(&pid_path, std::process::id().to_string())
        .await
        .unwrap();
    tokio::fs::create_dir_all(&reports).await.unwrap();
    let old = reports.join("old-debug-report.md");
    tokio::fs::write(&old, "old").await.unwrap();
    age_file(&old);
    let store = debug_pending_pastes_path(&reports);
    tokio::fs::write(
        &store,
        serde_json::to_string(&vec![PendingPasteDelete {
            url: "https://paste.rs/old".into(),
            expires_at_unix: 1,
        }])
        .unwrap(),
    )
    .await
    .unwrap();

    run_debug(cli, debug_args("share", None, 1)).await.unwrap();
    assert!(!old.exists());
    assert!(!store.exists());
    let reports_written = list_saved_debug_reports(&reports);
    assert_eq!(reports_written.len(), 1);
    let body = tokio::fs::read_to_string(&reports_written[0])
        .await
        .unwrap();
    assert!(body.starts_with("# Hermes Debug Report"));
    assert!(body.contains("- gateway_pid:"));
}

fn list_saved_debug_reports(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with("-debug-report.md"))
        .collect()
}

async fn assert_debug_upload_case(
    client: &reqwest::Client,
    target: String,
    shared: bool,
    report: &str,
    paste_url: &str,
) {
    let temp = tempfile::tempdir().unwrap();
    let reports_dir = temp.path();
    let assert_saved = || {
        let reports = list_saved_debug_reports(reports_dir);
        assert_eq!(reports.len(), 1);
        assert_eq!(read_text_sync(&reports[0]), report);
    };
    let started = jiff::Timestamp::now().as_second();
    let (path, saved) = save_debug_report(reports_dir, report).await.unwrap();
    assert_saved();
    let told = upload_debug_report(reports_dir, &path, saved, 2, client.post(target)).await;
    let latest = jiff::Timestamp::now().as_second();
    assert_saved();
    let pending = debug_pending_pastes_path(reports_dir);
    if shared {
        let entries: Vec<PendingPasteDelete> =
            serde_json::from_slice(&tokio::fs::read(pending).await.unwrap()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].url, paste_url);
        let curl = if cfg!(windows) { "curl.exe" } else { "curl" };
        assert_eq!(
            told,
            format!("Shared debug report URL: {paste_url}\nTo delete that page, run:\n  {curl} -X DELETE {paste_url}")
        );
        assert!((started + 172_800..=latest + 172_800).contains(&entries[0].expires_at_unix));
    } else {
        assert!(told.starts_with("Debug share upload failed"), "{told}");
        assert!(told.ends_with(&path.display().to_string()), "{told}");
        assert!(!pending.exists());
    }
}

#[tokio::test]
async fn debug_upload_records_success_and_retains_local_report_on_failure() {
    use wiremock::matchers::{body_string, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let req = debug_paste_upload_request().build().unwrap();
    assert_eq!(
        (req.method(), req.url().as_str()),
        (&reqwest::Method::POST, "https://paste.rs/")
    );
    let server = MockServer::start().await;
    assert!(server.address().ip().is_loopback());
    let paste_url = "https://paste.rs/fixture-report";
    let report = "# Fixture diagnostics\n\nService ready.\n";
    for (route, status, response) in [
        ("/available", 201, format!(" {paste_url}\n")),
        (
            "/unavailable",
            503,
            "https://paste.rs/rejected-fixture".into(),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .and(header("Content-Type", "text/plain; charset=utf-8"))
            .and(body_string(report))
            .respond_with(ResponseTemplate::new(status).set_body_string(response))
            .expect(1)
            .mount(&server)
            .await;
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap();
    for (target, shared) in [
        (format!("{}/available", server.uri()), true),
        (format!("{}/unavailable", server.uri()), false),
        ("invalid URL".to_owned(), false),
    ] {
        assert_debug_upload_case(&client, target, shared, report, paste_url).await;
    }
}

#[test]
fn status_runs_with_route_health_variants() {
    let tmp = tempfile::tempdir().unwrap();
    let cli = cli_for(tmp.path());
    let rh = route_health_state_path_for_cli(&cli);
    assert!(rh.starts_with(tmp.path()));
    if let Some(parent) = rh.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&rh, "{ not json").unwrap();
    run_status(cli_for(tmp.path())).unwrap();
    std::fs::write(
        &rh,
        r#"{"summary":{"overall":"healthy","entries":3,"average_score":0.75}}"#,
    )
    .unwrap();
    run_status(cli_for(tmp.path())).unwrap();
    assert!(rh.exists());
}

fn read_text_sync(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[tokio::test]
async fn status_debug_log_and_profile_edge_cases() {
    let tmp = tempfile::tempdir().unwrap();
    tokio::fs::create_dir_all(tmp.path().join("profiles"))
        .await
        .unwrap();
    run_status(cli_for(tmp.path())).unwrap();

    let long_log = tmp.path().join("no_newline.log");
    tokio::fs::write(&long_log, "x".repeat(256)).await.unwrap();
    let snap = capture_debug_log_snapshot(&long_log, 5, 64);
    assert!(snap.full_text.unwrap().contains("truncated"));

    tokio::fs::write(tmp.path().join("config.yaml"), "model: openai:gpt-5.5\n")
        .await
        .unwrap();
    let report = collect_debug_report(&cli_for(tmp.path()), 5).unwrap();
    assert!(report.contains("openai:gpt-5.5"));

    let mut aliases = BTreeMap::new();
    aliases.insert("w".into(), "work".into());
    save_profile_aliases(&tmp.path().join("profiles").join("aliases.json"), &aliases).unwrap();
    write_profile(tmp.path(), "work", "name: work\nmodel: openai:gpt-5.5\n");
    profile(
        tmp.path(),
        "use",
        ProfileArgs {
            name: s("work"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    profile(tmp.path(), "list", ProfileArgs::default())
        .await
        .unwrap();
    profile(tmp.path(), "show", ProfileArgs::default())
        .await
        .unwrap();
}

#[cfg(unix)]
const SDP_COV_MODE: &str = "HERMES_SDP_COV_MODE";
#[cfg(unix)]
const SDP_COV_PASS: &str = "sdp_cov_pass";

/// The subprocess side: runs one mode, then prints the pass marker.
#[cfg(unix)]
async fn run_cov_mode_child(mode: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let cli = cli_for(tmp.path());
    if mode.starts_with("dashboard") && mode != "dashboard-stuck" {
        let no_open = mode == "dashboard-no-open";
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(800),
            run_dashboard(cli, "127.0.0.1".into(), 0, no_open),
        )
        .await;
    } else {
        assert!(matches!(mode, "logs-ctrl-c" | "dashboard-stuck"));
        let log_dir = tmp.path().join("logs");
        tokio::fs::create_dir_all(&log_dir).await.unwrap();
        tokio::fs::write(log_dir.join("hermes.log"), "hello\n")
            .await
            .unwrap();
        let ready_file = tmp.path().join("tail.ready");
        std::env::set_var("HERMES_SDP_TAIL_READY", &ready_file);
        let pid = std::process::id() as libc::pid_t;
        let interrupt = async {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !ready_file.exists() && std::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            // SAFETY: send SIGINT only to this isolated test process.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
        };
        // Start waiting before the mock tail can signal readiness.
        let command = async {
            if mode == "dashboard-stuck" {
                run_dashboard(cli, "127.0.0.1".into(), 0, false).await
            } else {
                run_logs(cli, 5, true).await
            }
        };
        let ((), result) = tokio::join!(biased; interrupt, command);
        result.unwrap();
        assert!(ready_file.exists());
    }
    println!("{SDP_COV_PASS}");
}

/// The parent side: re-runs this test in a subprocess with `bin_name` faked on `PATH`.
#[cfg(unix)]
fn run_cov_mode_parent(mode: &str, bin_name: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let (_, module) = module_path!().split_once("::").unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let bin = bin_dir.path().join(bin_name);
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap()); // nosemgrep: rust.lang.security.current-exe.current-exe
    cmd.arg("--exact")
        .arg(format!(
            "{module}::dashboard_auto_open_and_logs_follow_ctrl_c_subprocess"
        ))
        .arg("--nocapture")
        .env(SDP_COV_MODE, mode)
        .env("HERMES_SDP_OPENED", bin_dir.path().join("opened"))
        .env("PATH", format!("{}:{orig_path}", bin_dir.path().display()))
        .env_remove("HERMES_NO_BROWSER");
    if mode == "dashboard-no-browser" {
        cmd.env("HERMES_NO_BROWSER", "1");
    }
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", std::path::absolute(profile).unwrap());
    }
    let (status, stdout, _) = crate::test_subprocess_helpers::run_bounded(
        &mut cmd,
        None,
        std::time::Duration::from_secs(15),
        &format!("mode={mode}"),
    );
    assert!(
        status.success() && stdout.contains(SDP_COV_PASS),
        "mode={mode} failed ({status})"
    );
    // A link goes to the browser only where its redeemer can be checked and opening is
    // wanted; otherwise, or when the browser does not open, it is printed.
    let opened = mode == "dashboard-opened"
        && hermes_desktop_gateway::webapp::handoff::launch_links_checked();
    if mode == "dashboard-stuck" {
        assert!(stdout.contains("Press Ctrl+C to stop the dashboard."));
        assert!(!stdout.contains("#ticket="));
    } else if opened {
        assert!(stdout.contains("Opened the dashboard in your browser."));
        assert!(!stdout.contains("#ticket="));
    } else if mode.starts_with("dashboard") {
        assert!(stdout.contains("/launch#ticket="));
        if mode == "dashboard" && hermes_desktop_gateway::webapp::handoff::launch_links_checked() {
            let attempted = std::fs::read_to_string(bin_dir.path().join("opened")).unwrap();
            assert!(attempted.contains("/launch#ticket="));
            assert!(
                !stdout.contains(attempted.trim()),
                "reused a failed launch ticket"
            );
        }
    } else {
        assert!(stdout.contains("Stopped tailing logs."));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn dashboard_auto_open_and_logs_follow_ctrl_c_subprocess() {
    if let Ok(mode) = std::env::var(SDP_COV_MODE) {
        run_cov_mode_child(&mode).await;
        return;
    }

    for (mode, bin_name, script) in [
        ("dashboard", "xdg-open", "#!/bin/sh\nprintf '%s\\n' \"$1\" > \"$HERMES_SDP_OPENED\"\nexit 1\n"),
        ("dashboard-opened", "xdg-open", "#!/bin/sh\nexit 0\n"),
        #[cfg(target_os = "linux")]
        ("dashboard-stuck", "xdg-open", "#!/bin/sh\ntouch \"$HERMES_SDP_TAIL_READY\"\nexec sleep 30\n"),
        ("dashboard-no-open", "xdg-open", "#!/bin/sh\nexit 0\n"),
        ("dashboard-no-browser", "xdg-open", "#!/bin/sh\nexit 0\n"),
        (
            "logs-ctrl-c",
            "tail",
            "#!/bin/sh\n[ -n \"$HERMES_SDP_TAIL_READY\" ] && : > \"$HERMES_SDP_TAIL_READY\"\nexec sleep 10\n",
        ),
    ] {
        run_cov_mode_parent(mode, bin_name, script);
    }

    report_tail_wait_status(Err(std::io::Error::other("wait failed")));
    report_tail_wait_status(Ok(tokio::process::Command::new("true")
        .status()
        .await
        .unwrap()));
}

#[test]
fn status_empty_profiles_log_boundary_and_parentless_aliases_cover_edges() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    let cli = <Cli as clap::Parser>::try_parse_from([
        "reformed",
        "-C",
        &dir.path().display().to_string(),
    ])
    .unwrap();
    run_status(cli).unwrap();

    // Truncated log cut right on a newline boundary (on_boundary == true, line 338).
    let log_file = dir.path().join("boundary.log");
    std::fs::write(&log_file, "abcde\nfghij").unwrap();
    let snap = capture_debug_log_snapshot(&log_file, 10, 5);
    assert!(snap.tail_text.contains("fghij"));

    // Parentless root path exercises `path.parent()` None branch (line 743).
    assert!(save_profile_aliases(Path::new("/"), &std::collections::BTreeMap::new()).is_err());
}
