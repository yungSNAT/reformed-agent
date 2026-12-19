use super::*;

fn workspace_with_outside_hint(content: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("workspace");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::create_dir_all(&outside).expect("create outside");
    std::fs::write(outside.join("AGENTS.md"), content).expect("write outside hint");
    (tmp, workspace, outside)
}

#[test]
fn refuses_hint_file_outside_working_dir() {
    let (_tmp, workspace, outside) = workspace_with_outside_hint("OUTSIDE_HINT_DATA");
    let mut tracker = SubdirectoryHintTracker::new(&workspace);
    let args = serde_json::json!({"path": outside.join("file.rs")});
    assert!(
        tracker.check_tool_call("read_file", &args).is_none(),
        "hints outside working_dir must be refused"
    );
}

#[test]
fn refuses_non_regular_hint_entry() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let subdir = tmp.path().join("sub");
    std::fs::create_dir_all(subdir.join("AGENTS.md")).expect("create dir named AGENTS.md");

    let mut tracker = SubdirectoryHintTracker::new(tmp.path());
    let args = serde_json::json!({"path": "sub/main.rs"});
    assert!(
        tracker.check_tool_call("read_file", &args).is_none(),
        "non-regular AGENTS.md directory must be refused"
    );
}

#[test]
fn missing_working_dir_returns_no_hints() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let existing = tmp.path().join("existing");
    std::fs::create_dir_all(&existing).expect("create existing");
    std::fs::write(existing.join("AGENTS.md"), "hint text").expect("write hint");

    let mut tracker = SubdirectoryHintTracker::new(&tmp.path().join("missing"));
    let args = serde_json::json!({"path": existing.join("main.rs")});
    assert!(tracker.check_tool_call("read_file", &args).is_none());
}

#[test]
fn caps_oversized_hint_file_and_handles_split_utf8_boundary() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let ascii_dir = tmp.path().join("ascii_big");
    std::fs::create_dir_all(&ascii_dir).expect("create ascii_big");
    std::fs::write(
        ascii_dir.join("AGENTS.md"),
        "x".repeat(MAX_HINT_FILE_BYTES + 4_096),
    )
    .expect("write oversized ascii hint");

    let utf8_dir = tmp.path().join("utf8_split");
    std::fs::create_dir_all(&utf8_dir).expect("create utf8_split");
    let mut split_bytes = "a".repeat(MAX_HINT_FILE_BYTES - 1);
    split_bytes.push('庭');
    std::fs::write(utf8_dir.join("AGENTS.md"), split_bytes).expect("write split utf8 hint");

    let mut tracker = SubdirectoryHintTracker::new(tmp.path());

    let ascii_out = tracker
        .check_tool_call(
            "read_file",
            &serde_json::json!({"path": "ascii_big/lib.rs"}),
        )
        .expect("oversized ascii hint should load capped");
    assert!(ascii_out.contains("[...truncated AGENTS.md:"));
    assert!(ascii_out.len() < MAX_HINT_CHARS + 256);

    let utf8_out = tracker
        .check_tool_call(
            "read_file",
            &serde_json::json!({"path": "utf8_split/lib.rs"}),
        )
        .expect("utf8 boundary split hint should decode valid prefix");
    assert!(utf8_out.contains("[...truncated AGENTS.md:"));
}

#[cfg(unix)]
#[test]
fn refuses_symlink_hint_escaping_working_dir() {
    let (_tmp, workspace, outside) = workspace_with_outside_hint("OUTSIDE_DIR_HINT");
    let subdir = workspace.join("sub");
    std::fs::create_dir_all(&subdir).expect("create subdir");
    let outside_file = outside.join("sensitive.env");
    std::fs::write(&outside_file, "HOST_ENV_DATA").expect("write outside env");

    std::os::unix::fs::symlink(&outside_file, subdir.join("AGENTS.md")).expect("symlink AGENTS.md");
    std::os::unix::fs::symlink(&outside, workspace.join("linked_dir")).expect("symlink dir");

    let mut tracker = SubdirectoryHintTracker::new(&workspace);
    let file_args = serde_json::json!({"path": "sub/main.rs"});
    assert!(
        tracker.check_tool_call("read_file", &file_args).is_none(),
        "symlinked AGENTS.md must not disclose target file"
    );

    let dir_args = serde_json::json!({"path": "linked_dir/main.rs"});
    assert!(
        tracker.check_tool_call("read_file", &dir_args).is_none(),
        "symlinked directory escaping working_dir must be refused"
    );
}

#[cfg(windows)]
#[test]
fn refuses_junction_escaping_working_dir_on_windows() {
    let (_tmp, workspace, outside) = workspace_with_outside_hint("OUTSIDE_JUNCTION_HINT");
    let link = workspace.join("linked_dir");
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&outside)
        .output()
        .expect("run mklink /J");
    assert!(output.status.success(), "mklink /J failed: {output:?}");

    let mut tracker = SubdirectoryHintTracker::new(&workspace);
    let args = serde_json::json!({"path": "linked_dir/main.rs"});
    assert!(
        tracker.check_tool_call("read_file", &args).is_none(),
        "junction escaping working_dir must be refused"
    );
}
