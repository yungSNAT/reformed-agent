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
}

#[test]
fn interrupted_add_post_markdown_crash_and_legacy_null_hash_recover_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let orig_id = seed_confirmed_note(dir.path(), "First note", 4_000);
    let mut sidecar = load_sidecar(dir.path(), MemoryScope::Personal).unwrap();
    let prior = target_entries_snapshot(&sidecar, "memory");

    // Simulate interrupted add: sidecar adds second entry, Markdown write fails.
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

    // Simulate crash AFTER Markdown publish (before final clean sidecar commit).
    let mut post_md = load_sidecar(dir.path(), MemoryScope::Personal).unwrap();
    post_md.entries.retain(|m| m.entry_id == orig_id);
    post_md.entries[0].revision = 2;
    post_md.entries[0].content_sha256 = Some(content_hash("Committed text"));
    post_md.recovery = prior;
    persist_sidecar(dir.path(), &post_md).unwrap();
    write_private_atomic(&dir.path().join("MEMORY.md"), b"Committed text").unwrap();

    let committed: Value = serde_json::from_str(
        &scoped_trace(dir.path(), None, MemoryScope::Personal, "memory", &orig_id).unwrap(),
    )
    .unwrap();
    assert_eq!(committed["revision"], 2);
    assert_eq!(committed["freshness"]["delivery_count"], 1);

    // Backfill legacy null content_sha256 by content_index.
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
