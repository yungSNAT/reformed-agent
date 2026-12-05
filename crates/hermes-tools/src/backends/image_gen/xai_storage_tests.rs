use super::*;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn storage_from(yaml: &str, home: &Path) -> XaiImagineStorage {
    let image_gen: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    XaiImagineStorage::from_image_gen_config(Some(&image_gen), home)
}

#[test]
fn xai_storage_settings_coerce_values_as_upstream_does() {
    let home = Path::new("fixture-home");
    let defaults = XaiImagineStorage::from_image_gen_config(None, home);
    assert!(defaults.enabled && defaults.public_url);
    assert_eq!(defaults.expires_after, Ok(None));
    assert_eq!(
        defaults.notice_marker,
        home.join("state").join("image_gen_xai_storage_notice_seen")
    );
    for yaml in ["xai: 3", "xai: {storage: [1]}", "provider: xai"] {
        assert_eq!(storage_from(yaml, home), defaults, "{yaml}");
    }

    for (flag, expected) in [
        ("false", false),
        ("' Off '", false),
        ("disabled", false),
        ("'0'", false),
        ("'YES'", true),
        ("enabled", true),
        ("maybe", true),
        ("0", true),
        ("~", true),
    ] {
        let yaml = format!("xai: {{storage: {{enabled: {flag}, public_url: {flag}}}}}");
        let storage = storage_from(&yaml, home);
        assert_eq!(
            (storage.enabled, storage.public_url),
            (expected, expected),
            "{flag}"
        );
    }

    let day = 24 * 60 * 60;
    for (ttl, expected) in [
        ("~", None),
        ("0", None),
        ("-5", None),
        ("0.9", None),
        ("' Never '", None),
        ("permanent", None),
        ("''", None),
        ("'-99999999999999999999999999999999999999999'", None),
        ("3600", Some(3600)),
        ("' 7200 '", Some(7200)),
        ("99999999", Some(30 * day)),
        (
            "'99999999999999999999999999999999999999999'",
            Some(30 * day),
        ),
        ("18446744073709551615", Some(30 * day)),
        ("'two days'", Some(2 * day)),
        ("'1.5'", Some(2 * day)),
        ("true", Some(2 * day)),
        ("false", None),
        ("[3600]", Some(2 * day)),
        (".nan", Some(2 * day)),
    ] {
        let yaml = format!("xai: {{storage: {{expires_after: {ttl}}}}}");
        assert_eq!(
            storage_from(&yaml, home).expires_after,
            Ok(expected),
            "{ttl}"
        );
    }
    // xAI accepts 3600 seconds (1 hour) or more: a shorter expiry is refused,
    // not raised to the minimum behind the user's back.
    for ttl in ["1.9", "'+60'", "3599"] {
        let yaml = format!("xai: {{storage: {{expires_after: {ttl}}}}}");
        let message = storage_from(&yaml, home).expires_after.unwrap_err();
        assert!(
            message.contains("image_gen.xai.storage.expires_after")
                && message.contains("at least 3600 seconds"),
            "{ttl}: {message}"
        );
    }
}

#[test]
fn xai_storage_request_options_follow_the_settings() {
    let home = Path::new("fixture-home");
    let disabled = storage_from("xai: {storage: {enabled: false}}", home);
    assert_eq!(disabled.request_options().unwrap(), None);

    let permanent = XaiImagineStorage::from_image_gen_config(None, home)
        .request_options()
        .unwrap()
        .unwrap();
    assert_eq!(permanent["public_url"], true);
    assert!(permanent.get("expires_after").is_none());
    assert!(is_storage_filename(&permanent["filename"]), "{permanent}");

    let expiring = storage_from(
        "xai: {storage: {public_url: off, expires_after: 86400}}",
        home,
    )
    .request_options()
    .unwrap()
    .unwrap();
    assert_eq!(expiring["public_url"], false);
    assert_eq!(expiring["expires_after"], 86400);
    assert_eq!(expiring.as_object().unwrap().len(), 3);
}

fn is_storage_filename(name: &Value) -> bool {
    let pattern = regex::Regex::new(r"^hermes-xai-image-\d{8}-\d{6}-[0-9a-f]{8}\.png$").unwrap();
    name.as_str().is_some_and(|name| pattern.is_match(name))
}

#[test]
fn xai_storage_notice_shows_once_per_home_and_names_the_retention() {
    let home = tempfile::tempdir().unwrap();
    let storage = XaiImagineStorage::from_image_gen_config(None, home.path());
    let notice = storage.take_notice().unwrap();
    assert!(
        notice.contains("a public link that anyone with the link can open, with no expiry."),
        "{notice}"
    );
    assert!(
        notice.contains("`image_gen.xai.storage.enabled: false`"),
        "{notice}"
    );
    assert!(storage.notice_marker.is_file());
    assert_eq!(storage.take_notice(), None);

    let other_home = tempfile::tempdir().unwrap();
    let disabled = storage_from("xai: {storage: {enabled: false}}", other_home.path());
    assert_eq!(disabled.take_notice(), None);
    assert!(!disabled.notice_marker.exists());

    for (seconds, retention) in [
        (86400, "for about 1 day."),
        (172800, "for about 2 days."),
        (43200, "for about 0.5 days."),
        (129600, "for about 1.5 days."),
        (2592000, "for about 30 days."),
        (3600, "for about 0.0416667 days."),
    ] {
        let storage = storage_from(
            &format!("xai: {{storage: {{expires_after: {seconds}}}}}"),
            other_home.path(),
        );
        let notice = storage.notice_text().unwrap();
        assert!(notice.contains(retention), "{seconds}: {notice}");
    }

    // A marker that cannot be written shows the notice every time.
    let blocked = tempfile::tempdir().unwrap();
    std::fs::write(blocked.path().join("state"), b"not a directory").unwrap();
    let storage = XaiImagineStorage::from_image_gen_config(None, blocked.path());
    assert!(storage.take_notice().is_some());
    assert!(storage.take_notice().is_some());
}

fn storage_backend(server: &MockServer, home: &Path, yaml: &str) -> XaiImageGenBackend {
    let mut backend = XaiImageGenBackend::new(XaiImageGenConfig {
        api_key: Some("local-image-fixture".into()),
        base_url: format!("{}/v1", server.uri()),
        source: "env".into(),
        model: "fixture-image-model".into(),
        resolution: "1k".into(),
        output_dir: home.join("cache"),
        storage: storage_from(yaml, home),
    });
    backend.client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    backend
}

fn prompt_request(prompt: &str) -> ImageGenerateRequest {
    ImageGenerateRequest {
        prompt: prompt.into(),
        size: None,
        style: None,
        n: None,
        image_url: None,
        reference_image_urls: Vec::new(),
    }
}

#[tokio::test]
async fn xai_generation_and_edit_request_storage_and_report_the_notice_once() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let backend = storage_backend(
        &server,
        home.path(),
        "xai: {storage: {public_url: false, expires_after: 172800}}",
    );
    let public_url = format!("{}/public/image.png", server.uri());
    let has_storage = |req: &Request| {
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        let options = &body["storage_options"];
        is_storage_filename(&options["filename"])
            && options["public_url"] == false
            && options["expires_after"] == 172800
    };
    Mock::given(method("POST"))
        .and(path("/v1/images/generations"))
        .and(header("authorization", "Bearer local-image-fixture"))
        .and(has_storage)
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"file_output": {
                "public_url": public_url,
                "filename": "stored.png",
                "expires_at": "2026-12-08T00:00:00Z",
                "storage_error": "fixture warning"
            }}]
        })))
        .expect(2)
        .mount(&server)
        .await;
    let first: Value =
        serde_json::from_str(&backend.generate(prompt_request("Fixture")).await.unwrap()).unwrap();
    assert_eq!(first["image"], public_url);
    assert_eq!(first["storage_enabled"], true);
    let notice = first["storage_notice"].as_str().unwrap();
    assert!(
        notice.contains("(no public link), for about 2 days."),
        "{notice}"
    );
    assert_eq!(first["filename"], "stored.png");
    assert_eq!(first["expires_at"], "2026-12-08T00:00:00Z");
    assert_eq!(first["storage_error"], "fixture warning");
    assert!(first.get("public_url_error").is_none());

    let second: Value =
        serde_json::from_str(&backend.generate(prompt_request("Fixture")).await.unwrap()).unwrap();
    assert!(second.get("storage_notice").is_none());

    Mock::given(method("POST"))
        .and(path("/v1/images/edits"))
        .and(has_storage)
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"file_output": {"public_url": public_url}}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let mut edit = prompt_request("Edit the fixture");
    edit.image_url = Some("https://images.fixture.invalid/source.png".into());
    let edited: Value = serde_json::from_str(&backend.generate(edit).await.unwrap()).unwrap();
    assert_eq!(edited["image"], public_url);
    server.verify().await;
}

#[tokio::test]
async fn xai_generation_without_storage_sends_no_storage_options() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let backend = storage_backend(&server, home.path(), "xai: {storage: {enabled: no}}");
    Mock::given(method("POST"))
        .and(path("/v1/images/generations"))
        .and(|req: &Request| {
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            body.get("storage_options").is_none()
        })
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"file_output": {"public_url": "https://images.fixture.invalid/a.png"}}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let output: Value =
        serde_json::from_str(&backend.generate(prompt_request("Fixture")).await.unwrap()).unwrap();
    assert_eq!(output["storage_enabled"], false);
    assert!(output.get("storage_notice").is_none());
    assert!(!home.path().join("state").exists());
    server.verify().await;
}

/// The one-time notice is used up only by a request that succeeded, so a
/// failed first request leaves it for the first image actually generated.
#[tokio::test]
async fn a_failed_first_request_keeps_the_storage_notice() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let backend = storage_backend(&server, home.path(), "{}");
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500).set_body_string("busy"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"file_output": {"public_url": "https://images.fixture.invalid/a.png"}}]
        })))
        .mount(&server)
        .await;
    assert!(backend.generate(prompt_request("Fixture")).await.is_err());
    assert!(!backend.config.storage.notice_marker.exists());
    let output: Value =
        serde_json::from_str(&backend.generate(prompt_request("Fixture")).await.unwrap()).unwrap();
    assert!(output["storage_notice"].is_string(), "{output}");
}

/// An expiry xAI would refuse fails the call before anything is sent.
#[tokio::test]
async fn a_too_short_storage_expiry_fails_the_call_and_sends_nothing() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let backend = storage_backend(&server, home.path(), "xai: {storage: {expires_after: 60}}");
    let message = backend
        .generate(prompt_request("Fixture"))
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("at least 3600 seconds"), "{message}");
    assert!(server.received_requests().await.unwrap().is_empty());
}
