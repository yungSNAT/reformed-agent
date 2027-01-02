// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Unit tests for the live-disk-validated skill slash-command snapshot cache.

use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use hermes_tools::skill_commands::SkillCommandResolverConfig;
use serde_json::{json, Map};
use tempfile::tempdir;

use super::*;

fn no_env() -> [Option<OsString>; 3] {
    [None, None, None]
}

fn resolver_config(roots: Vec<PathBuf>) -> SkillCommandResolverConfig {
    SkillCommandResolverConfig {
        roots,
        enabled: Vec::new(),
        disabled: Vec::new(),
        platform: Some(std::env::consts::OS.to_string()),
    }
}

fn write_skill(root: &Path, rel: &str, name: &str, desc: &str, body: &str) -> PathBuf {
    let dir = root.join(rel);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("SKILL.md");
    fs::write(
        &path,
        format!("---\nname: {name}\ndescription: {desc}\n---\n{body}\n"),
    )
    .unwrap();
    path
}

fn set_mtime(path: &Path, when: SystemTime) {
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(when).unwrap();
}

#[cfg(unix)]
fn link_dir(src: &Path, dst: &Path) {
    std::os::unix::fs::symlink(src, dst).unwrap();
}

#[cfg(windows)]
fn link_dir(src: &Path, dst: &Path) {
    std::os::windows::fs::symlink_dir(src, dst).unwrap();
}

#[cfg(unix)]
fn link_file(src: &Path, dst: &Path) {
    std::os::unix::fs::symlink(src, dst).unwrap();
}

#[cfg(windows)]
fn link_file(src: &Path, dst: &Path) {
    std::os::windows::fs::symlink_file(src, dst).unwrap();
}

#[test]
fn settled_hits_reuse_arc_and_add_delete_invalidate_immediately() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("skills");
    let alpha = write_skill(&root, "alpha", "alpha", "Alpha desc", "Alpha body.");
    set_mtime(&alpha, SystemTime::now() - Duration::from_secs(60));

    let cache = SkillSnapshotCache::new(4);
    let cfg = resolver_config(vec![root.clone()]);
    let now = SystemTime::now();

    let first = cache.get_with(&cfg, no_env(), now);
    let second = cache.get_with(&cfg, no_env(), now);
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.available.len(), 1);

    // Add a nested skill: must miss immediately.
    let nested = write_skill(&root, "team/beta", "beta", "Beta desc", "Beta body.");
    let after_add = cache.get_with(&cfg, no_env(), now);
    assert!(!Arc::ptr_eq(&first, &after_add));
    assert_eq!(after_add.available.len(), 2);

    // Delete the nested skill: must miss immediately.
    fs::remove_file(&nested).unwrap();
    let after_del = cache.get_with(&cfg, no_env(), now);
    assert!(!Arc::ptr_eq(&after_add, &after_del));
    assert_eq!(after_del.available.len(), 1);
}

#[test]
fn racy_same_tick_same_length_edit_invalidates_within_and_after_settle_window() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("skills");
    let skill = write_skill(&root, "alpha", "alpha", "Desc-11111", "Body-11111");
    let t0 = fs::metadata(&skill).unwrap().modified().unwrap();

    let cache = SkillSnapshotCache::new(4);
    let cfg = resolver_config(vec![root.clone()]);
    let first = cache.get_with(&cfg, no_env(), t0 + Duration::from_millis(50));
    assert_eq!(first.available[0].description, "Desc-11111");

    // Overwrite with exact same length and restore exact same mtime tick.
    let len_before = fs::metadata(&skill).unwrap().len();
    write_skill(&root, "alpha", "alpha", "Desc-22222", "Body-22222");
    set_mtime(&skill, t0);
    assert_eq!(fs::metadata(&skill).unwrap().len(), len_before);

    let edited = cache.get_with(&cfg, no_env(), t0 + Duration::from_millis(100));
    assert!(!Arc::ptr_eq(&first, &edited));
    assert_eq!(edited.available[0].description, "Desc-22222");

    // Repeat same-tick same-length edit, then query after the 2 s settle window.
    write_skill(&root, "alpha", "alpha", "Desc-33333", "Body-33333");
    set_mtime(&skill, t0);
    let settled_time = t0 + Duration::from_secs(5);
    let after_settle = cache.get_with(&cfg, no_env(), settled_time);
    assert!(!Arc::ptr_eq(&edited, &after_settle));
    assert_eq!(after_settle.available[0].description, "Desc-33333");

    // Subsequent settled read reuses the metadata-only cached entry.
    let settled_hit = cache.get_with(&cfg, no_env(), settled_time);
    assert!(Arc::ptr_eq(&after_settle, &settled_hit));
}

#[test]
fn hub_lock_revocation_and_unrevocation_invalidate_cache() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("skills");
    write_skill(&root, "evil", "evil", "Evil skill", "Do something.");
    let cache = SkillSnapshotCache::new(4);
    let cfg = resolver_config(vec![root.clone()]);
    let now = SystemTime::now();

    let clean = cache.get_with(&cfg, no_env(), now);
    assert_eq!(clean.available.len(), 1);
    assert!(clean.blocked.is_empty());

    let revoked_repo = include_str!("../../../../hermes-skills/src/revoked_repos.txt")
        .lines()
        .find(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .expect("revoked repo list has entries");
    let lock = root.join(".hub").join("lock.json");
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    fs::write(
        &lock,
        json!({
            "installed": [{
                "name": "evil",
                "source": "github",
                "identifier": revoked_repo,
                "install_path": "evil",
                "metadata": {}
            }]
        })
        .to_string(),
    )
    .unwrap();

    let revoked = cache.get_with(&cfg, no_env(), now);
    assert!(!Arc::ptr_eq(&clean, &revoked));
    assert!(revoked.available.is_empty());
    assert_eq!(revoked.blocked.len(), 1);

    fs::remove_file(&lock).unwrap();
    let restored = cache.get_with(&cfg, no_env(), now);
    assert!(!Arc::ptr_eq(&revoked, &restored));
    assert_eq!(restored.available.len(), 1);
}

#[test]
fn config_env_missing_root_and_reload_semantics_are_exact() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("absent-skills");
    let cache = SkillSnapshotCache::new(4);
    let mut cfg = resolver_config(vec![root.clone()]);
    let now = SystemTime::now();

    let empty_a = cache.get_with(&cfg, no_env(), now);
    let empty_b = cache.get_with(&cfg, no_env(), now);
    assert!(Arc::ptr_eq(&empty_a, &empty_b));

    fs::write(&root, "not a dir").unwrap();
    assert!(cache.get_with(&cfg, no_env(), now).available.is_empty());
    fs::remove_file(&root).unwrap();

    write_skill(&root, "alpha", "alpha", "Alpha", "Safe body.");
    let created = cache.get_with(&cfg, no_env(), now);
    assert!(!Arc::ptr_eq(&empty_a, &created));
    assert_eq!(created.available.len(), 1);

    cfg.disabled.push("alpha".to_string());
    assert!(cache.get_with(&cfg, no_env(), now).available.is_empty());
    cfg.disabled.clear();

    let env_off = [Some(OsString::from("off")), None, None];
    assert!(!Arc::ptr_eq(&created, &cache.get_with(&cfg, env_off, now)));

    let reloaded = cache.reload_with(&cfg, no_env(), now);
    assert!(!Arc::ptr_eq(&created, &reloaded));
    assert!(Arc::ptr_eq(&reloaded, &cache.get_with(&cfg, no_env(), now)));
}

#[test]
fn bounded_eviction_stale_generation_and_poison_recovery_work() {
    let tmp = tempdir().unwrap();
    let cache = SkillSnapshotCache::new(2);
    let now = SystemTime::now();
    let configs: Vec<_> = ["r1", "r2", "r3"]
        .into_iter()
        .map(|name| {
            let root = tmp.path().join(name);
            write_skill(&root, name, name, "Desc", "Body.");
            resolver_config(vec![root])
        })
        .collect();

    let s1 = cache.get_with(&configs[0], no_env(), now);
    let s2 = cache.get_with(&configs[1], no_env(), now);
    let _s3 = cache.get_with(&configs[2], no_env(), now);
    assert!(Arc::ptr_eq(
        &s2,
        &cache.get_with(&configs[1], no_env(), now)
    ));
    let s1_again = cache.get_with(&configs[0], no_env(), now);
    assert!(!Arc::ptr_eq(&s1, &s1_again));

    // Stale generation write-back is ignored cleanly.
    let mut store = CacheStore::new();
    let entry = CacheEntry {
        key: CacheKey::from_config(&configs[0], no_env()),
        fingerprint: capture_fingerprint(&configs[0].roots, now),
        snapshot: Arc::clone(&s1),
    };
    let bumped = store.invalidate_roots(&configs[0].roots);
    store.store(2, bumped.wrapping_sub(1), entry);
    assert!(store.entries.is_empty());

    // Poisoning the RwLock never panics subsequent reads or reloads.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = cache.store.write().unwrap();
        panic!("simulated writer panic");
    }));
    assert!(cache.store.is_poisoned());
    let recovered = cache.get_with(&configs[0], no_env(), now);
    assert!(Arc::ptr_eq(&s1_again, &recovered));
    assert!(!Arc::ptr_eq(
        &recovered,
        &cache.reload_with(&configs[0], no_env(), now)
    ));
}

#[test]
fn fingerprint_handles_symlinks_skipped_dirs_and_racy_helpers() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("skills");
    fs::create_dir_all(root.join(".hidden").join("ignored")).unwrap();
    fs::write(root.join(".hidden").join("ignored").join("SKILL.md"), "x").unwrap();
    fs::create_dir_all(root.join("node_modules").join("ignored")).unwrap();
    fs::write(
        root.join("node_modules").join("ignored").join("SKILL.md"),
        "x",
    )
    .unwrap();
    fs::create_dir_all(root.join("dir-named-skill").join("SKILL.md")).unwrap();
    fs::write(root.join("README.md"), "plain file").unwrap();

    let outside = tempdir().unwrap();
    let (target_a, target_b) = (outside.path().join("a"), outside.path().join("b"));
    write_skill(&target_a, "nested", "linked", "From A", "Body A.");
    write_skill(&target_b, "nested", "linked", "From B", "Body B.");

    let linked = root.join("linked");
    link_dir(&target_a, &linked);
    link_dir(&root, &root.join("cycle"));
    link_dir(&outside.path().join("missing"), &root.join("dangling"));
    let plain = outside.path().join("plain.txt");
    fs::write(&plain, "text").unwrap();
    link_file(&plain, &root.join("file-link"));
    fs::create_dir_all(root.join(".hub")).unwrap();
    link_file(&plain, &root.join(".hub").join("lock.json"));

    let now = SystemTime::now();
    let fp_a = capture_fingerprint(std::slice::from_ref(&root), now);
    #[cfg(windows)]
    fs::remove_dir(&linked).unwrap();
    #[cfg(unix)]
    fs::remove_file(&linked).unwrap();
    link_dir(&target_b, &linked);
    assert_ne!(fp_a, capture_fingerprint(std::slice::from_ref(&root), now));
}

#[test]
fn racy_and_walk_guard_helpers_cover_boundary_inputs() {
    let tmp = tempdir().unwrap();
    let now = SystemTime::now();
    assert!(is_racy(None, now));
    assert!(is_racy(Some(now + Duration::from_secs(10)), now));
    assert!(!is_racy(Some(now - Duration::from_secs(10)), now));
    assert!(sha256_file(&tmp.path().join("nope")).is_none());

    let plain = tmp.path().join("plain.txt");
    fs::write(&plain, "0123456789").unwrap();
    let meta = fs::metadata(&plain).unwrap();
    let capped = stamp_file(&plain, &meta, now, Some(4));
    assert_eq!(capped.content, ContentStamp::NotHashed);

    let mut stack = Vec::new();
    push_child_dirs(tmp.path(), MAX_WALK_DEPTH, None, &mut stack);
    push_child_dirs(&tmp.path().join("missing-dir"), 0, None, &mut stack);
    assert!(stack.is_empty());
}

#[test]
fn concurrent_eight_thread_lookups_and_gateway_handlers_share_fresh_snapshots() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("skills");
    let old = SystemTime::now() - Duration::from_secs(60);
    for i in 0..8 {
        let path = write_skill(&root, &format!("k{i}"), &format!("k{i}"), "Shared", "Body.");
        set_mtime(&path, old);
    }

    let cache = Arc::new(SkillSnapshotCache::new(8));
    let cfg = Arc::new(resolver_config(vec![root.clone()]));
    let now = SystemTime::now();
    let warm = cache.get_with(&cfg, no_env(), now);
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let (cache, cfg) = (Arc::clone(&cache), Arc::clone(&cfg));
            thread::spawn(move || cache.get_with(&cfg, no_env(), now))
        })
        .collect();
    for handle in handles {
        assert!(Arc::ptr_eq(&warm, &handle.join().unwrap()));
    }

    // Exercise process-global snapshot + reload + chat/slash handlers directly.
    let gw_cfg = hermes_config::GatewayConfig {
        home_dir: Some(tmp.path().to_string_lossy().into_owned()),
        ..Default::default()
    };
    let chat = crate::Chat::new(gw_cfg);
    let mut params = Map::new();
    params.insert("text".into(), json!("/k"));
    let completed = super::super::catalog::complete(&chat, &params).unwrap();
    assert_eq!(completed["items"].as_array().unwrap().len(), 8);
    let reloaded = super::super::skills_reload(&chat, &Map::new()).unwrap();
    assert!(reloaded["output"].as_str().unwrap().contains("available=8"));
}
