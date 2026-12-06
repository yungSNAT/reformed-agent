use super::*;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn storage_from(yaml: &str) -> XaiImagineStorage {
    let image_gen: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    XaiImagineStorage::from_image_gen_config(Some(&image_gen))
}

fn plan_from(yaml: &str) -> Result<Option<XaiStoragePlan>, String> {
    storage_from(yaml).plan
}

fn stored(public_url: bool, expires_after: Option<u64>) -> Result<Option<XaiStoragePlan>, String> {
    Ok(Some(XaiStoragePlan {
        public_url,
        expires_after,
    }))
}

/// Storage and public links are off unless asked for, and a malformed
/// section above the settings leaves them off.
#[test]
fn xai_storage_is_off_without_settings() {
    assert_eq!(
        XaiImagineStorage::from_image_gen_config(None).plan,
        Ok(None)
    );
    for yaml in [
        "{}",
        "xai: 3",
        "xai: {storage: [1]}",
        "provider: xai",
        "xai: {storage: {enabled: ~, public_url: null}}",
        "xai: {storage: {enabled: false, public_url: true}}",
    ] {
        assert_eq!(plan_from(yaml), Ok(None), "{yaml}");
    }
    // A public link needs storage, so asking for one turns storage on;
    // `enabled: true` alone stores privately.
    assert_eq!(
        plan_from("xai: {storage: {public_url: true, expires_after: never}}"),
        stored(true, None)
    );
    assert_eq!(
        plan_from("xai: {storage: {enabled: true, expires_after: 3600}}"),
        stored(false, Some(3600))
    );
}

/// `enabled` and `public_url` take a YAML boolean or one of the words for
/// one; every other scalar, list or map is refused, never read as a default.
#[test]
fn xai_storage_flags_accept_only_clear_words() {
    for (flag, expected) in [
        ("true", true),
        ("True", true),
        ("FALSE", false),
        ("false", false),
        ("yes", true),
        ("'NO'", false),
        ("on", true),
        ("' Off '", false),
        ("Enabled", true),
        ("disabled", false),
    ] {
        let enabled = format!("xai: {{storage: {{enabled: {flag}, expires_after: 86400}}}}");
        let expected_enabled = if expected {
            stored(false, Some(86400))
        } else {
            Ok(None)
        };
        assert_eq!(plan_from(&enabled), expected_enabled, "enabled: {flag}");
        let public = format!("xai: {{storage: {{public_url: {flag}, expires_after: 86400}}}}");
        let expected_public = if expected {
            stored(true, Some(86400))
        } else {
            Ok(None)
        };
        assert_eq!(plan_from(&public), expected_public, "public_url: {flag}");
    }

    for flag in [
        "0",
        "1",
        "'0'",
        "'1'",
        "0.0",
        "1.5",
        "-1",
        ".nan",
        "disable",
        "flase",
        "y",
        "n",
        "''",
        "'  '",
        "[true]",
        "{on: 1}",
        "!custom true",
    ] {
        // An unclear `enabled` beside a public link is refused, not stored.
        let enabled = format!(
            "xai: {{storage: {{enabled: {flag}, public_url: true, expires_after: never}}}}"
        );
        assert_eq!(
            plan_from(&enabled),
            Err(flag_refusal("enabled")),
            "enabled: {flag}"
        );
        // An unclear `public_url` is refused even with storage off.
        let public = format!("xai: {{storage: {{enabled: false, public_url: {flag}}}}}");
        assert_eq!(
            plan_from(&public),
            Err(flag_refusal("public_url")),
            "public_url: {flag}"
        );
    }
}

/// `expires_after` takes whole seconds from 3600 to 2592000 or exactly
/// `never`; everything else is refused, not defaulted or clamped, and
/// leaving it out with storage on is refused too.
#[test]
fn xai_storage_expiry_accepts_only_seconds_in_range_or_never() {
    for (ttl, expected) in [
        ("3600", Some(3600)),
        ("86400", Some(86400)),
        ("2592000", Some(2_592_000)),
        ("'7200'", Some(7200)),
        ("+3600", Some(3600)),
        ("0xE10", Some(3600)),
        ("never", None),
    ] {
        let yaml = format!("xai: {{storage: {{enabled: true, expires_after: {ttl}}}}}");
        assert_eq!(plan_from(&yaml), stored(false, expected), "{ttl}");
    }

    for ttl in [
        "1h",
        "90m",
        "'3600.0'",
        "3600.0",
        "3.6e3",
        "'1.5'",
        "true",
        "false",
        "[3600]",
        "{seconds: 3600}",
        "-3600",
        "0",
        "'0'",
        "1",
        "3599",
        "2592001",
        // Unquoted, one more than this fails to parse config.yaml at all,
        // which leaves storage off.
        "18446744073709551615",
        "'99999999999999999999999999'",
        "' 3600 '",
        "'+3600'",
        "'03600'",
        "03600",
        "3_600",
        "Never",
        "NEVER",
        "' never '",
        "permanent",
        "forever",
        "none",
        "''",
        ".nan",
        ".inf",
        "!custom 3600",
    ] {
        let yaml = format!("xai: {{storage: {{enabled: true, expires_after: {ttl}}}}}");
        assert_eq!(plan_from(&yaml), Err(expiry_refusal()), "{ttl}");
        // Refused with storage off too: a present setting is never ignored.
        let off = format!("xai: {{storage: {{enabled: false, expires_after: {ttl}}}}}");
        assert_eq!(plan_from(&off), Err(expiry_refusal()), "off: {ttl}");
    }
    assert!(serde_yaml::from_str::<serde_yaml::Value>(
        "xai: {storage: {public_url: true, expires_after: 18446744073709551616}}"
    )
    .is_err());

    for yaml in [
        "xai: {storage: {public_url: true}}",
        "xai: {storage: {enabled: true}}",
        "xai: {storage: {enabled: true, expires_after: ~}}",
    ] {
        assert_eq!(plan_from(yaml), Err(retention_unset()), "{yaml}");
    }
}

#[test]
fn xai_storage_plan_errors_reach_the_call_as_tool_errors() {
    let storage = storage_from("xai: {storage: {enabled: on}}");
    assert_eq!(
        storage.plan().unwrap_err().to_string(),
        ToolError::ExecutionFailed(retention_unset()).to_string()
    );
    let off = storage_from("{}");
    assert_eq!(off.plan().unwrap(), None);
}

#[test]
fn xai_storage_request_options_follow_the_plan() {
    let public = stored(true, None).unwrap().unwrap().request_options();
    assert_eq!(public["public_url"], true);
    assert!(public.get("expires_after").is_none());
    assert!(is_storage_filename(&public["filename"]), "{public}");
    assert_eq!(public.as_object().unwrap().len(), 2);

    let expiring = stored(false, Some(86400))
        .unwrap()
        .unwrap()
        .request_options();
    assert_eq!(expiring["public_url"], false);
    assert_eq!(expiring["expires_after"], 86400);
    assert_eq!(expiring.as_object().unwrap().len(), 3);
}

/// The refusal when storage is on and `expires_after` is left out.
fn retention_unset() -> String {
    "image_gen.xai.storage.expires_after must be set when storage is on: a number of seconds \
     from 3600 (1 hour) to 2592000 (30 days), or `never` to keep images with no expiry. \
     Nothing was sent."
        .to_string()
}

fn expiry_refusal() -> String {
    "image_gen.xai.storage.expires_after must be a whole number of seconds from 3600 (1 hour) \
     to 2592000 (30 days), with no sign, spaces or decimal point, or exactly `never` to keep \
     images with no expiry. Nothing was sent."
        .to_string()
}

fn flag_refusal(key: &str) -> String {
    format!(
        "image_gen.xai.storage.{key} must be true or false (yes/no, on/off and enabled/disabled \
         also work), or left out. Nothing was sent."
    )
}

fn is_storage_filename(name: &Value) -> bool {
    let pattern = regex::Regex::new(r"^hermes-xai-image-\d{8}-\d{6}-[0-9a-f]{8}\.png$").unwrap();
    name.as_str().is_some_and(|name| pattern.is_match(name))
}

/// The notice describes the plan: a public link only when one is asked for,
/// and the expiry or its absence.
#[test]
fn xai_storage_notice_matches_the_plan() {
    let public = stored(true, None).unwrap().unwrap().notice_text();
    for part in [
        "This request asks xAI to keep the image and give it a public link that anyone with the \
         link can open.",
        "Kept with no expiry, as `image_gen.xai.storage.expires_after: never` asks.",
        "`image_gen.xai.storage.public_url: false`",
        "`image_gen.xai.storage.enabled: false` and restart",
    ] {
        assert!(public.contains(part), "{part}: {public}");
    }

    let private = stored(false, Some(86400)).unwrap().unwrap().notice_text();
    assert!(
        private.contains(
            "This request asks xAI to keep the image in your xAI file storage, with no public \
             link."
        ),
        "{private}"
    );
    assert!(!private.contains("anyone"), "{private}");
    assert!(!private.contains("public_url"), "{private}");

    for (seconds, retention) in [
        (86400, "Kept for about 1 day."),
        (172800, "Kept for about 2 days."),
        (43200, "Kept for about 0.5 days."),
        (129600, "Kept for about 1.5 days."),
        (2592000, "Kept for about 30 days."),
        (3600, "Kept for about 0.0416667 days."),
    ] {
        let notice = stored(false, Some(seconds)).unwrap().unwrap().notice_text();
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
            && options.as_object().unwrap().len() == 3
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

/// A deliberate public link, expiring or explicitly permanent, sends exactly
/// those options, and the notice says so.
#[tokio::test]
async fn xai_generation_with_public_url_requests_a_public_link() {
    for (ttl, expected, retention) in [
        ("86400", json!(86400), "Kept for about 1 day."),
        ("never", Value::Null, "Kept with no expiry"),
    ] {
        let server = MockServer::start().await;
        let home = tempfile::tempdir().unwrap();
        let backend = storage_backend(
            &server,
            home.path(),
            &format!("xai: {{storage: {{public_url: true, expires_after: {ttl}}}}}"),
        );
        Mock::given(method("POST"))
            .and(path("/v1/images/generations"))
            .and(move |req: &Request| {
                let options = storage_options(req);
                options["public_url"] == true
                    && options.get("expires_after").cloned().unwrap_or(Value::Null) == expected
                    && options.as_object().unwrap().len() == 2 + usize::from(!expected.is_null())
            })
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{"file_output": {"public_url": "https://images.fixture.invalid/a.png"}}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let output: Value =
            serde_json::from_str(&backend.generate(prompt_request("Fixture")).await.unwrap())
                .unwrap();
        assert_eq!(output["public_url"], "https://images.fixture.invalid/a.png");
        let notice = output["storage_notice"].as_str().unwrap();
        assert!(
            notice.contains("a public link that anyone with the link can open")
                && notice.contains(retention),
            "{ttl}: {notice}"
        );
        server.verify().await;
    }
}

/// Storage on with no retention chosen is refused before anything is sent,
/// for a public link and for private storage, generation and edit alike.
#[tokio::test]
async fn xai_storage_without_a_chosen_retention_sends_nothing() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    for yaml in [
        "xai: {storage: {public_url: true}}",
        "xai: {storage: {enabled: true}}",
        "xai: {storage: {enabled: true, public_url: true, expires_after: ~}}",
    ] {
        let backend = storage_backend(&server, home.path(), yaml);
        let mut edit = prompt_request("Edit the fixture");
        edit.image_url = Some("https://images.fixture.invalid/source.png".into());
        for request in [prompt_request("Fixture"), edit] {
            let message = backend.generate(request).await.unwrap_err().to_string();
            assert!(message.contains(&retention_unset()), "{yaml}: {message}");
        }
    }
    assert!(server.received_requests().await.unwrap().is_empty());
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
    assert!(message.contains(&expiry_refusal()), "{message}");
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

/// A storage setting that is present but not one of its accepted forms
/// refuses the call before anything is sent: it never falls back to a
/// default that stores, publishes or keeps the image longer.
#[tokio::test]
async fn xai_storage_unclear_settings_send_nothing() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    for (yaml, setting) in [
        (
            "xai: {storage: {enabled: 0, public_url: true, expires_after: never}}",
            "enabled",
        ),
        (
            "xai: {storage: {enabled: disable, public_url: true, expires_after: never}}",
            "enabled",
        ),
        (
            "xai: {storage: {enabled: flase, public_url: true, expires_after: 86400}}",
            "enabled",
        ),
        (
            "xai: {storage: {public_url: 1, expires_after: 86400}}",
            "public_url",
        ),
        (
            "xai: {storage: {enabled: true, public_url: maybe, expires_after: 86400}}",
            "public_url",
        ),
        (
            "xai: {storage: {public_url: true, expires_after: 1h}}",
            "expires_after",
        ),
        (
            "xai: {storage: {public_url: true, expires_after: '3600.0'}}",
            "expires_after",
        ),
        (
            "xai: {storage: {public_url: true, expires_after: 2592001}}",
            "expires_after",
        ),
        (
            "xai: {storage: {enabled: true, expires_after: [3600]}}",
            "expires_after",
        ),
        (
            "xai: {storage: {public_url: true, expires_after: ' Never '}}",
            "expires_after",
        ),
    ] {
        let backend = storage_backend(&server, home.path(), yaml);
        let message = backend
            .generate(prompt_request("Fixture"))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            message.contains(&format!("image_gen.xai.storage.{setting} must be"))
                && message.ends_with("Nothing was sent."),
            "{yaml}: {message}"
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

/// The storage notice is logged before each request leaves, so the user is
/// told what xAI is asked to keep even when the call then fails.
#[tokio::test]
async fn xai_storage_notice_is_logged_before_the_request_is_sent() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let log_path = home.path().join("notice.log");
    let subscriber = tracing_subscriber::fmt()
        .with_writer(std::sync::Mutex::new(
            std::fs::File::create(&log_path).unwrap(),
        ))
        .with_ansi(false)
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    let logged_at_send = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = logged_at_send.clone();
    let log = log_path.clone();
    Mock::given(method("POST"))
        .respond_with(move |req: &Request| {
            seen.lock()
                .unwrap()
                .push(std::fs::read_to_string(&log).unwrap());
            if req.url.path().ends_with("/edits") {
                ResponseTemplate::new(500)
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "data": [{"file_output": {"public_url": "https://images.fixture.invalid/a.png"}}]
                }))
            }
        })
        .expect(2)
        .mount(&server)
        .await;
    let backend = storage_backend(
        &server,
        home.path(),
        "xai: {storage: {public_url: true, expires_after: 86400}}",
    );
    backend.generate(prompt_request("Fixture")).await.unwrap();
    let mut edit = prompt_request("Edit the fixture");
    edit.image_url = Some("https://images.fixture.invalid/source.png".into());
    backend.generate(edit).await.unwrap_err();

    let notice = "This request asks xAI to keep the image and give it a public link that \
                  anyone with the link can open. Kept for about 1 day.";
    let logged = logged_at_send.lock().unwrap().clone();
    assert_eq!(logged.len(), 2);
    for (sent_before, log) in logged.iter().enumerate() {
        assert_eq!(log.matches(notice).count(), sent_before + 1, "{log}");
    }
    server.verify().await;
}
