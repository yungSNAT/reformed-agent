use super::*;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn storage_from(yaml: &str) -> XaiImagineStorage {
    let image_gen: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    XaiImagineStorage::from_image_gen_config(Some(&image_gen))
}

#[test]
fn xai_storage_settings_coerce_values_as_upstream_does() {
    // Unlike upstream, storage and public links are off unless asked for.
    let defaults = XaiImagineStorage::from_image_gen_config(None);
    assert!(!defaults.enabled && !defaults.public_url);
    assert_eq!(defaults.expires_after, Ok(None));
    for yaml in ["xai: 3", "xai: {storage: [1]}", "provider: xai", "{}"] {
        assert_eq!(storage_from(yaml), defaults, "{yaml}");
    }

    for (flag, expected) in [
        ("false", false),
        ("' Off '", false),
        ("disabled", false),
        ("'0'", false),
        ("'YES'", true),
        ("enabled", true),
        ("maybe", false),
        ("0", false),
        ("~", false),
    ] {
        let yaml = format!("xai: {{storage: {{enabled: {flag}, public_url: {flag}}}}}");
        let storage = storage_from(&yaml);
        assert_eq!(
            (storage.enabled, storage.public_url),
            (expected, expected),
            "{flag}"
        );
    }
    // A public link needs storage, so asking for one turns storage on;
    // `enabled: true` alone stores privately.
    for (yaml, expected) in [
        ("xai: {storage: {public_url: true}}", (true, true)),
        ("xai: {storage: {enabled: true}}", (true, false)),
        (
            "xai: {storage: {enabled: false, public_url: true}}",
            (false, true),
        ),
    ] {
        let storage = storage_from(yaml);
        assert_eq!((storage.enabled, storage.public_url), expected, "{yaml}");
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
        assert_eq!(storage_from(&yaml).expires_after, Ok(expected), "{ttl}");
    }
    // xAI accepts 3600 seconds (1 hour) or more: a shorter expiry is refused,
    // not raised to the minimum behind the user's back.
    for ttl in ["1.9", "'+60'", "3599"] {
        let yaml = format!("xai: {{storage: {{expires_after: {ttl}}}}}");
        let message = storage_from(&yaml).expires_after.unwrap_err();
        assert!(
            message.contains("image_gen.xai.storage.expires_after")
                && message.contains("at least 3600 seconds"),
            "{ttl}: {message}"
        );
    }
}

#[test]
fn xai_storage_request_options_follow_the_settings() {
    for yaml in ["{}", "xai: {storage: {enabled: false, public_url: true}}"] {
        assert_eq!(
            storage_from(yaml).request_options().unwrap(),
            None,
            "{yaml}"
        );
    }

    let public = storage_from("xai: {storage: {public_url: true}}")
        .request_options()
        .unwrap()
        .unwrap();
    assert_eq!(public["public_url"], true);
    assert!(public.get("expires_after").is_none());
    assert!(is_storage_filename(&public["filename"]), "{public}");

    let expiring = storage_from("xai: {storage: {enabled: on, expires_after: 86400}}")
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

/// The notice describes the settings in force: a public link only when one
/// is made, the expiry or its absence, and nothing when storage is off.
#[test]
fn xai_storage_notice_matches_the_settings() {
    let public = storage_from("xai: {storage: {public_url: true}}")
        .notice_text()
        .unwrap();
    for part in [
        "xAI keeps this image and gives it a public link that anyone with the link can open.",
        "Kept with no expiry; set `image_gen.xai.storage.expires_after` (3600 seconds or more)",
        "`image_gen.xai.storage.public_url: false`",
        "`image_gen.xai.storage.enabled: false`",
    ] {
        assert!(public.contains(part), "{part}: {public}");
    }

    let private = storage_from("xai: {storage: {enabled: true}}")
        .notice_text()
        .unwrap();
    assert!(
        private.contains("xAI keeps this image in your xAI file storage, with no public link."),
        "{private}"
    );
    assert!(!private.contains("anyone"), "{private}");
    assert!(!private.contains("public_url"), "{private}");

    for yaml in ["{}", "xai: {storage: {enabled: false, public_url: true}}"] {
        assert_eq!(storage_from(yaml).notice_text(), None, "{yaml}");
    }

    for (seconds, retention) in [
        (86400, "Kept for about 1 day."),
        (172800, "Kept for about 2 days."),
        (43200, "Kept for about 0.5 days."),
        (129600, "Kept for about 1.5 days."),
        (2592000, "Kept for about 30 days."),
        (3600, "Kept for about 0.0416667 days."),
    ] {
        let notice = storage_from(&format!(
            "xai: {{storage: {{enabled: true, expires_after: {seconds}}}}}"
        ))
        .notice_text()
        .unwrap();
        assert!(notice.contains(retention), "{seconds}: {notice}");
    }
}

fn storage_backend(server: &MockServer, home: &Path, yaml: &str) -> XaiImageGenBackend {
    let mut backend = XaiImageGenBackend::new(XaiImageGenConfig {
        api_key: Some("local-image-fixture".into()),
        base_url: format!("{}/v1", server.uri()),
        source: "env".into(),
        model: "fixture-image-model".into(),
        resolution: "1k".into(),
        output_dir: home.join("cache"),
        storage: storage_from(yaml),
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

fn storage_options(req: &Request) -> Value {
    let body: Value = serde_json::from_slice(&req.body).unwrap();
    body.get("storage_options").cloned().unwrap_or(Value::Null)
}

#[tokio::test]
async fn xai_generation_and_edit_request_storage_and_report_the_notice_each_time() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let backend = storage_backend(
        &server,
        home.path(),
        "xai: {storage: {enabled: true, expires_after: 172800}}",
    );
    let stored_url = format!("{}/public/image.png", server.uri());
    let has_storage = |req: &Request| {
        let options = storage_options(req);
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
                "public_url": stored_url,
                "filename": "stored.png",
                "expires_at": "2026-12-08T00:00:00Z",
                "storage_error": "fixture warning"
            }}]
        })))
        .expect(2)
        .mount(&server)
        .await;
    for _ in 0..2 {
        let output: Value =
            serde_json::from_str(&backend.generate(prompt_request("Fixture")).await.unwrap())
                .unwrap();
        assert_eq!(output["image"], stored_url);
        assert_eq!(output["storage_enabled"], true);
        let notice = output["storage_notice"].as_str().unwrap();
        assert!(
            notice.contains("with no public link. Kept for about 2 days."),
            "{notice}"
        );
        assert_eq!(output["filename"], "stored.png");
        assert_eq!(output["expires_at"], "2026-12-08T00:00:00Z");
        assert_eq!(output["storage_error"], "fixture warning");
        assert!(output.get("public_url_error").is_none());
    }

    Mock::given(method("POST"))
        .and(path("/v1/images/edits"))
        .and(has_storage)
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"file_output": {"public_url": stored_url}}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let mut edit = prompt_request("Edit the fixture");
    edit.image_url = Some("https://images.fixture.invalid/source.png".into());
    let edited: Value = serde_json::from_str(&backend.generate(edit).await.unwrap()).unwrap();
    assert_eq!(edited["image"], stored_url);
    server.verify().await;
}

/// With no storage settings, or storage switched off, the request carries no
/// `storage_options`, so xAI is not asked to keep the image or publish it.
#[tokio::test]
async fn xai_generation_without_storage_sends_no_storage_options() {
    for yaml in ["{}", "xai: {storage: {enabled: no, public_url: true}}"] {
        let server = MockServer::start().await;
        let home = tempfile::tempdir().unwrap();
        let backend = storage_backend(&server, home.path(), yaml);
        Mock::given(method("POST"))
            .and(path("/v1/images/generations"))
            .and(|req: &Request| storage_options(req).is_null())
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{"file_output": {"public_url": "https://images.fixture.invalid/a.png"}}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let output: Value =
            serde_json::from_str(&backend.generate(prompt_request("Fixture")).await.unwrap())
                .unwrap();
        assert_eq!(output["storage_enabled"], false, "{yaml}");
        assert!(output.get("storage_notice").is_none(), "{yaml}");
        server.verify().await;
    }
}

/// `public_url: true` asks xAI for a public link, and the result says so.
#[tokio::test]
async fn xai_generation_with_public_url_requests_a_public_link() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let backend = storage_backend(&server, home.path(), "xai: {storage: {public_url: true}}");
    Mock::given(method("POST"))
        .and(path("/v1/images/generations"))
        .and(|req: &Request| {
            let options = storage_options(req);
            options["public_url"] == true && options.get("expires_after").is_none()
        })
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"file_output": {"public_url": "https://images.fixture.invalid/a.png"}}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let output: Value =
        serde_json::from_str(&backend.generate(prompt_request("Fixture")).await.unwrap()).unwrap();
    assert_eq!(output["public_url"], "https://images.fixture.invalid/a.png");
    assert!(output["storage_notice"]
        .as_str()
        .unwrap()
        .contains("a public link that anyone with the link can open"));
    server.verify().await;
}

/// xAI's minimum expiry is 3600 seconds: 3599 fails the call before anything
/// is sent, and 3600 is forwarded unchanged.
#[tokio::test]
async fn xai_storage_expiry_minimum_is_enforced_locally() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let short = storage_backend(
        &server,
        home.path(),
        "xai: {storage: {public_url: true, expires_after: 3599}}",
    );
    let message = short
        .generate(prompt_request("Fixture"))
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("at least 3600 seconds"), "{message}");
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("POST"))
        .and(path("/v1/images/generations"))
        .and(|req: &Request| storage_options(req)["expires_after"] == 3600)
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"file_output": {"public_url": "https://images.fixture.invalid/a.png"}}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let minimum = storage_backend(
        &server,
        home.path(),
        "xai: {storage: {public_url: true, expires_after: 3600}}",
    );
    minimum.generate(prompt_request("Fixture")).await.unwrap();
    server.verify().await;
}
