// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::cell::Cell;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{
    probe_brv_in_homes, resolve_brv_path_with, BrvCacheKey, BrvCacheSlot, BRV_MISS_CACHE_TTL,
};

fn key_for(path: &str, pathext: &str, home: PathBuf) -> BrvCacheKey {
    BrvCacheKey {
        path_env: Some(OsString::from(path)),
        pathext_env: Some(OsString::from(pathext)),
        homes: vec![home],
    }
}

#[test]
fn negative_cache_serves_repeated_misses_within_ttl_without_reprobing() {
    let cache: BrvCacheSlot = Mutex::new(None);
    let probes = Cell::new(0usize);
    let t0 = Instant::now();
    let home = PathBuf::from("missing-home");

    for offset_ms in 0..50u64 {
        let at = t0 + Duration::from_millis(offset_ms);
        let resolved =
            resolve_brv_path_with(&cache, key_for("p1", ".EXE", home.clone()), at, |_| {
                probes.set(probes.get() + 1);
                None
            });
        assert_eq!(resolved, None, "cached miss must remain None");
    }
    assert_eq!(probes.get(), 1, "50 calls within TTL should probe once");
}

#[test]
fn negative_cache_invalidates_immediately_when_any_key_field_changes() {
    let cache: BrvCacheSlot = Mutex::new(None);
    let probes = Cell::new(0usize);
    let t0 = Instant::now();
    let call = |path: &str, pathext: &str, home: &str| {
        resolve_brv_path_with(
            &cache,
            key_for(path, pathext, PathBuf::from(home)),
            t0,
            |_| {
                probes.set(probes.get() + 1);
                None
            },
        )
    };

    assert_eq!(call("p1", ".EXE", "h1"), None);
    assert_eq!(call("p1", ".EXE", "h1"), None);
    assert_eq!(probes.get(), 1);

    assert_eq!(call("p2", ".EXE", "h1"), None);
    assert_eq!(probes.get(), 2, "PATH change must re-probe immediately");

    assert_eq!(call("p2", ".CMD", "h1"), None);
    assert_eq!(probes.get(), 3, "PATHEXT change must re-probe immediately");

    assert_eq!(call("p2", ".CMD", "h2"), None);
    assert_eq!(probes.get(), 4, "homes change must re-probe immediately");
}

#[test]
fn late_install_in_home_is_picked_up_after_miss_ttl_expires() {
    let cache: BrvCacheSlot = Mutex::new(None);
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().to_path_buf();
    let t0 = Instant::now();
    let probes = Cell::new(0usize);

    let first = resolve_brv_path_with(&cache, key_for("", "", home.clone()), t0, |homes| {
        probes.set(probes.get() + 1);
        probe_brv_in_homes(homes)
    });
    assert_eq!(first, None);
    assert_eq!(probes.get(), 1);

    let installed = home.join(".brv-cli").join("bin").join("brv");
    std::fs::create_dir_all(installed.parent().expect("parent")).expect("create bin dir");
    std::fs::write(&installed, b"brv").expect("write fake brv");

    let within_ttl = resolve_brv_path_with(
        &cache,
        key_for("", "", home.clone()),
        t0 + BRV_MISS_CACHE_TTL - Duration::from_millis(1),
        |homes| {
            probes.set(probes.get() + 1);
            probe_brv_in_homes(homes)
        },
    );
    assert_eq!(within_ttl, None);
    assert_eq!(probes.get(), 1, "still within miss TTL");

    let after_ttl = resolve_brv_path_with(
        &cache,
        key_for("", "", home),
        t0 + BRV_MISS_CACHE_TTL,
        |homes| {
            probes.set(probes.get() + 1);
            probe_brv_in_homes(homes)
        },
    );
    assert_eq!(
        after_ttl.as_deref().map(std::path::Path::new),
        Some(installed.as_path())
    );
    assert_eq!(probes.get(), 2, "expired miss TTL must pick up new binary");
}

#[test]
fn negative_cache_recovers_from_poisoned_mutex_and_saturates_earlier_timestamp() {
    let cache = Arc::new(Mutex::new(None));
    let poison_ref = Arc::clone(&cache);
    let _ = std::thread::spawn(move || {
        let _guard = poison_ref.lock().expect("lock before panic");
        panic!("intentional cache poison");
    })
    .join();
    assert!(cache.is_poisoned(), "cache mutex should be poisoned");

    let t1 = Instant::now();
    let probes = Cell::new(0usize);
    assert_eq!(
        resolve_brv_path_with(&cache, key_for("p", ".EXE", PathBuf::from("h")), t1, |_| {
            probes.set(probes.get() + 1);
            None
        }),
        None
    );
    let earlier = t1.checked_sub(Duration::from_secs(1)).unwrap_or(t1);
    assert_eq!(
        resolve_brv_path_with(
            &cache,
            key_for("p", ".EXE", PathBuf::from("h")),
            earlier,
            |_| {
                probes.set(probes.get() + 1);
                None
            },
        ),
        None
    );
    assert_eq!(probes.get(), 1, "earlier instant saturates cleanly");
}
