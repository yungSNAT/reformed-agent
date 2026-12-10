//! Integration tests for PR M3: traceable memory provenance, personal vs project scope
//! separation, workspace containment, optimistic revisions and concurrent locked updates.

use std::sync::Arc;

use hermes_core::ToolHandler;
use hermes_tools::{
    FileMemoryBackend, MemoryContext, MemoryHandler, WorkspaceBinding, PROVENANCE_HMAC_VERSION,
};
use serde_json::{json, Value};

fn runtime_ctx(session_id: &str, turn: u64, excerpt: &str) -> MemoryContext {
    MemoryContext {
        session_id: session_id.to_owned(),
        turn_index: turn,
        workspace_id: None,
        recorded_at_unix_ms: 1_796_940_000_000,
        source_excerpt: Some(excerpt.to_owned()),
    }
}

#[tokio::test]
async fn project_scope_isolates_workspaces_fails_closed_when_unbound_and_rejects_user_target() {
    let personal = tempfile::tempdir().unwrap();
    let ws_a = tempfile::tempdir().unwrap();
    let ws_b = tempfile::tempdir().unwrap();

    // Unbound backend fails closed on project scope (never falls back to current_dir).
    let unbound = MemoryHandler::new(Arc::new(FileMemoryBackend::with_dir(
        personal.path().to_path_buf(),
    )));
    let err = unbound
        .execute(json!({
            "action": "add",
            "target": "memory",
            "scope": "project",
            "content": "should fail"
        }))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("bound workspace"), "{err}");

    let bind_a = WorkspaceBinding::bind(ws_a.path()).unwrap();
    let bind_b = WorkspaceBinding::bind(ws_b.path()).unwrap();
    assert_ne!(bind_a.workspace_id(), bind_b.workspace_id());

    let handler_a = MemoryHandler::with_context_provider(
        Arc::new(FileMemoryBackend::with_workspace(
            personal.path().to_path_buf(),
            Some(bind_a.clone()),
        )),
        Arc::new(|| Some(runtime_ctx("sess-a", 3, "raw secret conversation excerpt"))),
    );
    let handler_b = MemoryHandler::with_context_provider(
        Arc::new(FileMemoryBackend::with_workspace(
            personal.path().to_path_buf(),
            Some(bind_b.clone()),
        )),
        Arc::new(|| Some(runtime_ctx("sess-b", 1, "other excerpt"))),
    );

    // target='user' with scope='project' is rejected.
    assert!(handler_a
        .execute(json!({
            "action": "add",
            "target": "user",
            "scope": "project",
            "content": "nope"
        }))
        .await
        .is_err());

    // Project memory written in ws_a stays inside ws_a/.hermes/project-memory with .gitignore.
    let added: Value = serde_json::from_str(
        &handler_a
            .execute(json!({
                "action": "add",
                "target": "memory",
                "scope": "project",
                "content": "Project A uses SQLite WAL"
            }))
            .await
            .unwrap(),
    )
    .unwrap();
    let entry_id = added["entry_id"].as_str().unwrap().to_owned();
    assert_eq!(added["revision"], 1);
    assert_eq!(
        std::fs::read_to_string(ws_a.path().join(".hermes/project-memory/.gitignore")).unwrap(),
        "*\n"
    );

    // Workspace B cannot trace Workspace A's project memory.
    assert!(handler_b
        .execute(json!({
            "action": "trace",
            "scope": "project",
            "memory_id": entry_id
        }))
        .await
        .is_err());

    // Personal memory written in ws_a IS visible/traceable from ws_b.
    let p_added: Value = serde_json::from_str(
        &handler_a
            .execute(json!({
                "action": "add",
                "target": "memory",
                "scope": "personal",
                "content": "Prefers Australian English"
            }))
            .await
            .unwrap(),
    )
    .unwrap();
    let p_id = p_added["entry_id"].as_str().unwrap();
    let p_trace: Value = serde_json::from_str(
        &handler_b
            .execute(json!({
                "action": "trace",
                "scope": "personal",
                "memory_id": p_id
            }))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(p_trace["entry_id"], p_id);
    assert_eq!(p_trace["scope"], "personal");
}

#[tokio::test]
async fn trace_uses_runtime_provenance_ignores_model_forged_fields_and_never_leaks_excerpt() {
    let personal = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let binding = WorkspaceBinding::bind(ws.path()).unwrap();

    let secret_excerpt = "TOP_SECRET_CONVERSATION_EXCERPT_98765";
    let handler = MemoryHandler::with_context_provider(
        Arc::new(FileMemoryBackend::with_workspace(
            personal.path().to_path_buf(),
            Some(binding.clone()),
        )),
        Arc::new(move || Some(runtime_ctx("real-session-42", 7, secret_excerpt))),
    );

    // Model attempts to forge session_id, turn_index, recorded_at, and workspace_root.
    let added: Value = serde_json::from_str(
        &handler
            .execute(json!({
                "action": "add",
                "target": "memory",
                "scope": "project",
                "content": "Build uses workspace cargo target",
                "session_id": "forged-session",
                "turn_index": 999,
                "recorded_at": "1999-01-01T00:00:00Z",
                "workspace_root": "/etc"
            }))
            .await
            .unwrap(),
    )
    .unwrap();
    let entry_id = added["entry_id"].as_str().unwrap();

    let raw_trace = handler
        .execute(json!({
            "action": "trace",
            "scope": "project",
            "memory_id": entry_id
        }))
        .await
        .unwrap();
    // Never leaks raw excerpt or memory content.
    assert!(!raw_trace.contains(secret_excerpt));
    assert!(!raw_trace.contains("Build uses workspace cargo target"));

    let trace: Value = serde_json::from_str(&raw_trace).unwrap();
    assert_eq!(trace["provenance"]["session_id"], "real-session-42");
    assert_eq!(trace["provenance"]["turn_index"], 7);
    assert_eq!(trace["provenance"]["workspace_id"], binding.workspace_id());
    assert_eq!(trace["provenance"]["hmac_version"], PROVENANCE_HMAC_VERSION);
    assert!(trace["provenance"]["excerpt_hmac"]
        .as_str()
        .is_some_and(|h| h.len() == 64));
    assert!(trace["provenance"]["key_id"]
        .as_str()
        .is_some_and(|k| k.len() == 8));
}

#[tokio::test]
async fn legacy_untagged_entries_stay_personal_and_optimistic_revisions_fence_stale_edits() {
    let personal = tempfile::tempdir().unwrap();
    // Pre-seed a legacy MEMORY.md with no sidecar metadata.
    std::fs::write(
        personal.path().join("MEMORY.md"),
        "Legacy entry one\n§\nLegacy entry two",
    )
    .unwrap();

    let handler = MemoryHandler::new(Arc::new(FileMemoryBackend::with_dir(
        personal.path().to_path_buf(),
    )));

    // Replace legacy entry with expected_revision=1 succeeds and bumps revision to 2.
    let replaced: Value = serde_json::from_str(
        &handler
            .execute(json!({
                "action": "replace",
                "target": "memory",
                "scope": "personal",
                "old_text": "Legacy entry one",
                "content": "Updated legacy entry one",
                "expected_revision": 1
            }))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(replaced["revision"], 2);
    let id = replaced["entry_id"].as_str().unwrap().to_owned();

    // Stale expected_revision=1 is rejected.
    let stale = handler
        .execute(json!({
            "action": "replace",
            "target": "memory",
            "scope": "personal",
            "memory_id": id,
            "content": "Should be rejected",
            "expected_revision": 1
        }))
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("stale_revision"), "{stale}");

    // Stale remove is rejected; current revision=2 remove succeeds.
    assert!(handler
        .execute(json!({
            "action": "remove",
            "target": "memory",
            "scope": "personal",
            "memory_id": id,
            "expected_revision": 1
        }))
        .await
        .is_err());
    let removed: Value = serde_json::from_str(
        &handler
            .execute(json!({
                "action": "remove",
                "target": "memory",
                "scope": "personal",
                "memory_id": id,
                "expected_revision": 2
            }))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(removed["success"], true);
}

#[tokio::test]
async fn concurrent_scoped_adds_preserve_every_update_under_store_lock() {
    let personal = tempfile::tempdir().unwrap();
    let dir = personal.path().to_path_buf();
    let mut handles = Vec::new();
    for i in 0..8 {
        let d = dir.clone();
        handles.push(tokio::spawn(async move {
            let h = MemoryHandler::new(Arc::new(FileMemoryBackend::with_dir(d)));
            h.execute(json!({
                "action": "add",
                "target": "memory",
                "scope": "personal",
                "content": format!("Concurrent note #{i}")
            }))
            .await
            .unwrap()
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    let raw = std::fs::read_to_string(personal.path().join("MEMORY.md")).unwrap();
    for i in 0..8 {
        assert!(raw.contains(&format!("Concurrent note #{i}")), "{raw}");
    }
}

#[test]
fn workspace_binding_rejects_traversal_and_nonexistent_roots() {
    let ws = tempfile::tempdir().unwrap();
    let binding = WorkspaceBinding::bind(ws.path()).unwrap();
    assert!(binding.canonical_root().is_dir());
    assert!(binding
        .resolve_strict_relative(std::path::Path::new("../escape"))
        .is_err());
    assert!(WorkspaceBinding::bind(&ws.path().join("does-not-exist")).is_err());

    // Regular file is rejected as a workspace root.
    let file = ws.path().join("not_a_dir");
    std::fs::write(&file, "x").unwrap();
    assert!(WorkspaceBinding::bind(&file).is_err());

    // existing_project_memory_file handles missing, regular file and directory obstruction.
    assert!(
        hermes_tools::backends::memory_scope::existing_project_memory_file(&binding)
            .unwrap()
            .is_none()
    );
    let mem_dir =
        hermes_tools::backends::memory_scope::ensure_private_project_memory_dir(&binding).unwrap();
    let mem_file = mem_dir.join("MEMORY.md");
    std::fs::create_dir(&mem_file).unwrap();
    assert!(hermes_tools::backends::memory_scope::existing_project_memory_file(&binding).is_err());
    std::fs::remove_dir(&mem_file).unwrap();
    std::fs::write(&mem_file, "hello").unwrap();
    assert_eq!(
        hermes_tools::backends::memory_scope::existing_project_memory_file(&binding).unwrap(),
        Some(mem_file)
    );

    // Obstruction where .hermes is a regular file fails closed.
    let ws2 = tempfile::tempdir().unwrap();
    std::fs::write(ws2.path().join(".hermes"), "blocker").unwrap();
    let bind2 = WorkspaceBinding::bind(ws2.path()).unwrap();
    assert!(
        hermes_tools::backends::memory_scope::ensure_private_project_memory_dir(&bind2).is_err()
    );

    // write_private_atomic into a missing parent directory fails cleanly.
    assert!(hermes_tools::backends::memory_scope::write_private_atomic(
        &ws2.path().join("missing_parent/file.txt"),
        b"data",
    )
    .is_err());
}

#[tokio::test]
async fn scoped_store_validation_edges_budget_duplicates_and_corrupt_sidecar() {
    let personal = tempfile::tempdir().unwrap();
    let handler = MemoryHandler::with_context_provider(
        Arc::new(FileMemoryBackend::with_dir(personal.path().to_path_buf())),
        Arc::new(|| Some(runtime_ctx("sess-edge", 2, "edge excerpt"))),
    );

    // Schema exposes scope, memory_id, expected_revision and trace action.
    let schema = handler.schema();
    assert_eq!(schema.name, "memory");

    // Invalid scope, invalid target, empty content, missing memory_id for trace, unknown action.
    assert!(handler
        .execute(json!({"action": "add", "scope": "global", "content": "x"}))
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "add", "scope": "personal", "target": "bogus", "content": "x"}))
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "add", "scope": "personal", "content": "   "}))
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "trace", "scope": "personal"}))
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "trace", "scope": "personal", "memory_id": "   "}))
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "nope", "scope": "personal"}))
        .await
        .is_err());

    // Personal target='user' works and enforces duplicate + budget limit.
    let u1: Value = serde_json::from_str(
        &handler
            .execute(json!({"action": "add", "target": "user", "scope": "personal", "content": "Prefers concise output"}))
            .await
            .unwrap(),
    )
    .unwrap();
    let dup: Value = serde_json::from_str(
        &handler
            .execute(json!({"action": "add", "target": "user", "scope": "personal", "content": "Prefers concise output"}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(dup["entry_id"], u1["entry_id"]);
    assert!(dup["message"].as_str().unwrap().contains("already exists"));
    assert!(handler
        .execute(json!({
            "action": "add",
            "target": "user",
            "scope": "personal",
            "content": "x".repeat(2000)
        }))
        .await
        .is_err());

    // Multiple entries: ambiguous substring, no match, missing selector, empty replace, budget overflow, provenance update, remove shifting index.
    let a1: Value = serde_json::from_str(
        &handler
            .execute(json!({"action": "add", "target": "memory", "scope": "personal", "content": "shared alpha"}))
            .await
            .unwrap(),
    )
    .unwrap();
    let a2: Value = serde_json::from_str(
        &handler
            .execute(json!({"action": "add", "target": "memory", "scope": "personal", "content": "shared beta"}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(handler
        .execute(json!({"action": "replace", "target": "memory", "scope": "personal", "old_text": "shared", "content": "x"}))
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "replace", "target": "memory", "scope": "personal", "old_text": "absent", "content": "x"}))
        .await
        .is_err());
    assert!(handler
        .execute(
            json!({"action": "replace", "target": "memory", "scope": "personal", "content": "x"})
        )
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "replace", "target": "memory", "scope": "personal", "old_text": "alpha", "content": "  "}))
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "replace", "target": "memory", "scope": "personal", "old_text": "alpha", "content": "z".repeat(3000)}))
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "remove", "target": "memory", "scope": "personal"}))
        .await
        .is_err());
    assert!(handler
        .execute(
            json!({"action": "remove", "target": "memory", "scope": "personal", "old_text": "   "})
        )
        .await
        .is_err());

    // Replace with provenance context succeeds and updates revision.
    let rep: Value = serde_json::from_str(
        &handler
            .execute(json!({
                "action": "replace",
                "target": "memory",
                "scope": "personal",
                "memory_id": a1["entry_id"],
                "content": "shared alpha v2"
            }))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(rep["revision"], 2);

    // Removing first entry shifts second entry's index cleanly so trace still resolves a2.
    handler
        .execute(json!({"action": "remove", "target": "memory", "scope": "personal", "memory_id": a1["entry_id"]}))
        .await
        .unwrap();
    let t2: Value = serde_json::from_str(
        &handler
            .execute(json!({"action": "trace", "scope": "personal", "memory_id": a2["entry_id"]}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(t2["entry_id"], a2["entry_id"]);

    // Corrupt sidecar fails closed; unreadable directory obstructions fail closed too.
    std::fs::write(personal.path().join("memory_meta.v1.json"), "{not-json").unwrap();
    assert!(handler
        .execute(json!({"action": "trace", "scope": "personal", "memory_id": a2["entry_id"]}))
        .await
        .is_err());
    let dir_obstruct = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir_obstruct.path().join("MEMORY.md")).unwrap();
    assert!(hermes_tools::backends::memory_store::scoped_add(
        dir_obstruct.path(),
        None,
        hermes_tools::MemoryScope::Personal,
        "memory",
        "blocked",
        None,
    )
    .is_err());
    let meta_obstruct = tempfile::tempdir().unwrap();
    std::fs::create_dir(meta_obstruct.path().join("memory_meta.v1.json")).unwrap();
    assert!(hermes_tools::backends::memory_store::scoped_add(
        meta_obstruct.path(),
        None,
        hermes_tools::MemoryScope::Personal,
        "memory",
        "blocked",
        None,
    )
    .is_err());

    // Direct store-level validation edges (empty content, invalid target).
    let fresh = tempfile::tempdir().unwrap();
    assert!(hermes_tools::backends::memory_store::scoped_add(
        fresh.path(),
        None,
        hermes_tools::MemoryScope::Personal,
        "memory",
        "   ",
        None,
    )
    .is_err());
    assert!(hermes_tools::backends::memory_store::scoped_add(
        fresh.path(),
        None,
        hermes_tools::MemoryScope::Personal,
        "bogus",
        "valid",
        None,
    )
    .is_err());
}

#[cfg(unix)]
#[test]
fn unix_symlinks_are_refused_across_scope_and_lock_paths() {
    use std::os::unix::fs::symlink;
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let binding = WorkspaceBinding::bind(ws.path()).unwrap();

    // Symlinked .hermes directory is refused.
    symlink(outside.path(), ws.path().join(".hermes")).unwrap();
    assert!(
        hermes_tools::backends::memory_scope::ensure_private_project_memory_dir(&binding).is_err()
    );
    std::fs::remove_file(ws.path().join(".hermes")).unwrap();

    // Symlinked target file and lock file are refused.
    let target_link = ws.path().join("target.md");
    symlink(outside.path().join("out.md"), &target_link).unwrap();
    assert!(
        hermes_tools::backends::memory_scope::write_private_atomic(&target_link, b"x").is_err()
    );
    let lock_dir = tempfile::tempdir().unwrap();
    symlink(
        outside.path().join("lock"),
        lock_dir.path().join("memory.lock"),
    )
    .unwrap();
    assert!(hermes_tools::backends::memory_scope::acquire_store_lock(lock_dir.path()).is_err());
}

struct LegacyOnlyBackend;

#[async_trait::async_trait]
impl hermes_tools::tools::memory::MemoryBackend for LegacyOnlyBackend {
    async fn add(&self, target: &str, content: &str) -> Result<String, hermes_core::ToolError> {
        Ok(format!("add:{target}:{content}"))
    }
    async fn replace(
        &self,
        target: &str,
        old_text: &str,
        new_content: &str,
    ) -> Result<String, hermes_core::ToolError> {
        Ok(format!("replace:{target}:{old_text}->{new_content}"))
    }
    async fn remove(&self, target: &str, old_text: &str) -> Result<String, hermes_core::ToolError> {
        Ok(format!("remove:{target}:{old_text}"))
    }
}

#[tokio::test]
async fn default_memory_backend_trait_methods_delegate_personal_and_reject_project_or_trace() {
    let handler = MemoryHandler::new(Arc::new(LegacyOnlyBackend));
    assert_eq!(
        handler
            .execute(
                json!({"action": "add", "target": "memory", "scope": "personal", "content": "hi"})
            )
            .await
            .unwrap(),
        "add:memory:hi"
    );
    assert_eq!(
        handler
            .execute(json!({"action": "replace", "target": "memory", "scope": "personal", "old_text": "a", "content": "b"}))
            .await
            .unwrap(),
        "replace:memory:a->b"
    );
    assert_eq!(
        handler
            .execute(json!({"action": "remove", "target": "memory", "scope": "personal", "old_text": "a"}))
            .await
            .unwrap(),
        "remove:memory:a"
    );
    assert!(handler
        .execute(json!({"action": "add", "target": "memory", "scope": "project", "content": "hi"}))
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "replace", "target": "memory", "scope": "project", "old_text": "a", "content": "b"}))
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "replace", "target": "memory", "scope": "personal", "memory_id": "m1", "content": "b"}))
        .await
        .is_err());
    assert!(handler
        .execute(
            json!({"action": "remove", "target": "memory", "scope": "project", "old_text": "a"})
        )
        .await
        .is_err());
    assert!(handler
        .execute(
            json!({"action": "remove", "target": "memory", "scope": "personal", "memory_id": "m1"})
        )
        .await
        .is_err());
    assert!(handler
        .execute(json!({"action": "trace", "scope": "personal", "memory_id": "m1"}))
        .await
        .is_err());
}
