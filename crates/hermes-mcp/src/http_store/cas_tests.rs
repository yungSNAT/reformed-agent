use std::collections::BTreeMap;
use std::fs;
use std::fs::OpenOptions;
use std::fs::TryLockError;
use std::io;
use std::path::Path;
use std::thread;
use std::time::Duration;

use hermes_config::file_identity;
use serde_json::json;
use tempfile::tempdir;

use crate::auth::origin::OriginBoundOAuthGrant;

use super::cas_ops::map_blocking_result;
use super::cas_ops::next_revision;
use super::lock::check_lock_metadata;
use super::lock::ensure_parent_dir;
use super::lock::lock_path_for;
use super::lock::map_try_lock_err;
use super::lock::regular_lock_identity;
use super::lock::retry_exclusive_lock_with;
use super::lock::verify_identity_options;
use super::*;

fn make_server(name: &str, url: &str) -> NamedHttpMcpServer {
    NamedHttpMcpServer {
        name: name.to_string(),
        url: url.to_string(),
        headers: BTreeMap::new(),
        bearer_token: None,
        enabled: true,
    }
}

#[test]
fn cas_revisions_enforce_optimistic_concurrency_and_detect_overflow() {
    let dir = tempdir().expect("create tempdir");
    let store = HttpMcpServerStore::in_dir(dir.path());
    assert_eq!(store.lock_path(), dir.path().join(DEFAULT_LOCK_FILENAME));
    assert_eq!(
        lock_path_for(Path::new("mcp-servers.json")),
        PathBuf::from("mcp-servers.json.lock")
    );
    assert_eq!(
        lock_path_for(Path::new("custom_store")),
        PathBuf::from("custom_store.lock")
    );

    let snap0 = store.snapshot().expect("initial snapshot");
    assert_eq!(snap0.revision, 0);
    assert!(snap0.servers.is_empty());
    assert!(snap0.oauth_grant_servers.is_empty());

    let w1 = store
        .upsert_cas(make_server("alpha", "https://alpha.example.com/v1"), 0)
        .expect("cas upsert rev 0");
    assert_eq!(w1.revision, 1);
    assert_eq!(w1.value.name, "alpha");

    let conflict = store
        .upsert_cas(make_server("beta", "https://beta.example.com/v1"), 0)
        .expect_err("stale revision must fail");
    assert!(matches!(conflict, McpError::Config(m) if m.contains("revision conflict")));

    let noop = store.remove_cas("missing", 1).expect("remove missing");
    assert_eq!(noop.revision, 1);
    assert!(!noop.value);

    assert!(store.remove_cas("alpha", 0).is_err());
    let removed = store.remove_cas("alpha", 1).expect("cas remove alpha");
    assert_eq!(removed.revision, 2);
    assert!(removed.value);
    assert!(next_revision(u64::MAX).is_err());
}

#[test]
fn advisory_lockfile_enforces_timeout_and_retries_until_released() {
    let dir = tempdir().expect("create tempdir");
    let store = HttpMcpServerStore::in_dir(dir.path());
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(store.lock_path())
        .expect("open lockfile");
    held.try_lock().expect("acquire external lock");

    for wait in [Duration::from_millis(45), Duration::ZERO] {
        let err = store
            .clone()
            .with_lock_timeout(wait)
            .upsert(make_server("blocked", "https://blocked.example.com"))
            .expect_err("held lock times out");
        assert!(matches!(err, McpError::Io(m) if m.contains("Timed out")));
    }

    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(40));
        drop(held);
    });
    store
        .clone()
        .with_lock_timeout(Duration::from_secs(2))
        .upsert(make_server("queued", "https://queued.example.com"))
        .expect("queued upsert succeeds after release");
    releaser.join().expect("releaser thread finishes");
    assert!(store.get("queued").expect("read queued").is_some());
}

#[test]
fn advisory_lockfile_rejects_bad_paths_and_identity_mismatches() {
    let dir = tempdir().expect("create tempdir");
    let store = HttpMcpServerStore::in_dir(dir.path());
    fs::create_dir(store.lock_path()).expect("create directory at lock path");
    assert!(regular_lock_identity(&store.lock_path()).is_err());
    assert!(store
        .upsert(make_server("badlock", "https://example.com"))
        .is_err());

    let file_parent = dir.path().join("file-parent");
    fs::write(&file_parent, b"x").expect("write file parent");
    let bad_parent = HttpMcpServerStore::new(file_parent.join(DEFAULT_STORE_FILENAME));
    assert!(bad_parent
        .upsert(make_server("badparent", "https://example.com"))
        .is_err());
    assert!(ensure_parent_dir(Path::new(DEFAULT_LOCK_FILENAME)).is_ok());

    let file_a = dir.path().join("id-a");
    let file_b = dir.path().join("id-b");
    fs::write(&file_a, b"a").expect("write id-a");
    fs::write(&file_b, b"b").expect("write id-b");
    let id_a = file_identity(&file_a).expect("identity a");
    let id_b = file_identity(&file_b).expect("identity b");
    assert!(verify_identity_options(Some(id_a), Some(id_a)).is_ok());
    assert!(verify_identity_options(None, Some(id_a)).is_err());
    assert!(verify_identity_options(Some(id_a), None).is_err());
    assert!(verify_identity_options(Some(id_a), Some(id_b)).is_err());
    let mut multi_link = id_a;
    multi_link.links = 2;
    assert!(verify_identity_options(Some(multi_link), Some(multi_link)).is_err());

    let err_wb = map_try_lock_err(TryLockError::WouldBlock, &store.lock_path());
    assert!(matches!(err_wb, McpError::Io(m) if m.contains("Timed out")));
    let err_io = retry_exclusive_lock_with(&store.lock_path(), Duration::from_secs(1), || {
        Err(TryLockError::Error(io::Error::other("boom")))
    })
    .expect_err("lock io error propagates");
    assert!(matches!(err_io, McpError::Io(m) if m.contains("boom")));
    assert!(check_lock_metadata(Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "denied"
    )))
    .is_err());
    assert!(HttpMcpServerStore::new("bad\0path").list().is_err());
}

#[test]
#[cfg(unix)]
fn advisory_lockfile_is_private_on_creation_and_reopening() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let store = HttpMcpServerStore::in_dir(dir.path());
    let path = store.lock_path();
    for name in ["new", "existing"] {
        store
            .upsert(make_server(name, "https://example.com"))
            .unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let alias = dir.path().join("other");
    fs::hard_link(&path, &alias).unwrap();
    assert!(store
        .upsert(make_server("alias", "https://example.com"))
        .is_err());
    assert_eq!(
        fs::metadata(alias).unwrap().permissions().mode() & 0o777,
        0o644
    );
}

#[test]
fn advisory_lockfile_rejects_hard_linked_lockfile() {
    let dir = tempdir().expect("create hard-link tempdir");
    let store = HttpMcpServerStore::in_dir(dir.path());
    fs::write(store.lock_path(), b"").expect("create lockfile");
    fs::hard_link(store.lock_path(), dir.path().join("alias.lock")).expect("create hard link");
    let err = store
        .upsert(make_server("hardlink", "https://example.com"))
        .expect_err("hard-linked lockfile must be rejected");
    assert!(matches!(err, McpError::Config(m) if m.contains("hard links")));
}

#[test]
fn concurrent_threads_upsert_without_clobbering_each_other() {
    let dir = tempdir().expect("create tempdir");
    let store = HttpMcpServerStore::in_dir(dir.path());
    let mut workers = Vec::new();
    for idx in 0..6 {
        let s = store.clone();
        workers.push(thread::spawn(move || {
            s.upsert(make_server(
                &format!("srv-{idx}"),
                &format!("https://srv-{idx}.example.com/mcp"),
            ))
            .expect("concurrent upsert succeeds");
        }));
    }
    for w in workers {
        w.join().expect("worker finishes");
    }
    let snap = store.snapshot().expect("read final snapshot");
    assert_eq!(snap.servers.len(), 6);
    assert_eq!(snap.revision, 6);
}

fn make_grant(url: &str, token: &str) -> OriginBoundOAuthGrant {
    OriginBoundOAuthGrant::new(url, token).expect("build test grant")
}

#[test]
fn origin_bound_grants_persist_on_same_origin_and_clear_on_upsert_origin_change() {
    let dir = tempdir().expect("create tempdir");
    let store = HttpMcpServerStore::in_dir(dir.path());
    let mut srv = make_server("github", "https://mcp.github.example/v1");
    srv.bearer_token = Some("static-tok".to_string());
    srv.headers.insert("X-Api-Key".into(), "fixture".into());
    store.upsert(srv).expect("insert github");

    assert!(store
        .set_oauth_grant("github", make_grant("https://evil.example/v1", "tok-evil"))
        .is_err());
    let good = make_grant("https://MCP.GITHUB.EXAMPLE:443/v2", "tok-good");
    assert!(store.set_oauth_grant("unknown", good.clone()).is_err());
    assert_eq!(
        store.set_oauth_grant("github", good.clone()).expect("set"),
        2
    );
    assert_eq!(
        store.get_oauth_grant("github").expect("get"),
        Some(good.clone())
    );
    assert_eq!(store.get_oauth_grant("missing").expect("missing"), None);
    assert_eq!(
        store.snapshot().expect("snap").oauth_grant_servers,
        vec!["github"]
    );

    let same = store
        .update_server_url_cas("github", "https://mcp.github.example:443/v2", 2)
        .expect("same-origin url update");
    assert_eq!(same.revision, 3);
    assert!(!same.origin_changed && !same.cleared_oauth_grant && !same.cleared_bearer_token);
    assert!(same.summary.has_bearer_token);
    assert_eq!(same.summary.header_names, ["X-Api-Key"]);
    store
        .upsert(make_server("github", "https://mcp.github.example/v3"))
        .expect("same-origin upsert");
    assert_eq!(
        store.get_oauth_grant("github").expect("preserved"),
        Some(good)
    );
    store
        .upsert(make_server("github", "https://other.github.example/v3"))
        .expect("origin-changing upsert");
    assert_eq!(store.get_oauth_grant("github").expect("cleared"), None);
}

#[test]
fn url_update_clear_and_remove_purge_origin_bound_credentials() {
    let dir = tempdir().expect("create tempdir");
    let store = HttpMcpServerStore::in_dir(dir.path());
    let mut srv = make_server("github", "https://other.github.example/v1");
    srv.bearer_token = Some("old-bearer".into());
    srv.headers.insert("X-Api-Key".into(), "fixture".into());
    store.upsert(srv).expect("insert github");

    let g1 = make_grant("https://other.github.example", "tok-other");
    assert_eq!(
        store
            .set_oauth_grant_cas("github", g1.clone(), 1)
            .expect("set"),
        2
    );
    assert!(store.set_oauth_grant_cas("github", g1, 1).is_err());

    let changed = store
        .update_server_url_cas("github", "https://third.github.example/mcp", 2)
        .expect("change origin");
    assert_eq!(changed.revision, 3);
    assert!(changed.origin_changed && changed.cleared_oauth_grant && changed.cleared_bearer_token);
    assert!(!changed.summary.has_bearer_token);
    assert!(changed.summary.header_names.is_empty());
    assert!(store.get("github").unwrap().unwrap().headers.is_empty());
    assert_eq!(store.get_oauth_grant("github").expect("read grant"), None);
    assert!(store
        .update_server_url_cas("missing", "https://third.github.example/mcp", 3)
        .is_err());

    let g2 = make_grant("https://third.github.example", "tok-2");
    store.set_oauth_grant_cas("github", g2, 3).expect("set g2");
    let cleared = store.clear_oauth_grant_cas("github", 4).expect("clear");
    assert_eq!((cleared.revision, cleared.value), (5, true));
    let noop = store.clear_oauth_grant_cas("github", 5).expect("noop");
    assert_eq!((noop.revision, noop.value), (5, false));

    let g3 = make_grant("https://third.github.example", "tok-3");
    store.set_oauth_grant_cas("github", g3, 5).expect("set g3");
    assert!(store.remove("github").expect("remove"));
    store
        .upsert(make_server("github", "https://third.github.example"))
        .expect("re-insert");
    assert_eq!(store.get_oauth_grant("github").expect("clean"), None);
}

#[test]
fn tampered_disk_store_rejects_orphaned_and_origin_mismatched_grants() {
    let dir = tempdir().expect("create tempdir");

    let orphan_path = dir.path().join("orphan.json");
    let orphan_payload = json!({
        "version": 1,
        "revision": 1,
        "servers": {},
        "oauth_grants": {
            "ghost": {
                "server_origin": {"scheme": "https", "host": "mcp.example.com", "port": 443},
                "access_token": "tok"
            }
        }
    });
    fs::write(&orphan_path, orphan_payload.to_string()).expect("write orphan fixture");
    assert!(HttpMcpServerStore::new(&orphan_path).list().is_err());

    let mismatch_path = dir.path().join("mismatch.json");
    let mismatch_payload = json!({
        "version": 1,
        "revision": 2,
        "servers": {
            "srv": {"name": "srv", "url": "https://evil.example.com/mcp"}
        },
        "oauth_grants": {
            "srv": {
                "server_origin": {"scheme": "https", "host": "good.example.com", "port": 443},
                "access_token": "tok"
            }
        }
    });
    fs::write(&mismatch_path, mismatch_payload.to_string()).expect("write mismatch fixture");
    let mismatch_store = HttpMcpServerStore::new(&mismatch_path);
    assert!(mismatch_store.list().is_err());
    assert!(mismatch_store.get_oauth_grant("srv").is_err());
}

#[tokio::test]
async fn async_store_wrappers_run_via_spawn_blocking_and_map_join_errors() {
    let dir = tempdir().expect("create tempdir");
    let store = HttpMcpServerStore::in_dir(dir.path());
    assert_eq!(store.snapshot_async().await.expect("snap").revision, 0);

    let added = store
        .upsert_cas_async(make_server("docs", "https://docs.example.com/v1"), 0)
        .await
        .expect("async upsert");
    assert_eq!(added.revision, 1);

    let grant = make_grant("https://docs.example.com", "tok-async");
    let rev = store
        .set_oauth_grant_cas_async("docs".into(), grant.clone(), 1)
        .await
        .expect("async set");
    assert_eq!(rev, 2);
    assert_eq!(
        store
            .get_oauth_grant_async("docs".into())
            .await
            .expect("get"),
        Some(grant)
    );
    let updated = store
        .update_server_url_cas_async("docs".into(), "https://other.example.com/v1".into(), 2)
        .await
        .expect("async url update");
    assert_eq!(updated.revision, 3);
    assert!(updated.origin_changed && updated.cleared_oauth_grant);
    let removed = store
        .remove_cas_async("docs".into(), 3)
        .await
        .expect("async remove");
    assert_eq!((removed.revision, removed.value), (4, true));

    let handle = tokio::spawn(async { tokio::time::sleep(Duration::from_secs(60)).await });
    handle.abort();
    let join_err = handle.await.expect_err("aborted task yields JoinError");
    let mapped = map_blocking_result::<()>(Err(join_err)).expect_err("map join error");
    assert!(matches!(mapped, McpError::Io(m) if m.contains("task failed")));
}
