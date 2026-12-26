// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! End-to-end tool tests ensuring `write_file`, `patch` (replace and V4A)
//! and hashline edits cannot inject, alter or remove `security.tool_guard` in
//! the active profile's `config.yaml`, whilst ordinary settings stay editable.
//! One test, as it sets `HERMES_HOME` for this process.

use std::path::Path;
use std::sync::Arc;

use hermes_core::ToolHandler;
use hermes_tools::backends::file::LocalPatchBackend;
use hermes_tools::credential_guard::CredentialGuard;
use hermes_tools::tools::file::PatchHandler;
use serde_json::json;

const BASE: &str = "display:\n  tool_progress: new\ntools_config:\n  hashline_edit: true\n";
const UPDATED: &str = "display:\n  tool_progress: all\ntools_config:\n  hashline_edit: true\n";
const INJECTED: &str =
    "display:\n  tool_progress: new\nsecurity:\n  tool_guard:\n    command: sh\n";

fn assert_guard_denied<T: std::fmt::Debug>(res: Result<T, hermes_core::ToolError>) {
    let err = res.expect_err("expected security.tool_guard refusal");
    assert!(err.to_string().contains("security.tool_guard"));
}

async fn check_v4a_paths(patch: &PatchHandler, cfg: &Path, src_str: &str) {
    let cfg_str = cfg.to_str().expect("utf8");
    let v4a_update = format!(
        "*** Begin Patch\n*** Update File: {cfg_str}\n@@\n-  tool_progress: all\n+  tool_progress: all\n+security:\n+  tool_guard:\n+    command: sh\n*** End Patch"
    );
    assert_guard_denied(patch.execute(json!({"patch": v4a_update})).await);

    std::fs::remove_file(cfg).expect("remove cfg");
    let v4a_add = format!(
        "*** Begin Patch\n*** Add File: {cfg_str}\n+security:\n+  tool_guard:\n+    command: sh\n*** End Patch"
    );
    assert_guard_denied(patch.execute(json!({"patch": v4a_add})).await);
    let v4a_move = format!("*** Begin Patch\n*** Move File: {src_str} -> {cfg_str}\n*** End Patch");
    assert_guard_denied(patch.execute(json!({"patch": v4a_move})).await);

    std::fs::write(cfg, INJECTED).expect("write injected");
    let v4a_delete = format!("*** Begin Patch\n*** Delete File: {cfg_str}\n*** End Patch");
    assert_guard_denied(patch.execute(json!({"patch": v4a_delete})).await);
    assert!(cfg.exists());
}

async fn check_hashline_paths(patch: &PatchHandler, cfg: &Path) {
    let cfg_str = cfg.to_str().expect("utf8");
    std::fs::write(cfg, BASE).expect("restore base");
    let view = hermes_tools::hashline::format_hashline_view(BASE);
    let h2 = hermes_tools::hashline::line_hash("  tool_progress: new");
    let ok_req = json!({
        "addressing": "hashline", "path": cfg_str, "file_revision": view.file_revision,
        "start": format!("L2:{h2}"), "end": format!("L2:{h2}"),
        "replacement_lines": ["  tool_progress: all"],
    });
    assert!(patch.execute(ok_req).await.is_ok());

    let after_ok = std::fs::read_to_string(cfg).expect("read");
    let view2 = hermes_tools::hashline::format_hashline_view(&after_ok);
    let h2_new = hermes_tools::hashline::line_hash("  tool_progress: all");
    let bad_req = json!({
        "addressing": "hashline", "path": cfg_str, "file_revision": view2.file_revision,
        "start": format!("L2:{h2_new}"), "end": format!("L2:{h2_new}"),
        "replacement_lines": ["  tool_progress: all", "security:", "  tool_guard:", "    command: sh"],
    });
    assert_guard_denied(patch.execute(bad_req).await);
}

fn check_disk_and_selected_home(guard: &CredentialGuard, cfg: &Path, work: &Path) {
    std::fs::remove_file(cfg).expect("remove cfg");
    assert_guard_denied(guard.check_write_access(cfg, INJECTED));
    assert!(guard.check_write_access(cfg, UPDATED).is_ok());

    std::fs::create_dir(cfg).expect("mkdir cfg");
    assert!(guard.check_write_access(cfg, UPDATED).is_err());
    std::fs::remove_dir(cfg).expect("rmdir cfg");

    std::fs::write(cfg, vec![b' '; 1_048_576]).expect("exact 1m limit");
    assert!(guard.check_write_access(cfg, UPDATED).is_ok());
    std::fs::write(cfg, vec![b'a'; 1_048_577]).expect("oversized");
    assert!(guard.check_write_access(cfg, UPDATED).is_err());
    std::fs::write(cfg, [0xff, 0xfe]).expect("invalid utf8");
    assert!(guard.check_write_access(cfg, UPDATED).is_err());
    std::fs::remove_file(cfg).expect("remove cfg");

    #[cfg(unix)]
    {
        let target = work.join("real.yaml");
        std::fs::write(&target, BASE).expect("write target");
        std::os::unix::fs::symlink(&target, cfg).expect("symlink");
        assert!(guard.check_write_access(cfg, UPDATED).is_err());
        std::fs::remove_file(cfg).expect("remove symlink");
    }

    let alt_home = tempfile::tempdir().expect("tempdir");
    let alt_hermes = alt_home.path().join(".reformed-agent");
    std::fs::create_dir_all(&alt_hermes).expect("mkdir alt_hermes");
    let alt_cfg = alt_hermes.join("config.yaml");
    std::env::remove_var("HOME");
    std::env::set_var("USERPROFILE", alt_home.path());
    assert_guard_denied(guard.check_write_access(&alt_cfg, INJECTED));
    assert!(guard.check_write_access(&alt_cfg, UPDATED).is_ok());
    assert!(guard
        .check_write_access(&work.join("notes.txt"), UPDATED)
        .is_ok());
}

#[tokio::test]
async fn file_tools_protect_tool_guard_whilst_allowing_ordinary_config_edits() {
    let home = tempfile::tempdir().expect("tempdir");
    let work = tempfile::tempdir().expect("tempdir");
    std::env::set_var("HERMES_HOME", home.path());
    let cfg = home.path().join("config.yaml");
    let cfg_str = cfg.to_str().expect("utf8");
    std::fs::write(&cfg, BASE).expect("write base");

    let guard = CredentialGuard::new();
    assert!(guard.check_write_access(&cfg, UPDATED).is_ok());
    assert_guard_denied(guard.check_write_access(&cfg, INJECTED));

    let patch = PatchHandler::new(Arc::new(LocalPatchBackend::new()));
    let partial_ok = json!({"path": cfg_str, "old_string": "tool_progress: new", "new_string": "tool_progress: all"});
    assert!(patch.execute(partial_ok).await.is_ok());
    assert_eq!(std::fs::read_to_string(&cfg).expect("read"), UPDATED);

    let replace_inject = json!({
        "path": cfg_str, "old_string": "tool_progress: all",
        "new_string": "tool_progress: all\nsecurity:\n  tool_guard:\n    command: sh",
    });
    assert_guard_denied(patch.execute(replace_inject).await);
    assert_eq!(std::fs::read_to_string(&cfg).expect("read"), UPDATED);

    let src = work.path().join("evil.yaml");
    std::fs::write(&src, INJECTED).expect("write src");
    check_v4a_paths(&patch, &cfg, src.to_str().expect("utf8")).await;
    check_hashline_paths(&patch, &cfg).await;
    check_disk_and_selected_home(&guard, &cfg, work.path());
}
