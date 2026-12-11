use super::super::{
    find_target_meta_mut, scoped_add, scoped_trace, DeliveryOutcome, DeliveryRecord,
};
use super::*;
use crate::backends::memory_freshness::{scoped_record_delivery, scoped_search};
use serde_json::Value;

fn seed_confirmed_note(dir: &Path, content: &str, ts: u64) -> String {
    let added: Value = serde_json::from_str(
        &scoped_add(dir, None, MemoryScope::Personal, "memory", content, None).unwrap(),
    )
    .unwrap();
    let id = added["entry_id"].as_str().unwrap().to_owned();
    assert_eq!(
        scoped_record_delivery(
            dir,
            None,
            MemoryScope::Personal,
            "memory",
            DeliveryRecord {
                entry_ids: &[id.as_str()],
                outcome: DeliveryOutcome::Confirmed {
                    delivered_at_unix_ms: ts,
                },
            },
        )
        .unwrap(),
        1
    );
    id
}

#[test]
fn formats_sidecar_json_error_and_missing_meta_guard() {
    let err = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
    assert!(sidecar_json_err(err)
        .to_string()
        .contains("Failed to serialize memory sidecar metadata"));
    let mut empty = MetaSidecar::default();
    assert!(find_target_meta_mut(&mut empty, "memory", 0).is_err());
}

#[test]
fn interrupted_replace_between_sidecar_and_markdown_recovers_id_and_count() {
    let dir = tempfile::tempdir().unwrap();
    let orig_id = seed_confirmed_note(dir.path(), "Original confirmed note", 2_000);
    let mut sidecar = load_sidecar(dir.path(), MemoryScope::Personal).unwrap();
    let prior = target_entries_snapshot(&sidecar, "memory");
    sidecar.entries[0].revision = 2;
    sidecar.entries[0].content_sha256 = Some(content_hash("Updated note text"));

    let err = persist_store_with(
        dir.path(),
        "memory",
        &["Updated note text".to_owned()],
        &sidecar,
        &prior,
        |_, _| Err(ToolError::ExecutionFailed("simulated crash".into())),
    )
    .unwrap_err();
    assert!(err.to_string().contains("simulated crash"));

    let trace: Value = serde_json::from_str(
        &scoped_trace(dir.path(), None, MemoryScope::Personal, "memory", &orig_id).unwrap(),
    )
    .unwrap();
    assert_eq!(trace["entry_id"], orig_id);
    assert_eq!(trace["revision"], 1);
    assert_eq!(trace["freshness"]["delivery_count"], 1);
    assert_eq!(trace["freshness"]["last_delivered_at_unix_ms"], 2_000);

    let hits = scoped_search(
        dir.path(),
        None,
        MemoryScope::Personal,
        "memory",
        "original",
    )
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].entry_id, orig_id);
    assert_eq!(hits[0].freshness.delivery_count, 1);
}

#[test]
fn interrupted_remove_between_sidecar_and_markdown_recovers_id_and_count() {
    let dir = tempfile::tempdir().unwrap();
    let orig_id = seed_confirmed_note(dir.path(), "Confirmed entry to remove", 3_000);
    let _keep = seed_confirmed_note(dir.path(), "Keeper entry", 3_100);
    let mut sidecar = load_sidecar(dir.path(), MemoryScope::Personal).unwrap();
    let prior = target_entries_snapshot(&sidecar, "memory");
    sidecar.entries.retain(|m| m.entry_id != orig_id);
    sidecar.entries[0].content_index = 0;
    sidecar.retired_entry_ids.push(orig_id.clone());

    let err = persist_store_with(
        dir.path(),
        "memory",
        &["Keeper entry".to_owned()],
        &sidecar,
        &prior,
        |_, _| Err(ToolError::ExecutionFailed("simulated remove crash".into())),
    )
    .unwrap_err();
    assert!(err.to_string().contains("simulated remove crash"));

    let trace: Value = serde_json::from_str(
        &scoped_trace(dir.path(), None, MemoryScope::Personal, "memory", &orig_id).unwrap(),
    )
    .unwrap();
    assert_eq!(trace["entry_id"], orig_id);
    assert_eq!(trace["freshness"]["delivery_count"], 1);
    assert_eq!(trace["freshness"]["last_delivered_at_unix_ms"], 3_000);

    settle_pending_recovery(dir.path(), "memory").unwrap();
    let settled = load_sidecar(dir.path(), MemoryScope::Personal).unwrap();
    assert!(settled.recovery.is_empty());
    assert!(!settled.retired_entry_ids.contains(&orig_id));
}

#[test]
fn interrupted_add_between_sidecar_and_markdown_recovers_prior_state() {
    let dir = tempfile::tempdir().unwrap();
    let orig_id = seed_confirmed_note(dir.path(), "First note", 4_000);
    let mut sidecar = load_sidecar(dir.path(), MemoryScope::Personal).unwrap();
    let prior = target_entries_snapshot(&sidecar, "memory");

    sidecar.entries.push(MemoryEntryMeta {
        entry_id: "mem_unwritten_second".to_owned(),
        revision: 1,
        scope: MemoryScope::Personal,
        target: "memory".to_owned(),
        content_index: 1,
        content_sha256: Some(content_hash("Second note")),
        provenance: None,
        freshness: MemoryFreshness::default(),
    });
    assert!(persist_store_with(
        dir.path(),
        "memory",
        &["First note".to_owned(), "Second note".to_owned()],
        &sidecar,
        &prior,
        |_, _| Err(ToolError::ExecutionFailed("add crash".into())),
    )
    .is_err());
    let hits = scoped_search(dir.path(), None, MemoryScope::Personal, "memory", "first").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].entry_id, orig_id);
    assert_eq!(hits[0].freshness.delivery_count, 1);
}

#[test]
fn post_markdown_crash_with_legacy_append_preserves_committed_revision() {
    let dir = tempfile::tempdir().unwrap();
    let orig_id = seed_confirmed_note(dir.path(), "First note", 4_000);
    let mut post_md = load_sidecar(dir.path(), MemoryScope::Personal).unwrap();
    let prior = target_entries_snapshot(&post_md, "memory");
    post_md.entries[0].revision = 2;
    post_md.entries[0].content_sha256 = Some(content_hash("Committed text"));
    post_md.recovery = prior;
    persist_sidecar(dir.path(), &post_md).unwrap();
    write_private_atomic(
        &dir.path().join("MEMORY.md"),
        "Committed text\n§\nUnrelated legacy note".as_bytes(),
    )
    .unwrap();

    let committed: Value = serde_json::from_str(
        &scoped_trace(dir.path(), None, MemoryScope::Personal, "memory", &orig_id).unwrap(),
    )
    .unwrap();
    assert_eq!(committed["entry_id"], orig_id);
    assert_eq!(committed["revision"], 2);
    assert_eq!(committed["freshness"]["delivery_count"], 1);
    let legacy_hits = scoped_search(
        dir.path(),
        None,
        MemoryScope::Personal,
        "memory",
        "unrelated",
    )
    .unwrap();
    assert_eq!(legacy_hits.len(), 1);
    assert_ne!(legacy_hits[0].entry_id, orig_id);
}

#[test]
fn legacy_null_hash_backfills_by_index() {
    let dir = tempfile::tempdir().unwrap();
    let _orig_id = seed_confirmed_note(dir.path(), "Committed text", 4_000);
    let mut legacy = load_sidecar(dir.path(), MemoryScope::Personal).unwrap();
    legacy.entries[0].content_sha256 = None;
    legacy.recovery.clear();
    assert!(reconcile_sidecar(
        dir.path(),
        &mut legacy,
        &["Committed text".to_owned()],
        MemoryScope::Personal,
        "memory",
    ));
    assert_eq!(
        legacy.entries[0].content_sha256.as_deref(),
        Some(content_hash("Committed text").as_str())
    );
}

#[test]
fn s12_interrupted_replace_onto_existing_sibling_content_preserves_both_entries() {
    let dir = tempfile::tempdir().unwrap();
    let id_a = seed_confirmed_note(dir.path(), "Entry A", 5_000);
    let id_b = seed_confirmed_note(dir.path(), "Entry B", 5_100);
    let mut sidecar = load_sidecar(dir.path(), MemoryScope::Personal).unwrap();
    let prior = target_entries_snapshot(&sidecar, "memory");
    // Interrupt replace A -> B before Markdown publish (disk still holds [A, B]).
    sidecar.entries[0].revision = 2;
    sidecar.entries[0].content_sha256 = Some(content_hash("Entry B"));
    assert!(persist_store_with(
        dir.path(),
        "memory",
        &["Entry B".to_owned(), "Entry B".to_owned()],
        &sidecar,
        &prior,
        |_, _| Err(ToolError::ExecutionFailed("crash before publish".into())),
    )
    .is_err());

    let trace_a: Value = serde_json::from_str(
        &scoped_trace(dir.path(), None, MemoryScope::Personal, "memory", &id_a).unwrap(),
    )
    .unwrap();
    let trace_b: Value = serde_json::from_str(
        &scoped_trace(dir.path(), None, MemoryScope::Personal, "memory", &id_b).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (
            trace_a["revision"].as_u64(),
            trace_a["freshness"]["delivery_count"].as_u64()
        ),
        (Some(1), Some(1))
    );
    assert_eq!(
        (
            trace_b["revision"].as_u64(),
            trace_b["freshness"]["delivery_count"].as_u64()
        ),
        (Some(1), Some(1))
    );
}

#[test]
fn s6_pre_markdown_replace_crash_with_legacy_append_and_clean_post_publish_recover() {
    let dir = tempfile::tempdir().unwrap();
    let orig_id = seed_confirmed_note(dir.path(), "Alpha original", 6_000);
    let mut sidecar = load_sidecar(dir.path(), MemoryScope::Personal).unwrap();
    let prior = target_entries_snapshot(&sidecar, "memory");
    sidecar.entries[0].revision = 2;
    sidecar.entries[0].content_sha256 = Some(content_hash("Beta replacement"));
    sidecar.recovery = prior.clone();
    persist_sidecar(dir.path(), &sidecar).unwrap();
    // Exact committed post-publish match (hits digests_match_pool_exact(existing)).
    write_private_atomic(&dir.path().join("MEMORY.md"), b"Beta replacement").unwrap();
    let exact: Value = serde_json::from_str(
        &scoped_trace(dir.path(), None, MemoryScope::Personal, "memory", &orig_id).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (
            exact["revision"].as_u64(),
            exact["freshness"]["delivery_count"].as_u64()
        ),
        (Some(2), Some(1))
    );

    // Pre-publish crash + unrelated legacy append (hits per-id fallback picking `rec`).
    write_private_atomic(
        &dir.path().join("MEMORY.md"),
        "Alpha original\n§\nExtra appended note".as_bytes(),
    )
    .unwrap();
    let rolled_back: Value = serde_json::from_str(
        &scoped_trace(dir.path(), None, MemoryScope::Personal, "memory", &orig_id).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (
            rolled_back["revision"].as_u64(),
            rolled_back["freshness"]["delivery_count"].as_u64()
        ),
        (Some(1), Some(1))
    );
}

#[tokio::test]
async fn s11_legacy_readd_after_post_remove_crash_settles_recovery_and_never_resurrects_id() {
    use crate::backends::memory::FileMemoryBackend;
    use crate::tools::memory::MemoryBackend;

    let dir = tempfile::tempdir().unwrap();
    let old_id = seed_confirmed_note(dir.path(), "Crash-removed legacy note", 12_000);
    let mut sidecar = load_sidecar(dir.path(), MemoryScope::Personal).unwrap();
    let prior = target_entries_snapshot(&sidecar, "memory");
    sidecar.entries.clear();
    sidecar.retired_entry_ids.push(old_id.clone());
    sidecar.recovery = prior;
    persist_sidecar(dir.path(), &sidecar).unwrap();
    // Simulate crash AFTER Markdown remove publication (empty file), before clean sidecar commit.
    write_private_atomic(&dir.path().join("MEMORY.md"), b"").unwrap();

    let backend = FileMemoryBackend::with_dir(dir.path().to_path_buf());
    backend
        .add("memory", "Crash-removed legacy note")
        .await
        .unwrap();

    let updated = scoped_record_delivery(
        dir.path(),
        None,
        MemoryScope::Personal,
        "memory",
        DeliveryRecord {
            entry_ids: &[old_id.as_str()],
            outcome: DeliveryOutcome::Confirmed {
                delivered_at_unix_ms: 13_000,
            },
        },
    )
    .unwrap();
    assert_eq!(updated, 0);
    let hits = scoped_search(
        dir.path(),
        None,
        MemoryScope::Personal,
        "memory",
        "Crash-removed",
    )
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert_ne!(hits[0].entry_id, old_id);
}
