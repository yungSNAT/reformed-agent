// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Barrier, Condvar, Mutex};
use std::time::Duration;

use rusqlite::Connection;

use super::super::*;
use super::index_tests::{
    assert_wal_and_integrity, expected_index_set, insert_legacy_row, list_explicit_indexes,
    seed_legacy_db, LegacyRow,
};
use super::{req, tg_owner};

struct ReadOnlyGuard {
    path: PathBuf,
    original: fs::Permissions,
}

impl ReadOnlyGuard {
    fn lock(path: &Path) -> Self {
        let original = fs::metadata(path).expect("db metadata").permissions();
        let readonly = readonly_permissions(&original);
        fs::set_permissions(path, readonly).expect("set db readonly");
        Self {
            path: path.to_path_buf(),
            original,
        }
    }

    fn is_enforced(&self) -> bool {
        fs::OpenOptions::new().write(true).open(&self.path).is_err()
    }
}

#[cfg(unix)]
fn readonly_permissions(_original: &fs::Permissions) -> fs::Permissions {
    use std::os::unix::fs::PermissionsExt;
    fs::Permissions::from_mode(0o400)
}

#[cfg(not(unix))]
fn readonly_permissions(original: &fs::Permissions) -> fs::Permissions {
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    readonly
}

impl Drop for ReadOnlyGuard {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.path, self.original.clone());
    }
}

fn spawn_holding_writer(
    path: PathBuf,
    writer_ready: mpsc::Sender<()>,
    reader_done: Arc<(Mutex<bool>, Condvar)>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut raw = Connection::open(&path).expect("writer open");
        let tx = raw
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .expect("writer BEGIN IMMEDIATE");
        tx.execute(
            "UPDATE cron_inbox SET preview = 'wip' WHERE run_id = 'r1'",
            [],
        )
        .expect("writer update");
        writer_ready.send(()).expect("signal writer ready");
        let guard = reader_done.0.lock().expect("lock done");
        let done = *reader_done
            .1
            .wait_timeout_while(guard, Duration::from_secs(2), |done| !*done)
            .expect("wait reader")
            .0;
        assert!(done, "reader open must not block on active writer lock");
        tx.rollback().expect("rollback uncommitted edit");
    })
}

struct ReleaseOnDrop {
    reader_done: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        *self
            .reader_done
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.reader_done.1.notify_all();
    }
}

#[test]
fn reopen_does_not_block_on_active_writer_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("wal-open.db");
    let scope = InboxOwnerScope::from_validated_owner("p1", &CronJobOwner::local_cli(vec![]))
        .expect("scope");
    let mut seed = CronInboxStore::open(&db_path, InboxLimits::default()).expect("init");
    seed.record_delivery(&scope, &req("j1", "r1", "committed"))
        .expect("seed");
    drop(seed);

    let (ready_tx, ready_rx) = mpsc::channel();
    let reader_done = Arc::new((Mutex::new(false), Condvar::new()));
    let writer = spawn_holding_writer(db_path.clone(), ready_tx, Arc::clone(&reader_done));
    let release = ReleaseOnDrop {
        reader_done: Arc::clone(&reader_done),
    };

    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("writer ready");
    let reader = CronInboxStore::open(&db_path, InboxLimits::default())
        .expect("open must skip write lock when schema is current");
    assert_eq!(
        reader.synchronous_mode(),
        2,
        "PRAGMA synchronous must remain FULL"
    );
    assert_eq!(reader.unread_count_for_owner(&scope).expect("unread"), 1);
    let items = reader.list_for_owner(&scope, 5).expect("list");
    assert_eq!(items[0].preview, "committed");
    drop(release);
    writer.join().expect("writer exits cleanly");
}

#[test]
fn concurrent_legacy_db_upgrade_succeeds_across_threads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let legacy_path = dir.path().join("concurrent-legacy.db");
    seed_legacy_db(&legacy_path);
    let gate = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let (path, barrier) = (legacy_path.clone(), Arc::clone(&gate));
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let store = CronInboxStore::open(&path, InboxLimits::default()).expect("upgrade");
            let pending = store.pending_owner_keys_for_profile("p1").expect("pending");
            assert_eq!(pending.len(), 2);
        }));
    }
    for handle in handles {
        handle.join().expect("upgrade worker join");
    }
    assert_eq!(list_explicit_indexes(&legacy_path), expected_index_set());
    assert_wal_and_integrity(&legacy_path);
}

fn seed_current_db(path: &Path, scope: &InboxOwnerScope, preview: &str) -> PathBuf {
    let mut seed = CronInboxStore::open(path, InboxLimits::default()).expect("seed db");
    seed.record_delivery(scope, &req("j1", "r1", preview))
        .expect("insert");
    path.to_path_buf()
}

fn seed_delete_mode_db(path: &Path, scope: &InboxOwnerScope) -> PathBuf {
    seed_current_db(path, scope, "del");
    let raw = Connection::open(path).expect("raw del");
    raw.pragma_update(None, "journal_mode", "DELETE")
        .expect("DELETE mode");
    path.to_path_buf()
}

fn assert_readonly_store_reads_and_blocks_writes(
    mut ro_store: CronInboxStore,
    scope: &InboxOwnerScope,
) {
    assert_eq!(ro_store.unread_count_for_owner(scope).expect("unread"), 1);
    assert_eq!(ro_store.list_for_owner(scope, 5).expect("list").len(), 1);
    assert!(matches!(
        ro_store.record_delivery(scope, &req("j1", "r2", "blocked")),
        Err(InboxError::Sqlite(_))
    ));
}

fn assert_readonly_fs_behavior(path: &Path, scope: &InboxOwnerScope) {
    let ro = ReadOnlyGuard::lock(path);
    if ro.is_enforced() {
        let store = CronInboxStore::open(path, InboxLimits::default()).expect("open readonly");
        assert_readonly_store_reads_and_blocks_writes(store, scope);
    }
}

#[test]
fn readonly_current_and_legacy_dbs_enforce_permissions_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let scope = InboxOwnerScope::from_validated_owner("p1", &CronJobOwner::local_cli(vec![]))
        .expect("scope");

    let wal_path = seed_current_db(&dir.path().join("ro-wal.db"), &scope, "readable");
    assert_readonly_fs_behavior(&wal_path, &scope);

    let del_path = seed_delete_mode_db(&dir.path().join("ro-delete.db"), &scope);
    assert_readonly_fs_behavior(&del_path, &scope);

    let legacy_path = dir.path().join("ro-legacy.db");
    seed_legacy_db(&legacy_path);
    let ro = ReadOnlyGuard::lock(&legacy_path);
    if ro.is_enforced() {
        assert!(matches!(
            CronInboxStore::open(&legacy_path, InboxLimits::default()),
            Err(InboxError::Sqlite(_))
        ));
    }
}

#[test]
fn readonly_sqlite_connection_enforces_mode_without_fs_permissions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let scope = InboxOwnerScope::from_validated_owner("p1", &CronJobOwner::local_cli(vec![]))
        .expect("scope");

    let wal_path = seed_current_db(&dir.path().join("flag-wal.db"), &scope, "readable");
    let wal_store = CronInboxStore::open_read_only(&wal_path, InboxLimits::default())
        .expect("open readonly WAL");
    assert_readonly_store_reads_and_blocks_writes(wal_store, &scope);

    let del_path = seed_delete_mode_db(&dir.path().join("flag-delete.db"), &scope);
    let del_store = CronInboxStore::open_read_only(&del_path, InboxLimits::default())
        .expect("open readonly DELETE");
    assert_readonly_store_reads_and_blocks_writes(del_store, &scope);

    let legacy_path = dir.path().join("flag-legacy.db");
    seed_legacy_db(&legacy_path);
    assert!(matches!(
        CronInboxStore::open_read_only(&legacy_path, InboxLimits::default()),
        Err(InboxError::Sqlite(_))
    ));
}

#[test]
fn failed_delivery_mid_tx_rollback_preserves_pruned_row_and_indexes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("rollback.db");
    let limits = InboxLimits {
        max_preview_bytes: 20,
        max_output_bytes: 40,
        max_rows_per_owner: 2,
        max_bytes_per_owner: 60,
        max_rows_per_profile: 10,
        max_bytes_per_profile: 45,
    };
    let mut store = CronInboxStore::open(&db_path, limits).expect("open");
    let alice =
        InboxOwnerScope::from_validated_owner("p1", &tg_owner("c1", "alice")).expect("alice scope");
    let bob =
        InboxOwnerScope::from_validated_owner("p1", &tg_owner("c2", "bob")).expect("bob scope");

    // Alice holds 2x6 bytes (12 B), Bob holds 20 B (total 32 <= 45).
    let a1 = store
        .record_delivery(&alice, &req("j1", "r1", "aaa"))
        .expect("a1");
    let a2 = store
        .record_delivery(&alice, &req("j1", "r2", "bbb"))
        .expect("a2");
    store
        .record_delivery(&bob, &req("j2", "r1", "0123456789"))
        .expect("b1");

    // Pruning a1 inside tx still leaves 6 + 20 + 30 = 56 > 45; dropping tx must restore a1.
    assert!(matches!(
        store.record_delivery(&alice, &req("j1", "r3", "0123456789abcde")),
        Err(InboxError::ProfileQuotaExceeded)
    ));
    let items = store.list_for_owner(&alice, 10).expect("alice items");
    assert_eq!(
        (items.len(), items[0].id.as_str(), items[1].id.as_str()),
        (2, a2.id.as_str(), a1.id.as_str())
    );
    assert_eq!(store.unread_count_for_owner(&alice).expect("unread"), 2);
    drop(store);
    assert_wal_and_integrity(&db_path);
}

fn seed_aborted_raw_tx(db_path: &Path) {
    let mut raw = Connection::open(db_path).expect("raw open");
    let tx = raw.transaction().expect("raw tx");
    insert_legacy_row(
        &tx,
        LegacyRow {
            id: "aborted",
            owner: "local_cli",
            run: "r9",
            status: "pending",
            unread: 1,
        },
    );
}

#[test]
fn abandoned_raw_tx_and_dropped_pending_store_recover_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("recover.db");
    drop(CronInboxStore::open(&db_path, InboxLimits::default()).expect("init"));
    seed_aborted_raw_tx(&db_path);

    let local =
        InboxOwnerScope::from_validated_owner("p1", &CronJobOwner::local_cli(vec![])).unwrap();
    let pending_id = {
        let mut store = CronInboxStore::open(&db_path, InboxLimits::default()).expect("reopen");
        assert!(store
            .pending_owner_keys_for_profile("p1")
            .unwrap()
            .is_empty());
        let item = store
            .begin_pending_publication(&local, &req("j3", "r-pend", "ok"))
            .unwrap();
        assert_eq!(store.unread_count_for_owner(&local).unwrap(), 0);
        item.id
    };

    let mut recovered = CronInboxStore::open(&db_path, InboxLimits::default()).expect("recover");
    let p1 = recovered.pending_owner_keys_for_profile("p1").unwrap();
    assert_eq!(p1.len(), 1);
    assert!(recovered
        .commit_published_by_id(&local, &pending_id)
        .unwrap());
    let p1_after = recovered.pending_owner_keys_for_profile("p1").unwrap();
    assert!(p1_after.is_empty());
    assert_eq!(recovered.unread_count_for_owner(&local).unwrap(), 1);
    assert!(recovered.mark_read_for_owner(&local, &pending_id).unwrap());
    assert_eq!(recovered.unread_count_for_owner(&local).unwrap(), 0);
    drop(recovered);
    assert_wal_and_integrity(&db_path);
}
