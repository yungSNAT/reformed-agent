// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#![cfg(feature = "chronovm")]

mod chronovm_edge_support;

use std::time::Duration;

#[cfg(unix)]
use chronovm_edge_support::spawn_sh_fixture;
use chronovm_edge_support::{
    assert_exec_request, backend, respond, respond_chunked, respond_with_delay,
};
use hermes_config::{TerminalBackendType, TerminalConfig};
use hermes_core::{AgentError, TerminalBackend};
use hermes_environments::chronovm::ChronoVmBackend;
use hermes_environments::BackendManager;
use tokio::net::TcpListener;

#[tokio::test]
async fn executes_nested_daemon_exit_codes_and_forwards_workdir() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = backend(&listener, 1024);

    let server = tokio::spawn(async move {
        let r1 = respond(
            &listener,
            "200 OK",
            r#"{"daemon":{"exit_code":0,"clean_stdout":"nested-zero\n","stderr":""}}"#,
        )
        .await;
        let r2 = respond(
            &listener,
            "200 OK",
            r#"{"daemon":{"exit_code":7,"clean_stdout":"nested-nonzero","stderr":"err"}}"#,
        )
        .await;
        [r1, r2]
    });

    let o1 = backend
        .execute_command("echo nested", Some(9), Some("/workspace"), false, false)
        .await
        .unwrap();
    assert_eq!((o1.exit_code, o1.stdout.as_str()), (0, "nested-zero\n"));

    let o2 = backend
        .execute_command("exit 7", None, None, false, false)
        .await
        .unwrap();
    assert_eq!(
        (o2.exit_code, o2.stdout.as_str(), o2.stderr.as_str()),
        (7, "nested-nonzero", "err")
    );

    let [r1, r2] = server.await.unwrap();
    let first_body = assert_exec_request(&r1);
    assert_eq!(first_body["timeout_secs"], 9);
    assert_eq!(
        first_body["command"],
        "cd /workspace || exit $?\necho nested"
    );
    assert_exec_request(&r2);
}

#[tokio::test]
async fn executes_flat_exit_codes_and_redacts_secret_from_command() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = backend(&listener, 1024);

    let server = tokio::spawn(async move {
        let r1 = respond(
            &listener,
            "200 OK",
            r#"{"exit_code":0,"stdout":"flat-zero\n","stderr":""}"#,
        )
        .await;
        let r2 = respond(
            &listener,
            "200 OK",
            r#"{"exit_code":42,"stdout":"flat-nonzero","stderr":"boom"}"#,
        )
        .await;
        [r1, r2]
    });

    let o1 = backend
        .execute_command("echo flat", None, None, false, false)
        .await
        .unwrap();
    assert_eq!((o1.exit_code, o1.stdout.as_str()), (0, "flat-zero\n"));

    let o2 = backend
        .execute_command("exit 42", None, None, false, false)
        .await
        .unwrap();
    assert_eq!(
        (o2.exit_code, o2.stdout.as_str(), o2.stderr.as_str()),
        (42, "flat-nonzero", "boom")
    );

    for req in server.await.unwrap() {
        assert_exec_request(&req);
    }
}

#[tokio::test]
async fn rejects_exec_responses_missing_exit_code() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = backend(&listener, 1024);

    let server = tokio::spawn(async move {
        let _ = respond(&listener, "200 OK", r#"{}"#).await;
        let _ = respond(&listener, "200 OK", r#"{"daemon":{}}"#).await;
    });

    for cmd in ["echo empty", "echo empty-daemon"] {
        let err = backend
            .execute_command(cmd, None, None, false, false)
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::Io(_)), "{err:?}");
        assert!(err.to_string().contains("exit_code"));
    }

    server.await.unwrap();
}

#[tokio::test]
async fn enforces_output_limits_and_accepts_heavily_escaped_output() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = backend(&listener, 10);

    let server = tokio::spawn(async move {
        let _ = respond(
            &listener,
            "200 OK",
            r#"{"daemon":{"exit_code":2,"clean_stdout":"abcdefg😀xyz","stderr":"123456789"}}"#,
        )
        .await;
        let escaped = format!(
            r#"{{"daemon":{{"exit_code":0,"clean_stdout":"{}","stderr":""}}}}"#,
            r"\u0000".repeat(10)
        );
        let _ = respond(&listener, "200 OK", &escaped).await;
    });

    let output = backend
        .execute_command("noisy", None, None, false, false)
        .await
        .unwrap();
    assert_eq!(
        (
            output.exit_code,
            output.stdout.as_str(),
            output.stderr.as_str()
        ),
        (2, "abcdefg", "123")
    );
    assert!(output.stdout.len() + output.stderr.len() <= 10);

    let esc_out = backend
        .execute_command("nuls", None, None, false, false)
        .await
        .unwrap();
    assert_eq!((esc_out.exit_code, esc_out.stdout.len()), (0, 10));

    server.await.unwrap();
}

#[tokio::test]
async fn rejects_oversized_content_length_and_chunked_http_responses() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = backend(&listener, 10);

    let server = tokio::spawn(async move {
        let huge = format!(
            r#"{{"daemon":{{"exit_code":0,"clean_stdout":"{}","stderr":""}}}}"#,
            "x".repeat(40 * 1024)
        );
        let _ = respond(&listener, "200 OK", &huge).await;
        let big_chunk = "y".repeat(12 * 1024);
        let _ = respond_chunked(
            &listener,
            "200 OK",
            &[
                r#"{"daemon":{"exit_code":0,"clean_stdout":""#,
                &big_chunk,
                &big_chunk,
                r#""}}"#,
            ],
        )
        .await;
    });

    for cmd in ["huge-len", "huge-stream"] {
        let err = backend
            .execute_command(cmd, None, None, false, false)
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::Io(_)), "{err:?}");
        assert!(err.to_string().contains("limit"));
    }

    server.await.unwrap();
}

#[tokio::test]
async fn maps_http_408_504_and_client_deadline_to_timeout_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = backend(&listener, 1024);

    let server = tokio::spawn(async move {
        let _ = respond(&listener, "408 Request Timeout", r#"{"error":"timeout"}"#).await;
        let _ = respond(&listener, "504 Gateway Timeout", r#"{"error":"gateway"}"#).await;
        let _ = respond_with_delay(
            &listener,
            "200 OK",
            r#"{"daemon":{"exit_code":0,"clean_stdout":"late","stderr":""}}"#,
            Duration::from_secs(2),
        )
        .await;
    });

    for timeout_secs in [5, 5, 1] {
        let err = backend
            .execute_command("sleep 10", Some(timeout_secs), None, false, false)
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::Timeout(_)), "{err:?}");
    }

    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn paged_read_selects_in_sandbox_and_ignores_outside_invalid_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let large_path = dir.path().join("large_mixed.bin");
    let mut raw = Vec::new();
    raw.extend_from_slice(b"\xff\xfe bad-prefix-line\n");
    for i in 1..400 {
        raw.extend_from_slice(
            format!("padding-line-{i:04}-0123456789abcdef0123456789abcdef\n").as_bytes(),
        );
    }
    raw.extend_from_slice(b"target-line-alpha\r\n\r\ntarget-line-beta\n");
    raw.extend_from_slice(b"\xff\xfe bad-suffix-line\n");
    for i in 0..400 {
        raw.extend_from_slice(
            format!("trailing-line-{i:04}-0123456789abcdef0123456789abcdef\n").as_bytes(),
        );
    }
    tokio::fs::write(&large_path, &raw).await.unwrap();
    assert!(raw.len() > 40 * 1024);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = backend(&listener, 1024);
    let server = spawn_sh_fixture(listener, dir.path().to_path_buf(), 2);

    let page = backend
        .read_file(large_path.to_str().unwrap(), Some(400), Some(3))
        .await
        .unwrap();
    assert_eq!(page, "target-line-alpha\n\ntarget-line-beta");

    let bad_utf8 = backend
        .read_file(large_path.to_str().unwrap(), Some(0), Some(1))
        .await
        .unwrap_err();
    assert!(matches!(bad_utf8, AgentError::Io(_)));
    assert!(bad_utf8.to_string().contains("UTF-8"));

    let sizes = server.await.unwrap();
    assert!(
        sizes[0] < 512,
        "expected small page transfer, got {} bytes",
        sizes[0]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn unpaged_and_zero_limit_reads_preserve_text_and_failures() {
    let dir = tempfile::tempdir().unwrap();
    let exact_path = dir.path().join("exact.txt");
    tokio::fs::write(&exact_path, "first\r\nsecond\n")
        .await
        .unwrap();
    let missing_path = dir.path().join("does-not-exist.txt");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = backend(&listener, 1024);
    let server = spawn_sh_fixture(listener, dir.path().to_path_buf(), 4);

    let exact = backend
        .read_file(exact_path.to_str().unwrap(), None, None)
        .await
        .unwrap();
    assert_eq!(exact, "first\r\nsecond\n");

    let zero = backend
        .read_file(exact_path.to_str().unwrap(), Some(0), Some(0))
        .await
        .unwrap();
    assert!(zero.is_empty());

    assert!(matches!(
        backend
            .read_file(missing_path.to_str().unwrap(), Some(0), Some(0))
            .await,
        Err(AgentError::Io(_))
    ));
    assert!(matches!(
        backend
            .read_file(missing_path.to_str().unwrap(), Some(0), Some(2))
            .await,
        Err(AgentError::Io(_))
    ));

    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn writes_nested_and_relative_files_and_checks_existence() {
    let dir = tempfile::tempdir().unwrap();
    let out_path = dir.path().join("sub").join("written.txt");
    let missing_path = dir.path().join("does-not-exist.txt");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = backend(&listener, 1024);
    let server = spawn_sh_fixture(listener, dir.path().to_path_buf(), 4);

    backend
        .write_file(out_path.to_str().unwrap(), "hello 'world'\n")
        .await
        .unwrap();
    assert_eq!(
        tokio::fs::read_to_string(&out_path).await.unwrap(),
        "hello 'world'\n"
    );
    assert!(backend
        .file_exists(out_path.to_str().unwrap())
        .await
        .unwrap());
    assert!(!backend
        .file_exists(missing_path.to_str().unwrap())
        .await
        .unwrap());

    backend
        .write_file("notes.txt", "relative-ok\n")
        .await
        .unwrap();
    assert_eq!(
        tokio::fs::read_to_string(dir.path().join("notes.txt"))
            .await
            .unwrap(),
        "relative-ok\n"
    );

    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn failed_write_preserves_original_bytes_and_failed_cd_aborts() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let ro_dir = dir.path().join("readonly");
    tokio::fs::create_dir(&ro_dir).await.unwrap();
    let protected_path = ro_dir.join("keep.txt");
    tokio::fs::write(&protected_path, "original-bytes")
        .await
        .unwrap();
    tokio::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555))
        .await
        .unwrap();

    let missing_dir = dir.path().join("no-such-workdir");
    let touched_marker = dir.path().join("should-not-exist");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = backend(&listener, 1024);
    let server = spawn_sh_fixture(listener, dir.path().to_path_buf(), 2);

    let fail_write = backend
        .write_file(protected_path.to_str().unwrap(), "corrupted")
        .await
        .unwrap_err();
    assert!(matches!(fail_write, AgentError::Io(_)));
    assert_eq!(
        tokio::fs::read_to_string(&protected_path).await.unwrap(),
        "original-bytes"
    );

    let bad_cd = backend
        .execute_command(
            &format!("echo ready; touch {}", touched_marker.display()),
            None,
            Some(missing_dir.to_str().unwrap()),
            false,
            false,
        )
        .await
        .unwrap();
    assert_ne!(bad_cd.exit_code, 0);
    assert!(
        !tokio::fs::try_exists(&touched_marker).await.unwrap(),
        "command ran after failed cd"
    );

    server.await.unwrap();
    let _ = tokio::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755)).await;
}

#[tokio::test]
async fn rejects_unsupported_background_pty_and_bad_config_without_local_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = backend(&listener, 1024);

    let bg_err = backend
        .execute_command("echo hi", None, None, true, false)
        .await
        .unwrap_err();
    assert!(matches!(bg_err, AgentError::Config(_)) && bg_err.to_string().contains("background"));

    let pty_err = backend
        .execute_command("echo hi", None, None, false, true)
        .await
        .unwrap_err();
    assert!(matches!(pty_err, AgentError::Config(_)) && pty_err.to_string().contains("pty"));

    let no_id = ChronoVmBackend::new(
        Some("http://127.0.0.1:1".into()),
        Some("cvm_super_secret_token".into()),
        Some(String::new()),
        10,
        1024,
    );
    let id_err = no_id
        .execute_command("echo hi", None, None, false, false)
        .await
        .unwrap_err();
    assert!(
        matches!(id_err, AgentError::Config(_))
            && id_err.to_string().contains("CHRONOVM_SANDBOX_ID")
    );
    assert!(!id_err.to_string().contains("cvm_super_secret_token"));

    let bad = ChronoVmBackend::new(
        Some("http://example.com".into()),
        Some("cvm_super_secret_token".into()),
        Some("sbx-1".into()),
        10,
        1024,
    );
    assert!(!format!("{bad:?}").contains("cvm_super_secret_token"));
    let url_err = bad
        .execute_command("echo hi", None, None, false, false)
        .await
        .unwrap_err();
    assert!(
        matches!(url_err, AgentError::Config(_))
            && !url_err.to_string().contains("cvm_super_secret_token")
    );

    let manager = BackendManager::new(TerminalConfig {
        backend: TerminalBackendType::ChronoVm,
        ..TerminalConfig::default()
    });
    assert_eq!(manager.backend_type(), TerminalBackendType::ChronoVm);
}
