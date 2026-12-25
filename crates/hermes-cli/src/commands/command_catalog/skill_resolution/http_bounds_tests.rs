use super::*;

use super::http_test_fixtures::{
    chunked_http_response, closed_loopback_base_url, raw_http_body, raw_http_declared_len,
    spawn_raw_http_responses,
};

fn loopback_test_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build loopback client")
}

fn minimal_skill_zip() -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("bundle/SKILL.md", opts).expect("entry");
    std::io::Write::write_all(&mut writer, b"---\nname: demo\n---\nok\n").expect("write");
    // 2 MiB of padding keeps the archive well under its 32 MiB cap.
    std::io::Write::write_all(&mut writer, &vec![b'a'; 2 << 20]).expect("pad");
    writer.finish().expect("finish").into_inner()
}

fn shell_cmd(unix_script: &str, win_script: &str) -> ParsedBootstrapCommand {
    let (exec, flag, script) = if cfg!(windows) {
        ("cmd", "/C", win_script)
    } else {
        ("sh", "-c", unix_script)
    };
    ParsedBootstrapCommand {
        display: format!("{exec} {flag} {script}"),
        executable: exec.to_string(),
        args: vec![flag.to_string(), script.to_string()],
    }
}

fn entry(kind: &str, path: &str) -> GitHubTreeEntry {
    GitHubTreeEntry {
        path: path.into(),
        kind: kind.into(),
    }
}

async fn run_gh_entries(
    c: &reqwest::Client,
    tree: Vec<GitHubTreeEntry>,
    raw_base: &str,
    api_base: &str,
) -> Result<Vec<(String, Bytes)>, AgentError> {
    let src = ResolvedSkillSource {
        repo: "org/repo".into(),
        branch: "main".into(),
        skill_dir: "skills/demo".into(),
    };
    fetch_github_skill_entries(
        c,
        &src,
        std::future::ready(Ok(tree)),
        raw_base,
        api_base,
        |cl, u, a| cl.get(u).header("Accept", a),
    )
    .await
}

#[tokio::test]
async fn bounded_http_reader_enforces_content_length_stream_and_error_caps() {
    let client = loopback_test_client();
    let resps = vec![
        raw_http_declared_len("200 OK", 9_999_999, b"x"),
        chunked_http_response("200 OK", &[b"0123456789", b"abcdefghij"]),
        raw_http_declared_len("200 OK", 100, b"abc"),
        chunked_http_response("200 OK", &[b"{\"ok\":", b"true}"]),
        raw_http_body("502 Bad Gateway", &[b'e'; 40]),
        raw_http_body("404 Not Found", b"miss"),
    ];
    let (base, task) = spawn_raw_http_responses(resps).await;
    let r = client.get(&base).send().await.expect("r1");
    assert!(read_bounded_http_bytes_raw(r, 16)
        .await
        .expect_err("cl")
        .contains("16 bytes"));
    let r = client.get(&base).send().await.expect("r2");
    assert!(read_bounded_http_bytes_raw(r, 12)
        .await
        .expect_err("ch")
        .contains("12 bytes"));
    let r = client.get(&base).send().await.expect("r3");
    assert!(read_bounded_http_bytes_raw(r, 200).await.is_err());
    let r = client.get(&base).send().await.expect("r4");
    let v: serde_json::Value = read_bounded_http_json_raw(r, 64).await.expect("json");
    assert_eq!(v["ok"], true);
    let r = client.get(&base).send().await.expect("r5");
    assert_eq!(
        read_bounded_http_error_body(r, 8).await,
        "eeeeeeee...[truncated]"
    );
    let r = client.get(&base).send().await.expect("r6");
    assert_eq!(read_bounded_http_error_body(r, 8).await, "miss");
    task.await.expect("task");
}

#[tokio::test]
async fn github_skill_entries_handles_raw_fallback_and_missing_skill() {
    let client = loopback_test_client();
    // A 2 MiB skill file is well under the 4 MiB cap.
    let resps = vec![
        raw_http_body("200 OK", &vec![b's'; 2 << 20]),
        raw_http_body("404 Not Found", b"no"),
        raw_http_body("200 OK", b"note"),
        raw_http_body("200 OK", b"docs"),
    ];
    let (base, task) = spawn_raw_http_responses(resps).await;
    let ok_tree = vec![
        entry("blob", "other/SKILL.md"),
        entry("tree", "skills/demo/sub"),
        entry("blob", "skills/demo/SKILL.md"),
        entry("blob", "skills/demo/notes.md"),
    ];
    let files = run_gh_entries(&client, ok_tree, &base, &base)
        .await
        .expect("ok");
    assert_eq!(files.len(), 2);
    let miss = vec![entry("blob", "skills/demo/README.md")];
    let err = run_gh_entries(&client, miss, &base, &base)
        .await
        .expect_err("miss");
    assert!(err.to_string().contains("missing SKILL.md"));
    task.await.expect("task");
}

#[tokio::test]
async fn github_skill_entries_rejects_oversized_and_api_errors() {
    let client = loopback_test_client();
    let big_err = vec![b'x'; REGISTRY_ERROR_BODY_MAX_BYTES + 16];
    let resps = vec![
        raw_http_declared_len("200 OK", REGISTRY_SKILL_FILE_MAX_BYTES + 1, b""),
        raw_http_body("404 Not Found", b""),
        raw_http_body("503 Service Unavailable", &big_err),
        raw_http_body("404 Not Found", b""),
    ];
    let (base, task) = spawn_raw_http_responses(resps).await;
    let one = vec![entry("blob", "skills/demo/SKILL.md")];
    let e1 = run_gh_entries(&client, one.clone(), &base, &base)
        .await
        .expect_err("big");
    assert!(e1.to_string().contains("Invalid file payload"));
    let e2 = run_gh_entries(&client, one.clone(), &base, &base)
        .await
        .expect_err("err");
    assert!(e2.to_string().contains("...[truncated]"));
    let closed = closed_loopback_base_url().await;
    let e3 = run_gh_entries(&client, one, &base, &closed)
        .await
        .expect_err("net");
    assert!(e3.to_string().contains("GitHub file download failed"));
    task.await.expect("task");
}

#[tokio::test]
async fn lobehub_enforces_manifest_and_error_bounds() {
    let client = loopback_test_client();
    let closed = closed_loopback_base_url().await;
    let net = fetch_lobehub_skill_files(&client, &closed, "x")
        .await
        .expect_err("net");
    assert!(net.to_string().contains("LobeHub request failed"));
    let ok_json = br#"{"meta":{"title":"T","description":"D"},"config":{"systemRole":"R"}}"#;
    let big_err = vec![b'z'; REGISTRY_ERROR_BODY_MAX_BYTES + 8];
    let resps = vec![
        raw_http_body("200 OK", ok_json),
        raw_http_body("502 Bad Gateway", &big_err),
        raw_http_declared_len("200 OK", REGISTRY_MANIFEST_MAX_BYTES + 1, b""),
    ];
    let (base, task) = spawn_raw_http_responses(resps).await;
    let ok = fetch_lobehub_skill_files(&client, &base, "ok")
        .await
        .expect("ok");
    assert_eq!(ok.len(), 1);
    let e1 = fetch_lobehub_skill_files(&client, &base, "err")
        .await
        .expect_err("err");
    assert!(e1.to_string().contains("...[truncated]"));
    let e2 = fetch_lobehub_skill_files(&client, &base, "big")
        .await
        .expect_err("big");
    assert!(e2.to_string().contains("exceeded maximum size"));
    task.await.expect("task");
}

#[tokio::test]
async fn clawhub_enforces_detail_archive_bounds_and_retries() {
    let client = loopback_test_client();
    let closed = closed_loopback_base_url().await;
    assert!(fetch_clawhub_skill_files(&client, &closed, "x", None)
        .await
        .is_err());
    assert!(
        download_clawhub_archive_attempt(&client, &format!("{closed}/d"), "x", "1")
            .await
            .is_err()
    );
    let det = br#"{"latestVersion":{"version":"1.0.0"}}"#;
    let zip_bytes = minimal_skill_zip();
    // 4 KiB error bodies and 2 MiB manifests are well under their caps.
    let gone = vec![b'g'; 4096];
    let mut big_det = det.to_vec();
    big_det.resize(2 << 20, b' ');
    let resps = vec![
        raw_http_body("404 Not Found", &gone),
        raw_http_body("200 OK", br#"{"latestVersion":{"version":" "}}"#),
        raw_http_body("200 OK", &big_det),
        raw_http_body("429 Too Many Requests", b""),
        raw_http_body("200 OK", &zip_bytes),
        raw_http_body("200 OK", det),
        raw_http_declared_len("200 OK", REGISTRY_ARCHIVE_MAX_BYTES + 1, b""),
        raw_http_body("200 OK", det),
        raw_http_body("503 Service Unavailable", b"down"),
        raw_http_body("200 OK", det),
        raw_http_body("429 Too Many Requests", b""),
        raw_http_body("429 Too Many Requests", b""),
        raw_http_body("429 Too Many Requests", b""),
        raw_http_body("429 Too Many Requests", b""),
    ];
    let (base, task) = spawn_raw_http_responses(resps).await;
    let run = |s, v| fetch_clawhub_skill_files_with_retry_delay(&client, &base, s, v, 1);
    let gone_err = run("a", None).await.expect_err("gone").to_string();
    assert!(gone_err.contains(&"g".repeat(4096)), "{gone_err}");
    assert!(run("b", Some(" ")).await.is_err());
    assert_eq!(run("c", None).await.expect("ok").len(), 1);
    assert!(run("d", Some("1.0.0"))
        .await
        .expect_err("big")
        .to_string()
        .contains("exceeded maximum size"));
    assert!(run("e", Some("1.0.0")).await.is_err());
    assert!(run("f", None)
        .await
        .expect_err("rl")
        .to_string()
        .contains("failed after retries"));
    task.await.expect("task");
}

#[tokio::test]
async fn marketplace_and_skills_sh_enforce_bounds_and_selection() {
    let client = loopback_test_client();
    let closed = closed_loopback_base_url().await;
    assert!(
        resolve_claude_marketplace_skill_from_request(client.get(&closed), "a")
            .await
            .is_err()
    );
    assert!(fetch_skills_sh_search_results(&client, &closed, "q", 5)
        .await
        .is_err());
    let mp = br#"{"plugins":[{"name":"Field","skills":[" ","./skills/Robin","/skills/robin-2"]}]}"#;
    let sh = br#"{"skills":[{"id":"o/r/d","skillId":"d","name":"D","source":"o/r"}]}"#;
    let big = REGISTRY_MANIFEST_MAX_BYTES + 1;
    let resps = vec![
        raw_http_body("503 Service Unavailable", b"off"),
        raw_http_declared_len("200 OK", big, b""),
        raw_http_body("200 OK", mp),
        raw_http_body("200 OK", mp),
        raw_http_body("200 OK", mp),
        raw_http_body("200 OK", mp),
        raw_http_body("503 Service Unavailable", b"off"),
        raw_http_declared_len("200 OK", big, b""),
        raw_http_body("200 OK", sh),
    ];
    let (base, task) = spawn_raw_http_responses(resps).await;
    let ask_mp = |q| resolve_claude_marketplace_skill_from_request(client.get(&base), q);
    assert!(ask_mp("r").await.is_err() && ask_mp("r").await.is_err());
    assert_eq!(
        ask_mp("Field/skills/Robin").await.expect("hit").skill_dir,
        "skills/Robin"
    );
    assert!(ask_mp("rob")
        .await
        .expect_err("s")
        .to_string()
        .contains("skills/Robin, skills/robin-2"));
    assert!(ask_mp("zzz")
        .await
        .expect_err("n")
        .to_string()
        .contains("Suggestions: none"));
    // A request found only in the directory part still yields suggestions.
    assert!(ask_mp("skills")
        .await
        .expect_err("dir")
        .to_string()
        .contains("skills/Robin, skills/robin-2"));
    let ask_sh = || fetch_skills_sh_search_results(&client, &base, "q", 5);
    assert!(ask_sh().await.is_err() && ask_sh().await.is_err());
    assert_eq!(ask_sh().await.expect("sh").skills.len(), 1);
    task.await.expect("task");
}

#[test]
fn bootstrap_parser_uses_cached_regex_and_validates_executables() {
    let long = format!("cargo {}", "a".repeat(2100));
    let abs = if cfg!(windows) {
        "C:/opt/pip x"
    } else {
        "/usr/bin/pip x"
    };
    for (cmd, needle) in [
        ("   ", "cannot be empty"),
        (long.as_str(), "too long"),
        ("cargo build && echo x", "forbidden shell"),
        ("cargo \"unterminated", "Unable to parse"),
        ("# comment only", "no executable"),
        (abs, "must be relative"),
        ("unknown-bin --flag", "not in the allowlist"),
    ] {
        let msg = parse_bootstrap_command(cmd).expect_err(cmd).to_string();
        assert!(msg.contains(needle), "{cmd}: {msg}");
    }
    let at_limit = format!("cargo {}", "a".repeat(2042));
    assert_eq!(
        parse_bootstrap_command(&at_limit).expect("2048").display,
        at_limit
    );
    assert_eq!(
        parse_bootstrap_command("scripts/a.sh --y")
            .expect("sh")
            .executable,
        "bash"
    );
    assert_eq!(
        parse_bootstrap_command("scripts/a.py --y")
            .expect("py")
            .executable,
        "python3"
    );
    assert_eq!(
        parse_bootstrap_command("scripts/bin --y")
            .expect("rel")
            .executable,
        "scripts/bin"
    );
    assert_eq!(
        parse_bootstrap_command("cargo --version")
            .expect("bare")
            .executable,
        "cargo"
    );
}

#[tokio::test]
async fn bootstrap_exec_scrubs_env_and_succeeds() {
    let dir = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("j")
        .expect("dir");
    execute_bootstrap_command(dir.path(), &shell_cmd("echo boot_ok", "echo boot_ok"))
        .await
        .expect("ok");
    execute_bootstrap_command(dir.path(), &shell_cmd("true", "exit /b 0"))
        .await
        .expect("silent ok");
    let _lock = crate::test_env_lock::lock_async().await;
    let _guard = crate::test_env_lock::EnvGuard::capture(&[
        "HERMES_TEST_BOOTSTRAP_API_KEY",
        "HERMES_TEST_BOOTSTRAP_KEEP",
    ]);
    std::env::set_var("HERMES_TEST_BOOTSTRAP_API_KEY", "secret-val");
    std::env::set_var("HERMES_TEST_BOOTSTRAP_KEEP", "kept-val");
    let probe = shell_cmd(
        "echo \"K=$HERMES_TEST_BOOTSTRAP_KEEP S=$HERMES_TEST_BOOTSTRAP_API_KEY\" && exit 1",
        "echo K=%HERMES_TEST_BOOTSTRAP_KEEP% S=%HERMES_TEST_BOOTSTRAP_API_KEY% & exit /b 1",
    );
    let err =
        execute_bootstrap_command_with_limits(dir.path(), &probe, Duration::from_secs(10), 4096)
            .await
            .expect_err("probe");
    let text = err.to_string();
    assert!(text.contains("kept-val") && !text.contains("secret-val"));
}

#[tokio::test]
async fn bootstrap_exec_caps_output_reports_failures_and_times_out() {
    let dir = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("j")
        .expect("dir");
    let root = dir.path();
    let both = shell_cmd(
        "echo o; echo e 1>&2; exit 2",
        "echo o & echo e 1>&2 & exit /b 2",
    );
    let m1 = execute_bootstrap_command_with_limits(root, &both, Duration::from_secs(10), 4096)
        .await
        .expect_err("both")
        .to_string();
    assert!(m1.contains("stdout:") && m1.contains("stderr:"));
    let e_only = shell_cmd("echo e 1>&2; exit 2", "echo e 1>&2 & exit /b 2");
    let m2 = execute_bootstrap_command_with_limits(root, &e_only, Duration::from_secs(10), 4096)
        .await
        .expect_err("e")
        .to_string();
    assert!(!m2.contains("stdout:"));
    let big = shell_cmd(
        "printf '012345678901234567890123456789'; exit 1",
        "echo 012345678901234567890123456789 & exit /b 1",
    );
    let m3 = execute_bootstrap_command_with_limits(root, &big, Duration::from_secs(10), 12)
        .await
        .expect_err("trunc")
        .to_string();
    assert!(m3.contains("...[truncated]"));
    let miss = ParsedBootstrapCommand {
        display: "bin/x".into(),
        executable: "bin/x".into(),
        args: vec![],
    };
    let m4 = execute_bootstrap_command_with_limits(root, &miss, Duration::from_secs(5), 64)
        .await
        .expect_err("miss")
        .to_string();
    assert!(m4.contains("Failed to execute"));
    let slow = shell_cmd("sleep 5", "ping -n 6 127.0.0.1 >nul");
    let m5 = execute_bootstrap_command_with_limits(root, &slow, Duration::from_millis(80), 64)
        .await
        .expect_err("to")
        .to_string();
    assert!(m5.contains("timed out after"));
}

#[tokio::test]
async fn bounded_http_reader_accepts_bodies_of_exactly_the_limit() {
    let client = loopback_test_client();
    let resps = vec![
        raw_http_body("200 OK", b"0123456789"),
        chunked_http_response("200 OK", &[b"01234", b"56789"]),
        raw_http_body("500 Internal Server Error", b"eeeeeeee"),
    ];
    let (base, task) = spawn_raw_http_responses(resps).await;
    for label in ["content-length", "chunked"] {
        let r = client.get(&base).send().await.expect(label);
        let body = read_bounded_http_bytes_raw(r, 10).await.expect(label);
        assert_eq!(&body[..], &b"0123456789"[..], "{label}");
    }
    let r = client.get(&base).send().await.expect("error body");
    assert_eq!(read_bounded_http_error_body(r, 8).await, "eeeeeeee");
    task.await.expect("task");
}

#[test]
fn bootstrap_timeout_defaults_to_15_minutes_and_honours_positive_override() {
    assert_eq!(DEFAULT_BOOTSTRAP_COMMAND_TIMEOUT, Duration::from_secs(900));
    for (raw, secs) in [
        (None, 900),
        (Some(""), 900),
        (Some("abc"), 900),
        (Some("0"), 900),
        (Some("-5"), 900),
        (Some(" 1 "), 1),
        (Some("7200"), 7200),
    ] {
        assert_eq!(
            bootstrap_command_timeout_from(raw),
            Duration::from_secs(secs),
            "{raw:?}"
        );
    }
}

#[tokio::test]
async fn bootstrap_exec_uses_the_timeout_override() {
    let dir = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("j")
        .expect("dir");
    let _lock = crate::test_env_lock::lock_async().await;
    let _guard = crate::test_env_lock::EnvGuard::capture(&["HERMES_SKILL_BOOTSTRAP_TIMEOUT_SECS"]);
    std::env::remove_var("HERMES_SKILL_BOOTSTRAP_TIMEOUT_SECS");
    assert_eq!(
        bootstrap_command_timeout(),
        DEFAULT_BOOTSTRAP_COMMAND_TIMEOUT
    );
    std::env::set_var("HERMES_SKILL_BOOTSTRAP_TIMEOUT_SECS", "1");
    assert_eq!(bootstrap_command_timeout(), Duration::from_secs(1));
    let slow = shell_cmd("sleep 2", "ping -n 3 127.0.0.1 >nul");
    let msg = execute_bootstrap_command(dir.path(), &slow)
        .await
        .expect_err("override")
        .to_string();
    assert!(msg.contains("timed out after 1000ms"), "{msg}");
}
