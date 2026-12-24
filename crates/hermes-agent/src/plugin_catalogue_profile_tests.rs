//! A refresh may finish after its profile changes.

use super::*;

// Change the selected profile only after the request reaches the server.
async fn delayed_refresh(
    home: &Path,
    change: impl Fn(&Path) + Send + Sync + 'static,
) -> Result<Refreshed, AgentError> {
    let cache = cache_path(home);
    let home = home.to_owned();
    let server = MockServer::start().await;
    let (uri, host) = local(&server);
    Mock::given(method("GET"))
        .and(path("/catalog.json"))
        .respond_with(move |_: &wiremock::Request| {
            change(&home);
            ResponseTemplate::new(200).set_body_string(body())
        })
        .expect(1)
        .mount(&server)
        .await;
    let origin = Origin {
        url: &format!("{uri}/catalog.json"),
        hosts: &[host.as_str()],
        loopback_http: true,
    };
    refresh_from(&cache, &origin).await
}

#[tokio::test]
async fn delayed_refresh_does_not_recreate_a_moved_home() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("work");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("sentinel"), "original").unwrap();
    let moved = tmp.path().join("moved");
    let result = delayed_refresh(&home, |p| {
        std::fs::rename(p, p.with_file_name("moved")).unwrap()
    })
    .await;
    assert!(matches!(result, Err(AgentError::Io(_))));
    assert!(!home.exists());
    assert!(moved.join("sentinel").is_file());
    assert!(!moved.join("cache").exists());
}

#[tokio::test]
async fn delayed_refresh_refuses_a_removed_home() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("work");
    std::fs::create_dir(&home).unwrap();
    let result = delayed_refresh(&home, |p| std::fs::remove_dir(p).unwrap()).await;
    assert!(matches!(result, Err(AgentError::Io(_))));
    assert!(!home.exists());
}

#[tokio::test]
async fn delayed_refresh_refuses_a_replacement_home() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("work");
    std::fs::create_dir(&home).unwrap();
    let result = delayed_refresh(&home, |p| {
        std::fs::rename(p, p.with_file_name("moved")).unwrap();
        std::fs::create_dir(p).unwrap();
    })
    .await;
    assert!(matches!(result, Err(AgentError::Io(_))));
    assert!(!home.join("cache").exists());
    assert!(!tmp.path().join("moved/cache").exists());
}

// Windows cannot rename a directory with an open handle below it.
fn replace_parent_preserving_cache(parent: &Path) {
    let child = parent.join("cache");
    let held = parent.with_file_name("held");
    std::fs::rename(&child, &held).unwrap();
    std::fs::rename(parent, parent.with_file_name("moved")).unwrap();
    std::fs::create_dir(parent).unwrap();
    std::fs::rename(held, child).unwrap();
}

#[tokio::test]
async fn delayed_refresh_refuses_a_new_home_even_if_the_cache_is_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("work");
    std::fs::create_dir_all(home.join("cache")).unwrap();
    std::fs::write(cache_path(&home), "original").unwrap();
    let result = delayed_refresh(&home, replace_parent_preserving_cache).await;
    assert!(
        matches!(result, Err(AgentError::Io(message)) if message.contains("directory changed"))
    );
    assert_eq!(
        std::fs::read_to_string(cache_path(&home)).unwrap(),
        "original"
    );
}

#[tokio::test]
async fn delayed_refresh_stops_at_the_home_even_when_it_is_named_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("parent/cache");
    std::fs::create_dir_all(&home).unwrap();
    delayed_refresh(&home, |p| {
        // Only the directory above the home changes identity.
        replace_parent_preserving_cache(p.parent().unwrap());
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(cache_path(&home)).unwrap(), body());
}

#[tokio::test]
async fn delayed_refresh_preserves_a_replacement_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    std::fs::create_dir(home.join("cache")).unwrap();
    let result = delayed_refresh(home, |p| {
        std::fs::rename(p.join("cache"), p.join("old")).unwrap();
        std::fs::create_dir(p.join("cache")).unwrap();
        std::fs::write(cache_path(p), "replacement").unwrap();
    })
    .await;
    assert!(matches!(result, Err(AgentError::Io(_))));
    assert_eq!(
        std::fs::read_to_string(cache_path(home)).unwrap(),
        "replacement"
    );
    assert!(home.join("old").read_dir().unwrap().next().is_none());
}

#[tokio::test]
async fn delayed_refresh_refuses_a_home_that_appeared_during_first_use() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("work");
    let result = delayed_refresh(&home, |p| std::fs::create_dir(p).unwrap()).await;
    assert!(matches!(result, Err(AgentError::Io(_))));
    assert!(!home.join("cache").exists());
}

#[tokio::test]
async fn delayed_refresh_allows_first_use_and_ordinary_replacement() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("work");
    delayed_refresh(&home, |_| {}).await.unwrap();
    assert_eq!(std::fs::read_to_string(cache_path(&home)).unwrap(), body());
    std::fs::write(cache_path(&home), "old").unwrap();
    delayed_refresh(&home, |_| {}).await.unwrap();
    assert_eq!(std::fs::read_to_string(cache_path(&home)).unwrap(), body());
}

#[tokio::test]
async fn delayed_refresh_ignores_a_yaml_only_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("work");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.with_extension("yaml"), "name: work\n").unwrap();
    delayed_refresh(&home, |p| {
        std::fs::rename(p.with_extension("yaml"), p.with_file_name("moved.yaml")).unwrap();
    })
    .await
    .unwrap();
    assert!(tmp.path().join("moved.yaml").is_file());
    assert_eq!(std::fs::read_to_string(cache_path(&home)).unwrap(), body());
}
