// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

use crate::test_env::lock_env;

struct EnvGuard {
    key: &'static str,
    original: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let original = std::env::var(key).ok();
        unsafe { std::env::set_var(key, value) };
        Self { key, original }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            if let Some(value) = &self.original {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }
}

/// The handler holds its registry weakly, so callers keep the registry.
fn handler_with_temp_home() -> (tempfile::TempDir, ToolRegistry, RawTraceControlHandler) {
    let dir = tempfile::tempdir().expect("temp rtk dir");
    let _guard = lock_env();
    let _env = EnvGuard::set("HERMES_RTK_LOG_DIR", dir.path().to_string_lossy().as_ref());
    let registry = ToolRegistry::new();
    drop(_env);
    drop(_guard);
    let handler = RawTraceControlHandler::new(&registry);
    (dir, registry, handler)
}

#[tokio::test]
async fn status_and_mode_actions_mutate_registry_state() {
    let (_dir, _registry, handler) = handler_with_temp_home();

    let on: Value = serde_json::from_str(&handler.execute(json!({"action":"on"})).await.unwrap())
        .expect("json");
    assert_eq!(on["raw_mode"], true);
    assert_eq!(on["raw_once_pending"], false);

    let once: Value =
        serde_json::from_str(&handler.execute(json!({"action":"once"})).await.unwrap())
            .expect("json");
    assert_eq!(once["raw_once_pending"], true);

    let off: Value = serde_json::from_str(&handler.execute(json!({"action":"off"})).await.unwrap())
        .expect("json");
    assert_eq!(off["raw_mode"], false);
    assert_eq!(off["raw_once_pending"], false);
}

#[tokio::test]
async fn tail_verify_and_export_are_bounded_and_redacted() {
    let (dir, _registry, handler) = handler_with_temp_home();
    std::fs::create_dir_all(dir.path()).expect("mkdir");
    let filtered = dir.path().join("filtered.jsonl");
    std::fs::write(
            &filtered,
            [
                json!({"ts":"t1","tool":"terminal","command":"echo ok","raw_len":2,"filtered_len":2,"output":"ok"}).to_string(),
                json!({"ts":"t2","tool":"terminal","command":"echo token=supersecret123","raw_len":32,"filtered_len":9,"output":"token=supersecret123"}).to_string(),
                "{not-json".to_string(),
            ]
            .join("\n"),
        )
        .expect("write filtered log");

    let tail: Value = serde_json::from_str(
        &handler
            .execute(json!({"action":"tail","stream":"filtered","limit": 2}))
            .await
            .unwrap(),
    )
    .expect("tail json");
    assert_eq!(tail["rows"].as_array().expect("rows").len(), 2);
    assert!(!tail.to_string().contains("supersecret123"));
    assert!(tail.to_string().contains("<redacted>"));

    let verify: Value =
        serde_json::from_str(&handler.execute(json!({"action":"verify"})).await.unwrap())
            .expect("verify json");
    assert_eq!(verify["status"], "fail");
    assert_eq!(verify["filtered"]["entries"], 3);
    assert_eq!(verify["filtered"]["parse_errors"], 1);

    let export: Value = serde_json::from_str(
            &handler
                .execute(json!({"action":"export","stream":"filtered","limit":2,"output_path":"sample.json"}))
                .await
                .unwrap(),
        )
        .expect("export json");
    let output = PathBuf::from(export["output"].as_str().expect("output path"));
    assert!(output.exists());
    assert!(output.starts_with(dir.path()));
    assert_eq!(export["rows"], 1);
}

#[tokio::test]
async fn export_rejects_absolute_paths_outside_rtk_dir() {
    let (_dir, _registry, handler) = handler_with_temp_home();
    // `/tmp/...` is not absolute on Windows, so use the platform's own
    // absolute temp path; the Windows-only forms are tested below.
    let outside = std::env::temp_dir().join("hermes-raw-trace-export.json");
    let err = handler
        .execute(json!({
            "action": "export",
            "output_path": outside.display().to_string()
        }))
        .await
        .expect_err("absolute escape should fail");
    match err {
        ToolError::InvalidParams(message) => {
            assert!(message.contains("RTK log dir"), "{message}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn export_rejects_parent_components() {
    let (dir, _registry, handler) = handler_with_temp_home();
    let inside_escape = dir.path().join("../escape.json");
    for output_path in [
        "../escape.json".to_string(),
        inside_escape.display().to_string(),
    ] {
        let err = handler
            .execute(json!({
                "action": "export",
                "output_path": output_path
            }))
            .await
            .expect_err("parent path should fail");
        match err {
            ToolError::InvalidParams(message) => {
                assert!(message.contains("parent directory"), "{message}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
}

#[cfg(windows)]
#[tokio::test]
async fn export_rejects_windows_rooted_drive_unc_and_verbatim_paths() {
    let (_dir, _registry, handler) = handler_with_temp_home();
    for output_path in [
        r"\hermes-escape\out.json",
        "/hermes-escape/out.json",
        r"Q:hermes-escape\out.json",
        r"Q:\hermes-escape\out.json",
        r"\\hermes-escape.invalid\share\out.json",
        r"\\?\Q:\hermes-escape\out.json",
        r"\\.\Q:\hermes-escape\out.json",
        r"\\?\UNC\hermes-escape.invalid\share\out.json",
    ] {
        let err = handler
            .execute(json!({
                "action": "export",
                "output_path": output_path
            }))
            .await
            .expect_err(output_path);
        assert!(
            matches!(&err, ToolError::InvalidParams(message) if message.contains("output_path")),
            "{output_path}: {err:?}"
        );
    }
}

#[tokio::test]
async fn edge_cases_for_stream_tail_verify_export_truncate_and_env_guard() {
    let (dir, _registry, handler) = handler_with_temp_home();

    assert_eq!(StreamKind::Raw.as_str(), "raw");
    assert!(matches!(
        stream_kind(&json!({"stream": "bogus"})),
        Err(ToolError::InvalidParams(_))
    ));

    // Tail missing log returns empty rows; export missing log succeeds with default path.
    let missing_log = dir.path().join("nope.jsonl");
    assert!(tail_log_rows(&missing_log, 5).unwrap().is_empty());
    let default_export = export_path(dir.path(), &json!({}), StreamKind::Raw).unwrap();
    assert!(default_export.ends_with("raw-tail.json"));
    let abs_under_dir = dir.path().join("exports").join("custom.json");
    assert_eq!(
        export_path(
            dir.path(),
            &json!({"output_path": abs_under_dir.display().to_string()}),
            StreamKind::Filtered,
        )
        .unwrap(),
        abs_under_dir
    );
    assert_eq!(
        export_rows(&missing_log, &default_export, StreamKind::Raw, 5).unwrap(),
        0
    );

    // export_rows create_dir_all failure when parent is a regular file.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, "file").unwrap();
    assert!(export_rows(&missing_log, &blocker.join("out.json"), StreamKind::Raw, 5).is_err());

    // verify_log skips blank lines.
    let log_with_blanks = dir.path().join("filtered.jsonl");
    std::fs::write(&log_with_blanks, "\n{\"a\":1}\n   \n").unwrap();
    let summary = verify_log(&log_with_blanks).unwrap();
    assert_eq!(summary.entries, 1);
    assert_eq!(summary.parse_errors, 0);

    // truncate_chars truncates long strings.
    assert_eq!(truncate_chars("abcdef", 3), "abc...");

    // handler execute with stream=raw default export.
    let out = handler
        .execute(json!({"action": "export", "stream": "raw"}))
        .await
        .unwrap();
    assert!(out.contains("raw-tail.json"));

    // EnvGuard restores an existing value on drop.
    let _lock = lock_env();
    let _outer = EnvGuard::set("HERMES_RTK_TEST_VAR", "first");
    {
        let _inner = EnvGuard::set("HERMES_RTK_TEST_VAR", "second");
        assert_eq!(
            std::env::var("HERMES_RTK_TEST_VAR").as_deref(),
            Ok("second")
        );
    }
    assert_eq!(std::env::var("HERMES_RTK_TEST_VAR").as_deref(), Ok("first"));
}
