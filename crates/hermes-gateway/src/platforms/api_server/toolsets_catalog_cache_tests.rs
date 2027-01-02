// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use std::time::SystemTime;

fn load_home_config(home: &Path) -> hermes_config::GatewayConfig {
    let home_str = home.to_string_lossy();
    hermes_config::load_config_keeping_env(Some(home_str.as_ref())).unwrap_or_default()
}

fn find_toolset_entry<'a>(body: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    body["data"]
        .as_array()
        .expect("toolset data array")
        .iter()
        .find(|entry| entry["name"] == name)
        .unwrap_or_else(|| panic!("missing toolset {name}"))
}

#[test]
fn toolsets_catalog_cache_hits_when_aged_and_rebuilds_during_racy_mtime_window() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let config_path = tmp.path().join("config.yaml");
    std::fs::write(
        &config_path,
        "agent:\n  disabled_toolsets:\n    - browser\n",
    )
    .expect("write");
    let mtime = std::fs::metadata(&config_path)
        .expect("meta")
        .modified()
        .expect("mtime");

    let mut cache = ToolsetsCatalogCache::default();
    let load = || load_home_config(tmp.path());
    let racy_now = mtime + Duration::from_millis(500);
    let first = cache.get_or_load_at(tmp.path(), false, None, racy_now, load);
    assert_eq!(find_toolset_entry(&first.body, "browser")["enabled"], false);
    assert_eq!(cache.rebuilds, 1);

    // Within 2 s racy-mtime guard and future mtime: must rebuild even when unchanged.
    let _ = cache.get_or_load_at(tmp.path(), false, None, racy_now, load);
    let future_now = mtime - Duration::from_secs(1);
    let _ = cache.get_or_load_at(tmp.path(), false, None, future_now, load);
    assert_eq!(cache.rebuilds, 3);

    // Past 2 s racy-mtime guard: repeated reads hit the same cached Arc<String>.
    let safe_now = mtime + TOOLSETS_RACY_MTIME_GUARD + Duration::from_secs(1);
    let cached_http = Arc::clone(
        &cache
            .get_or_load_at(tmp.path(), false, None, safe_now, load)
            .http_response,
    );
    assert_eq!(cache.rebuilds, 3);
    for _ in 0..10 {
        let hit = cache.get_or_load_at(tmp.path(), false, None, safe_now, || {
            panic!("cache hit must not reload config")
        });
        assert!(Arc::ptr_eq(&hit.http_response, &cached_http));
    }
    assert_eq!(cache.rebuilds, 3);
}

#[test]
fn toolsets_catalog_cache_invalidates_on_file_create_edit_and_delete() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("mkdir home");
    let mut cache = ToolsetsCatalogCache::default();
    let now = SystemTime::now() + Duration::from_secs(30);
    let load = || load_home_config(&home);

    let empty_http = Arc::clone(
        &cache
            .get_or_load_at(&home, false, None, now, load)
            .http_response,
    );
    let empty_hit = cache.get_or_load_at(&home, false, None, now, || {
        panic!("missing files must hit cache")
    });
    assert!(Arc::ptr_eq(&empty_hit.http_response, &empty_http));
    assert_eq!(cache.rebuilds, 1);

    // Creating, editing, and deleting config.yaml each invalidate immediately.
    let cfg_path = home.join("config.yaml");
    std::fs::write(&cfg_path, "agent:\n  disabled_toolsets:\n    - web\n").expect("write");
    let created = cache.get_or_load_at(&home, false, None, now, load);
    assert_eq!(find_toolset_entry(&created.body, "web")["enabled"], false);
    assert_eq!(cache.rebuilds, 2);

    let updated_yaml = "agent:\n  disabled_toolsets:\n    - browser\n    - web\n";
    std::fs::write(&cfg_path, updated_yaml).expect("edit");
    let edited = cache.get_or_load_at(&home, false, None, now, load);
    assert_eq!(
        find_toolset_entry(&edited.body, "browser")["enabled"],
        false
    );
    assert_eq!(cache.rebuilds, 3);

    std::fs::remove_file(&cfg_path).expect("delete");
    let deleted = cache.get_or_load_at(&home, false, None, now, load);
    assert_eq!(find_toolset_entry(&deleted.body, "web")["enabled"], true);
    assert_eq!(cache.rebuilds, 4);
}

#[test]
fn toolsets_catalog_cache_invalidates_on_scope_and_managed_dir_changes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let other_home = tmp.path().join("other");
    let managed = tmp.path().join("managed");
    for dir in [&home, &other_home, &managed] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }

    let mut cache = ToolsetsCatalogCache::default();
    let now = SystemTime::now() + Duration::from_secs(30);
    let default_cfg = hermes_config::GatewayConfig::default;

    let _ = cache.get_or_load_at(&home, false, None, now, default_cfg);
    let _ = cache.get_or_load_at(&home, true, None, now, default_cfg);
    let _ = cache.get_or_load_at(&other_home, false, None, now, default_cfg);
    assert_eq!(cache.rebuilds, 3);

    let managed_cfg = managed.join("config.yaml");
    std::fs::write(
        &managed_cfg,
        "agent:\n  disabled_toolsets:\n    - browser\n",
    )
    .expect("write");
    let managed_now = std::fs::metadata(&managed_cfg)
        .expect("meta")
        .modified()
        .expect("mtime")
        + TOOLSETS_RACY_MTIME_GUARD
        + Duration::from_secs(5);
    let _ = cache.get_or_load_at(&home, false, Some(&managed), managed_now, default_cfg);
    assert_eq!(cache.rebuilds, 4);

    let _ = cache.get_or_load_at(&home, false, Some(&managed), managed_now, || {
        panic!("aged managed config must hit cache")
    });
    assert_eq!(cache.rebuilds, 4);
}

#[tokio::test]
async fn toolsets_async_endpoint_matches_sync_body_off_tokio_worker() {
    let async_http = toolsets_response_body_async().await.expect("join");
    assert!(async_http.starts_with("HTTP/1.1 200 OK\r\n"));
    let (_, raw_json) = async_http.split_once("\r\n\r\n").expect("http split");
    let parsed: serde_json::Value = serde_json::from_str(raw_json).expect("json");
    assert_eq!(parsed, toolsets_response_body());
}
