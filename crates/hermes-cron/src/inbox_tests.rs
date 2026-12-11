use super::*;

fn tg_owner(chat: &str, user: &str) -> CronJobOwner {
    CronJobOwner {
        platform: "telegram".into(),
        chat_id: Some(chat.into()),
        user_id: Some(user.into()),
        tool_scope: vec!["read_file".into()],
    }
}

fn req(job_id: &str, run_id: &str, output: &str) -> InboxDeliveryRequest {
    InboxDeliveryRequest {
        job_id: job_id.into(),
        job_name: Some(format!("job-{job_id}")),
        run_id: run_id.into(),
        session_id: Some("sess-1".into()),
        kind: InboxItemKind::Result,
        output: output.into(),
    }
}

#[test]
fn rejects_owner_spoofing_wildcards_control_chars_and_missing_external_ids() {
    // Valid local_cli owner succeeds.
    let local = CronJobOwner::local_cli(vec![]);
    let local_scope = InboxOwnerScope::from_validated_owner("default", &local).unwrap();
    assert_eq!(local_scope.profile_id(), "default");
    assert_eq!(local_scope.owner_key(), "local_cli");

    // Spoofed local_cli with chat_id/user_id is rejected.
    let spoofed_local = CronJobOwner {
        platform: "local_cli".into(),
        chat_id: Some("c1".into()),
        user_id: None,
        tool_scope: vec![],
    };
    assert!(InboxOwnerScope::from_validated_owner("default", &spoofed_local).is_err());

    // External owner missing chat_id or user_id is rejected.
    let no_chat = CronJobOwner {
        platform: "telegram".into(),
        chat_id: None,
        user_id: Some("u1".into()),
        tool_scope: vec![],
    };
    assert!(InboxOwnerScope::from_validated_owner("default", &no_chat).is_err());
    let no_user = CronJobOwner {
        platform: "telegram".into(),
        chat_id: Some("c1".into()),
        user_id: None,
        tool_scope: vec![],
    };
    assert!(InboxOwnerScope::from_validated_owner("default", &no_user).is_err());

    // Control chars, wildcards and colons are rejected.
    assert!(InboxOwnerScope::from_validated_owner("bad\nprofile", &local).is_err());
    assert!(InboxOwnerScope::from_validated_owner("bad*", &local).is_err());
    assert!(InboxOwnerScope::from_validated_owner("bad:p", &local).is_err());
}

#[test]
fn enforces_cross_owner_isolation_and_profile_quota_without_evicting_other_owners() {
    let limits = InboxLimits {
        max_preview_bytes: 16,
        max_output_bytes: 64,
        max_rows_per_owner: 2,
        max_bytes_per_owner: 1024,
        max_rows_per_profile: 3,
        max_bytes_per_profile: 2048,
    };
    let mut store = CronInboxStore::open_in_memory(limits).unwrap();
    let alice = InboxOwnerScope::from_validated_owner("p1", &tg_owner("chat-a", "alice")).unwrap();
    let bob = InboxOwnerScope::from_validated_owner("p1", &tg_owner("chat-b", "bob")).unwrap();

    // Alice records 3 runs -> her owner cap (2) prunes only her oldest (run-1).
    let a1 = store
        .record_delivery(&alice, &req("j1", "r1", "alice-1"))
        .unwrap();
    let a2 = store
        .record_delivery(&alice, &req("j1", "r2", "alice-2"))
        .unwrap();
    let a3 = store
        .record_delivery(&alice, &req("j1", "r3", "alice-3"))
        .unwrap();
    let alice_items = store.list_for_owner(&alice, 10).unwrap();
    assert_eq!(alice_items.len(), 2);
    assert_eq!(alice_items[0].id, a3.id);
    assert_eq!(alice_items[1].id, a2.id);
    assert_ne!(a1.id, a2.id);

    // Bob cannot see or mark-read Alice's items.
    assert_eq!(store.list_for_owner(&bob, 10).unwrap().len(), 0);
    assert!(!store.mark_read_for_owner(&bob, &a3.id).unwrap());
    assert_eq!(store.unread_count_for_owner(&alice).unwrap(), 2);
    assert!(store.mark_read_for_owner(&alice, &a3.id).unwrap());
    assert_eq!(store.unread_count_for_owner(&alice).unwrap(), 1);

    // Bob takes the 3rd and final profile-wide slot.
    let _b1 = store
        .record_delivery(&bob, &req("j2", "r1", "bob-1"))
        .unwrap();
    // Bob's 2nd row would exceed max_rows_per_profile (3): MUST fail closed, never evicting Alice!
    let err = store
        .record_delivery(&bob, &req("j2", "r2", "bob-2"))
        .unwrap_err();
    assert!(matches!(err, InboxError::ProfileQuotaExceeded));
    assert_eq!(store.list_for_owner(&alice, 10).unwrap().len(), 2);
    assert_eq!(store.list_for_owner(&bob, 10).unwrap().len(), 1);
}

#[test]
fn crash_restart_publication_replay_deduplicates_and_preserves_utf8_preview() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("inbox.db");
    let local =
        InboxOwnerScope::from_validated_owner("default", &CronJobOwner::local_cli(vec![])).unwrap();

    // Simulate crash after begin_pending_publication before commit_published.
    let first_id = {
        let mut store = CronInboxStore::open(&db_path, InboxLimits::default()).unwrap();
        let mut delivery = req("job-crash", "run-42", &"🔥".repeat(100));
        delivery.kind = InboxItemKind::Error;
        let pending = store.begin_pending_publication(&local, &delivery).unwrap();
        assert_eq!(pending.status, PublicationStatus::Pending);
        assert_eq!(pending.kind, InboxItemKind::Error);
        assert!(pending.preview.len() <= InboxLimits::default().max_preview_bytes);
        assert!(pending.preview.is_char_boundary(pending.preview.len()));
        assert_eq!(
            store.pending_publications_for_owner(&local).unwrap().len(),
            1
        );
        pending.id
    };

    // Reopen after crash: replaying begin_pending_publication yields the exact same row, then commit.
    let mut reopened = CronInboxStore::open(&db_path, InboxLimits::default()).unwrap();
    let replayed = reopened
        .begin_pending_publication(&local, &req("job-crash", "run-42", "duplicate"))
        .unwrap();
    assert_eq!(replayed.id, first_id);
    assert!(reopened
        .commit_published(&local, "job-crash", "run-42")
        .unwrap());
    assert!(reopened
        .pending_publications_for_owner(&local)
        .unwrap()
        .is_empty());
    let items = reopened.list_for_owner(&local, 10).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].status, PublicationStatus::Published);

    // Invalid empty job_id/run_id rejected.
    assert!(reopened
        .record_delivery(&local, &req("", "r1", "x"))
        .is_err());
}

#[test]
fn concurrent_multi_thread_floods_stay_isolated_and_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("concurrent.db");
    let limits = InboxLimits {
        max_rows_per_owner: 10,
        max_rows_per_profile: 40,
        ..InboxLimits::default()
    };
    // Initialise schema once before spawning threads.
    let _init = CronInboxStore::open(&db_path, limits).unwrap();

    let mut handles = Vec::new();
    for worker in 0..4 {
        let path = db_path.clone();
        handles.push(std::thread::spawn(move || {
            let mut store = CronInboxStore::open(&path, limits).unwrap();
            let scope = InboxOwnerScope::from_validated_owner(
                "prof",
                &tg_owner(&format!("c-{worker}"), &format!("u-{worker}")),
            )
            .unwrap();
            for i in 0..15 {
                store
                    .record_delivery(&scope, &req("flood", &format!("r-{i}"), "ok"))
                    .unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let store = CronInboxStore::open(&db_path, limits).unwrap();
    for worker in 0..4 {
        let scope = InboxOwnerScope::from_validated_owner(
            "prof",
            &tg_owner(&format!("c-{worker}"), &format!("u-{worker}")),
        )
        .unwrap();
        let items = store.list_for_owner(&scope, 50).unwrap();
        assert_eq!(items.len(), 10);
    }
}

#[test]
fn cursor_pagination_and_per_run_read_receipts_preserve_capacity() {
    let limits = InboxLimits {
        max_rows_per_owner: 3,
        max_rows_per_profile: 6,
        ..InboxLimits::default()
    };
    let mut store = CronInboxStore::open_in_memory(limits).unwrap();
    let owner_a = InboxOwnerScope::from_validated_owner("prof", &tg_owner("c1", "u1")).unwrap();
    let owner_b = InboxOwnerScope::from_validated_owner("prof", &tg_owner("c2", "u2")).unwrap();

    // Fill owner_a to exact capacity (3 runs sharing the same job_id and session_id).
    let r1 = store
        .record_delivery(&owner_a, &req("daily", "run-1", "first"))
        .unwrap();
    let r2 = store
        .record_delivery(&owner_a, &req("daily", "run-2", "second"))
        .unwrap();
    let r3 = store
        .record_delivery(&owner_a, &req("daily", "run-3", "third"))
        .unwrap();
    let b1 = store
        .record_delivery(&owner_b, &req("other", "run-b", "b"))
        .unwrap();

    // Limit 0 returns an empty page with no cursor.
    let empty = store.list_page_for_owner(&owner_a, None, 0).unwrap();
    assert!(empty.items.is_empty());
    assert!(empty.next_cursor.is_none());

    // Multi-page keyset traversal (newest first: r3, r2, then r1).
    let page1 = store.list_page_for_owner(&owner_a, None, 2).unwrap();
    assert_eq!(page1.items.len(), 2);
    assert_eq!(page1.items[0].id, r3.id);
    assert_eq!(page1.items[1].id, r2.id);
    assert_eq!(page1.next_cursor.as_deref(), Some(r2.id.as_str()));

    let page2 = store
        .list_page_for_owner(&owner_a, page1.next_cursor.as_deref(), 2)
        .unwrap();
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].id, r1.id);
    assert!(page2.next_cursor.is_none());

    // Unknown or cross-owner cursor fails closed with an empty page.
    assert!(store
        .list_page_for_owner(&owner_a, Some(&b1.id), 2)
        .unwrap()
        .items
        .is_empty());

    // Per-run read receipt marks only run-2 read, preserves all 3 rows at capacity, and rejects cross-owner.
    assert!(!store
        .mark_run_read_for_owner(&owner_b, "daily", "run-2")
        .unwrap());
    assert!(store
        .mark_run_read_for_owner(&owner_a, "daily", "run-2")
        .unwrap());
    assert_eq!(store.unread_count_for_owner(&owner_a).unwrap(), 2);
    let all = store.list_for_owner(&owner_a, 10).unwrap();
    assert_eq!(all.len(), 3);
    assert!(all
        .iter()
        .find(|i| i.run_id == "run-2")
        .unwrap()
        .read_at
        .is_some());
    assert!(all.iter().find(|i| i.run_id == "run-1").unwrap().unread);
    assert!(all.iter().find(|i| i.run_id == "run-3").unwrap().unread);
}
