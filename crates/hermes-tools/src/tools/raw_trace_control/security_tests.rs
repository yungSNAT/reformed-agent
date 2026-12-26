// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

use crate::test_env::with_env;

#[test]
fn inline_sensitive_arguments_mask_the_entire_value_and_keep_the_next_flag() {
    for value in ["demo", "example phrase", "example,tail", "example=tail", ""] {
        let mut row = json!({"argv": [
            "command", format!("--password={value}"), "--output=public"
        ]});
        redact_json_value(&mut row);
        assert_eq!(row["argv"][1], "--password=<redacted>");
        assert_eq!(row["argv"][2], "--output=public");
    }
}

#[test]
fn redaction_covers_a_separate_flag_value_without_hiding_other_arguments() {
    let mut row = json!({"argv": ["tool", "--password", "fixture", "keep", "--api-key", "another", "--token=synthetic", "path", "password", "heading"]});
    redact_json_value(&mut row);
    let args = row["argv"].as_array().unwrap();
    assert_eq!(args[2], "<redacted>");
    assert_eq!(args[3], "keep");
    assert_eq!(args[5], "<redacted>");
    assert!(!args[6].as_str().unwrap().contains("synthetic"));
    assert_eq!(args[7], "path");
    assert_eq!(args[9], "heading");
}

struct FailingBufReader;

impl std::io::Read for FailingBufReader {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("simulated stream read error"))
    }
}

impl std::io::BufRead for FailingBufReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        Err(std::io::Error::other("simulated stream read error"))
    }

    fn consume(&mut self, _amt: usize) {}
}

fn temp_handler() -> (tempfile::TempDir, ToolRegistry, RawTraceControlHandler) {
    let dir = tempfile::tempdir().expect("temp rtk dir");
    let registry = with_env(
        &[("HERMES_RTK_LOG_DIR", Some(dir.path()))],
        ToolRegistry::new,
    );
    let handler = RawTraceControlHandler::new(&registry);
    (dir, registry, handler)
}

#[tokio::test]
async fn export_recursively_redacts_nested_secrets() {
    let (dir, _registry, handler) = temp_handler();
    let filtered = dir.path().join("filtered.jsonl");
    let rows_in = [
        json!({
            "ts": "t1",
            "output": "api_key=demo_api_value_99887766",
            "nested": {
                "header": "Authorization: Bearer demo_bearer_value_11223344",
                "items": ["password=topsecretpass", 42, true, null]
            }
        })
        .to_string(),
        json!({"ts": "t2", "output": "clean"}).to_string(),
    ];
    tokio::fs::write(&filtered, format!("{}\r\n{}\r\n", rows_in[0], rows_in[1]))
        .await
        .expect("write filtered log");

    let exported: Value = serde_json::from_str(
        &handler
            .execute(json!({
                "action": "export",
                "stream": "filtered",
                "limit": 2,
                "output_path": "redacted.json"
            }))
            .await
            .expect("export"),
    )
    .expect("export response json");
    let out_path = PathBuf::from(exported["output"].as_str().expect("output path"));
    let disk = tokio::fs::read_to_string(&out_path)
        .await
        .expect("read exported file");
    for leaked in [
        "demo_api_value_99887766",
        "demo_bearer_value_11223344",
        "topsecretpass",
    ] {
        assert!(!disk.contains(leaked), "{disk}");
    }
    assert!(disk.contains("api_key=<redacted>"), "{disk}");
    assert!(disk.contains("Bearer=<redacted>"), "{disk}");
    assert!(disk.contains("[REDACTED_PASSWORD]"), "{disk}");
}

#[tokio::test]
async fn export_redacts_env_json_flag_and_key_named_secrets() {
    let (dir, _registry, handler) = temp_handler();
    let sample = "fixture".repeat(3);
    let assignment = format!("aws_secret_access_key={sample}");
    let outputs = [
        "OPENAI_API_KEY=sk-abcdefghijklmnop",
        "export GITHUB_TOKEN=ghp_abcdefghijkl",
        r#"{"api_key": "abcdefghijkl"}"#,
        &assignment,
        "run --token abcdefghijklmn",
        "password=abc+defghijklm",
    ];
    let mut rows: Vec<String> = outputs
        .iter()
        .map(|output| json!({"tool": "terminal", "output": output}).to_string())
        .collect();
    rows.push(
        json!({"tool": "terminal", "params": {"api_key": 12345678, "access_token": "plainvalue123"}})
            .to_string(),
    );
    tokio::fs::write(dir.path().join("raw.jsonl"), rows.join("\n"))
        .await
        .expect("write raw log");

    let exported: Value = serde_json::from_str(
        &handler
            .execute(json!({"action": "export", "stream": "raw", "limit": 10}))
            .await
            .expect("export"),
    )
    .expect("export response json");
    assert_eq!(exported["rows"], 7);
    let disk = tokio::fs::read_to_string(exported["output"].as_str().expect("output path"))
        .await
        .expect("read exported file");
    for leaked in [
        "sk-abcdefghijklmnop",
        "abcdefghijkl",
        sample.as_str(),
        "abc+defghijklm",
        "12345678",
        "plainvalue123",
    ] {
        assert!(!disk.contains(leaked), "{leaked} leaked: {disk}");
    }
    assert!(disk.contains("terminal"), "{disk}");
}

#[test]
fn streaming_log_reader_skips_over_long_lines_and_enforces_utf8_and_io_bounds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sample = dir.path().join("bounded.jsonl");
    let collect = |input: &[u8]| {
        let mut lines = Vec::new();
        let bytes = io::for_each_log_line_from_reader(
            std::io::BufReader::new(input),
            &sample,
            10,
            |line| lines.push(line.map(str::to_owned)),
        )
        .expect("read lines");
        (lines, bytes)
    };
    // Exactly at the cap (newline included) is kept.
    assert_eq!(
        collect(b"123456789\n".as_slice()),
        (vec![Some("123456789".to_owned())], 10)
    );
    // One byte over, and a line far over the cap, are skipped whole.
    assert_eq!(
        collect(b"1234567890\nok\n123456789012345\nend".as_slice()),
        (
            vec![None, Some("ok".to_owned()), None, Some("end".to_owned())],
            33
        )
    );

    let utf8_err = io::for_each_log_line_from_reader(
        std::io::BufReader::new([0xffu8, 0xfeu8, b'\n'].as_slice()),
        &sample,
        16,
        |_| {},
    )
    .expect_err("invalid utf8 must fail");
    assert!(utf8_err.to_string().contains("invalid UTF-8"));

    let io_err = io::for_each_log_line_from_reader(FailingBufReader, &sample, 16, |_| {})
        .expect_err("reader error must propagate");
    assert!(io_err.to_string().contains("simulated stream read error"));
}

#[test]
fn tail_and_verify_skip_an_over_long_line_and_strip_crlf() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("raw.jsonl");
    let mut body = format!("{{\"output\":\"{}\"}}\n", "x".repeat(1024 * 1024));
    body.push_str("{\"ts\":\"t1\"}\r\n{\"ts\":\"t2\"}\r\nnot-json\r\n");
    std::fs::write(&log, body).expect("write log");

    let rows = tail_log_rows(&log, 5).expect("tail survives an over-long line");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["ts"], "t1");
    assert_eq!(rows[1]["ts"], "t2");
    assert_eq!(rows[2]["preview"], "not-json");
    assert_eq!(
        rows[2]["reverse_index"], 0,
        "the last row is 0 from the end"
    );

    let summary = verify_log(&log).expect("verify survives an over-long line");
    assert_eq!(summary.entries, 4);
    assert_eq!(summary.parse_errors, 2);
}

#[test]
fn export_path_and_output_prep_reject_dot_non_dir_base_and_dir_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dot_err = export_path(dir.path(), &json!({"output_path": "."}), StreamKind::Raw)
        .expect_err("dot output_path must fail");
    assert!(matches!(dot_err, ToolError::InvalidParams(_)));

    let fresh_base = dir.path().join("fresh-log-dir");
    let created = export_path(&fresh_base, &json!({}), StreamKind::Raw).expect("fresh base");
    assert!(created.starts_with(&fresh_base));

    let file_base = dir.path().join("file-base");
    std::fs::write(&file_base, "not a dir").expect("write file base");
    assert!(export_path(&file_base, &json!({}), StreamKind::Raw).is_err());
    assert!(export_path(&file_base.join("child"), &json!({}), StreamKind::Raw).is_err());

    let dir_target = dir.path().join("exports");
    std::fs::create_dir_all(&dir_target).expect("mkdir target");
    let err =
        prepare_export_output_path(&dir_target).expect_err("directory export target must fail");
    assert!(err.to_string().contains("non-regular export target"));

    let bad_utf8_log = dir.path().join("corrupt.jsonl");
    std::fs::write(&bad_utf8_log, [0xffu8, 0xfeu8, b'\n']).expect("write corrupt log");
    let read_err = tail_log_rows(&bad_utf8_log, 5).expect_err("invalid utf8 log must fail");
    assert!(read_err.to_string().contains("invalid UTF-8"), "{read_err}");

    let base_self = export_path(
        dir.path(),
        &json!({"output_path": dir.path().display().to_string()}),
        StreamKind::Raw,
    )
    .expect_err("export path equal to base dir must fail confinement");
    assert!(base_self.to_string().contains("confined"), "{base_self}");
}

#[cfg(windows)]
#[test]
fn export_refuses_windows_junction_directory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("outside");
    let link_exports = dir.path().join("exports");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link_exports)
        .arg(outside.path())
        .status()
        .expect("mklink");
    assert!(status.success(), "mklink /J failed: {status}");
    let path_err = export_path(
        dir.path(),
        &json!({"output_path": "victim.json"}),
        StreamKind::Raw,
    )
    .expect_err("junction exports dir must fail confinement");
    assert!(path_err.to_string().contains("confined"), "{path_err}");
    let prep_err = prepare_export_output_path(&link_exports.join("victim.json"))
        .expect_err("junction parent must fail output prep");
    assert!(prep_err.to_string().contains("symlinked directory"));
    let _ = std::fs::remove_dir(&link_exports);
}

#[cfg(unix)]
#[test]
fn export_refuses_symlinks_and_writes_owner_only_permissions() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("outside");
    let victim = outside.path().join("victim.json");
    std::fs::write(&victim, "untouched").expect("write victim");

    let link_exports = dir.path().join("exports");
    symlink(outside.path(), &link_exports).expect("symlink exports");
    let rel = json!({"output_path": "victim.json"});
    assert!(export_path(dir.path(), &rel, StreamKind::Raw).is_err());
    assert!(export_path(dir.path(), &json!({}), StreamKind::Raw).is_err());
    assert!(prepare_export_output_path(&link_exports.join("victim.json")).is_err());
    std::fs::remove_file(&link_exports).expect("remove symlink");

    std::fs::create_dir_all(&link_exports).expect("mkdir exports");
    let leaf_link = link_exports.join("leaf.json");
    symlink(&victim, &leaf_link).expect("symlink leaf");
    let leaf = json!({"output_path": "leaf.json"});
    assert!(export_path(dir.path(), &leaf, StreamKind::Raw).is_err());
    assert!(prepare_export_output_path(&leaf_link).is_err());

    let ok = json!({"output_path": "ok.json"});
    let safe_out = export_path(dir.path(), &ok, StreamKind::Raw).expect("safe path");
    export_rows(
        &dir.path().join("missing.jsonl"),
        &safe_out,
        StreamKind::Raw,
        5,
    )
    .expect("write export");
    let mode = std::fs::metadata(&safe_out)
        .expect("stat")
        .permissions()
        .mode();
    assert_eq!(mode & 0o700, 0o600);
    assert_eq!(mode & 0o077, 0);
    assert_eq!(
        std::fs::read_to_string(&victim).expect("victim"),
        "untouched"
    );
}

#[cfg(unix)]
#[test]
fn export_follows_a_symlinked_log_dir_and_stays_inside_it() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().expect("tempdir");
    let real = dir.path().join("real-logs");
    std::fs::create_dir_all(&real).expect("mkdir real");
    let linked = dir.path().join("linked-logs");
    symlink(&real, &linked).expect("symlink log dir");

    let out = export_path(&linked, &json!({"output_path": "ok.json"}), StreamKind::Raw)
        .expect("linked log dir is accepted");
    export_rows(&linked.join("raw.jsonl"), &out, StreamKind::Raw, 5).expect("write export");
    assert!(real.join("exports").join("ok.json").is_file());
}

#[cfg(unix)]
#[test]
fn export_rows_propagates_write_error_in_readonly_dir() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let ro_dir = dir.path().join("readonly");
    std::fs::create_dir_all(&ro_dir).expect("mkdir ro");
    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o500)).expect("ro");
    assert!(export_rows(
        &dir.path().join("missing.jsonl"),
        &ro_dir.join("out.json"),
        StreamKind::Raw,
        5,
    )
    .is_err());
    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o700)).expect("rw");
}
