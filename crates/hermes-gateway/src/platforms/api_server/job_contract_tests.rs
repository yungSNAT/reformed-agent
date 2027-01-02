// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use hermes_cron::{FileJobPersistence, JobPersistence};

#[test]
fn api_job_delivery_targets_roundtrip_with_canonical_names() {
    for (wire_name, target, alias) in [
        ("origin", DeliverTarget::Origin, None),
        ("local", DeliverTarget::Local, None),
        ("inbox", DeliverTarget::Inbox, None),
        ("telegram", DeliverTarget::Telegram, None),
        ("discord", DeliverTarget::Discord, None),
        ("slack", DeliverTarget::Slack, None),
        ("email", DeliverTarget::Email, None),
        ("whatsapp", DeliverTarget::WhatsApp, None),
        ("signal", DeliverTarget::Signal, None),
        ("matrix", DeliverTarget::Matrix, None),
        ("mattermost", DeliverTarget::Mattermost, None),
        ("google_chat", DeliverTarget::GoogleChat, None),
        ("line", DeliverTarget::Line, None),
        ("irc", DeliverTarget::Irc, None),
        ("whatsapp_cloud", DeliverTarget::WhatsAppCloud, None),
        ("dingtalk", DeliverTarget::DingTalk, None),
        ("feishu", DeliverTarget::Feishu, None),
        ("wecom", DeliverTarget::WeCom, None),
        ("weixin", DeliverTarget::Weixin, Some("wechat")),
        (
            "bluebubbles",
            DeliverTarget::BlueBubbles,
            Some("blue_bubbles"),
        ),
        ("sms", DeliverTarget::Sms, None),
        (
            "homeassistant",
            DeliverTarget::HomeAssistant,
            Some("home_assistant"),
        ),
        ("ntfy", DeliverTarget::Ntfy, None),
    ] {
        assert_eq!(target.name(), wire_name);
        for name in std::iter::once(wire_name).chain(alias) {
            let input = serde_json::json!(format!(" {} ", name.to_ascii_uppercase()));
            let deliver = parse_api_deliver_config(Some(&input))
                .unwrap_or_else(|error| panic!("{name}: {error}"))
                .expect("delivery target");
            assert_eq!(deliver.target, target, "{name}");
            assert!(deliver.platform.is_none());
        }
    }
}

#[tokio::test]
async fn api_job_routes_report_invalid_bodies_and_missing_jobs() {
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let missing_path = "/api/jobs/aabbccddeeff";

    for (method, path) in [("POST", "/api/jobs"), ("PATCH", missing_path)] {
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 1\r\n\r\n{{"
        );
        let response = state.roundtrip(raw, None).await;
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request"),
            "{response}"
        );
        let error = &json_body(&response)["error"];
        assert_eq!(error["type"], "invalid_request_error");
        assert!(error["message"]
            .as_str()
            .unwrap()
            .starts_with("Invalid request:"));
    }

    let response = state
        .roundtrip(
            json_request("PATCH", missing_path, serde_json::json!([])),
            None,
        )
        .await;
    assert!(
        response.starts_with("HTTP/1.1 400 Bad Request"),
        "{response}"
    );
    assert_eq!(
        json_body(&response)["error"]["message"],
        "Request body must be an object"
    );

    let response = state
        .roundtrip(
            json_request(
                "POST",
                "/api/jobs",
                serde_json::json!({
                    "name": "Invalid fixture schedule",
                    "schedule": "invalid fixture schedule",
                    "prompt": "Fixture only"
                }),
            ),
            None,
        )
        .await;
    assert!(
        response.starts_with("HTTP/1.1 400 Bad Request"),
        "{response}"
    );
    assert_eq!(
        json_body(&response)["error"]["type"],
        "invalid_request_error"
    );

    for (method, path) in [
        ("DELETE", missing_path),
        ("POST", "/api/jobs/aabbccddeeff/pause"),
        ("POST", "/api/jobs/aabbccddeeff/resume"),
        ("POST", "/api/jobs/aabbccddeeff/run"),
    ] {
        let response = state.roundtrip(empty_request(method, path), None).await;
        assert!(response.starts_with("HTTP/1.1 404 Not Found"), "{response}");
        assert_eq!(
            json_body(&response)["error"]["message"],
            "Job not found: aabbccddeeff"
        );
    }

    let store = FileJobPersistence::with_dir(state._cron_dir.path().join("cron"));
    assert!(store.load_jobs().await.unwrap().is_empty());
}

#[tokio::test]
async fn api_job_invalid_creates_do_not_leave_a_job_record() {
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);

    for (field, value, expected) in [
        ("name", serde_json::json!(" "), "name is required"),
        ("name", serde_json::json!("é".repeat(201)), "200 characters"),
        ("schedule", serde_json::json!(" "), "schedule is required"),
        (
            "schedule",
            serde_json::json!("invalid fixture schedule"),
            "Invalid cron schedule expression",
        ),
        ("prompt", serde_json::json!(" "), "prompt is required"),
        (
            "prompt",
            serde_json::json!("é".repeat(5001)),
            "5000 characters",
        ),
        (
            "repeat",
            serde_json::json!(0),
            "repeat must be greater than zero",
        ),
        (
            "deliver",
            serde_json::json!(44),
            "deliver must be a string or object",
        ),
        (
            "deliver",
            serde_json::json!({}),
            "deliver.target is required",
        ),
        (
            "deliver",
            serde_json::json!({"target": "other"}),
            "Unknown deliver target",
        ),
    ] {
        let mut body = serde_json::json!({
            "name": "fixture task",
            "schedule": "0 * * * *",
            "prompt": "Collect the fixture report.",
            "enabled": false
        });
        body[field] = value;
        let response = state
            .roundtrip(json_request("POST", "/api/jobs", body), None)
            .await;
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request"),
            "{response}"
        );
        let body = json_body(&response);
        let message = body["error"]["message"]
            .as_str()
            .expect("reported validation error");
        assert!(message.contains(expected), "{field}: {message}");
    }
    let response = state
        .roundtrip(empty_request("GET", "/api/jobs?include_disabled=yes"), None)
        .await;
    assert_eq!(json_body(&response)["jobs"], serde_json::json!([]));
    let store = FileJobPersistence::with_dir(state._cron_dir.path().join("cron"));
    assert!(store.load_jobs().await.unwrap().is_empty());
}

#[tokio::test]
async fn api_job_rejected_updates_leave_the_saved_configuration_intact() {
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let created = state
        .roundtrip(
            json_request(
                "POST",
                "/api/jobs",
                serde_json::json!({
                    "name": " Local fixture ",
                    "schedule": "0 * * * *",
                    "prompt": "Fixture only",
                    "deliver": {"target": " WeChat ", "recipient": " fixture-recipient "},
                    "enabled": false,
                    "repeat": 3,
                    "skills": [" fixture-skill ", " "],
                    "script": " fixture-script ",
                    "no_agent": true
                }),
            ),
            None,
        )
        .await;
    assert!(created.starts_with("HTTP/1.1 200 OK"), "{created}");
    let created = json_body(&created);
    let job = &created["job"];
    assert_eq!(job["name"], "Local fixture");
    assert_eq!(
        job["deliver"],
        serde_json::json!({"target": "weixin", "platform": "fixture-recipient"})
    );
    assert_eq!(job["skills"], serde_json::json!(["fixture-skill"]));
    assert_eq!(job["script"], "fixture-script");
    assert_eq!(job["no_agent"], true);
    assert_eq!(job["enabled"], false);
    let path = format!("/api/jobs/{}", job["id"].as_str().unwrap());

    for (field, value, expected) in [
        ("name", serde_json::json!("é".repeat(201)), "200 characters"),
        (
            "prompt",
            serde_json::json!("x".repeat(5001)),
            "5000 characters",
        ),
        ("schedule", serde_json::json!(" "), "schedule is required"),
        (
            "schedule",
            serde_json::json!("invalid fixture schedule"),
            "Invalid cron schedule expression",
        ),
        (
            "repeat",
            serde_json::json!("two"),
            "repeat must be an integer",
        ),
        (
            "repeat",
            serde_json::json!(0),
            "repeat must be greater than zero",
        ),
        (
            "repeat",
            serde_json::json!(u64::from(u32::MAX) + 1),
            "repeat is too large",
        ),
        (
            "skills",
            serde_json::json!("fixture-skill"),
            "skills must be an array",
        ),
    ] {
        let mut body = serde_json::json!({"name": "Must not persist"});
        body[field] = value;
        let response = state
            .roundtrip(json_request("PATCH", &path, body), None)
            .await;
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request"),
            "{response}"
        );
        let error = json_body(&response);
        let message = error["error"]["message"]
            .as_str()
            .expect("reported validation error");
        assert!(message.contains(expected), "{field}: {message}");
    }
    let saved = state.roundtrip(empty_request("GET", &path), None).await;
    assert_eq!(json_body(&saved)["job"], *job);
    let store = FileJobPersistence::with_dir(state._cron_dir.path().join("cron"));
    let persisted = store.load_jobs().await.unwrap();
    let [saved_job] = persisted.as_slice() else {
        panic!("expected one persisted job");
    };
    assert_eq!(api_cron_job_body(saved_job), *job);

    let response = state
        .roundtrip(
            json_request(
                "PATCH",
                &path,
                serde_json::json!({
                    "schedule": "15 * * * *",
                    "prompt": " Updated fixture ",
                    "deliver": "local",
                    "skills": null,
                    "repeat": null,
                    "enabled": false,
                    "script": null,
                    "no_agent": false
                }),
            ),
            None,
        )
        .await;
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    let patched = json_body(&response);
    assert_eq!(patched["job"]["schedule"], "15 * * * *");
    assert_eq!(patched["job"]["prompt"], "Updated fixture");
    assert_eq!(patched["job"]["deliver"], "local");
    assert_eq!(patched["job"]["enabled"], false);
    assert_eq!(patched["job"]["no_agent"], false);
    for field in ["skills", "repeat", "script"] {
        assert!(patched["job"][field].is_null());
    }
}

#[tokio::test]
async fn api_job_storage_failure_preserves_existing_jobs_and_allows_retry() {
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let cron_dir = state._cron_dir.path().join("cron");
    let saved_dir = state._cron_dir.path().join("saved-cron");
    let first = serde_json::json!({
        "name": "Original fixture",
        "schedule": "0 * * * *",
        "prompt": "Summarise the fixture",
        "enabled": false,
    });
    let created = state
        .roundtrip(json_request("POST", "/api/jobs", first.clone()), None)
        .await;
    assert!(created.starts_with("HTTP/1.1 200 "), "{created}");
    let original = json_body(&created)["job"].clone();
    let path = format!("/api/jobs/{}", original["id"].as_str().unwrap());

    std::fs::rename(&cron_dir, &saved_dir).expect("preserve the fixture records");
    std::fs::write(&cron_dir, "fixture path is temporarily unavailable").unwrap();
    let mut second = first;
    second["name"] = serde_json::json!("New fixture");
    let update = serde_json::json!({"name": "Updated fixture"});
    for (method, endpoint, body) in [
        ("POST", "/api/jobs", second.clone()),
        ("PATCH", path.as_str(), update.clone()),
    ] {
        let denied = state
            .roundtrip(json_request(method, endpoint, body), None)
            .await;
        assert!(denied.starts_with("HTTP/1.1 502 "), "{denied}");
        assert_eq!(json_body(&denied)["error"]["type"], "internal_error");
    }
    let listed = state
        .roundtrip(empty_request("GET", "/api/jobs?include_disabled=yes"), None)
        .await;
    assert_eq!(json_body(&listed)["jobs"], serde_json::json!([original]));

    std::fs::remove_file(&cron_dir).unwrap();
    std::fs::rename(&saved_dir, &cron_dir).unwrap();
    let persistence = FileJobPersistence::with_dir(cron_dir);
    let persisted = persistence.load_jobs().await.unwrap();
    assert_eq!(persisted.len(), 1);
    assert_eq!(api_cron_job_body(&persisted[0]), original);

    let updated = state
        .roundtrip(json_request("PATCH", &path, update), None)
        .await;
    assert!(updated.starts_with("HTTP/1.1 200 "), "{updated}");
    let updated_job = json_body(&updated)["job"].clone();
    assert_eq!(updated_job["id"], original["id"]);
    assert_eq!(updated_job["name"], "Updated fixture");
    let saved = state
        .roundtrip(json_request("POST", "/api/jobs", second), None)
        .await;
    assert!(saved.starts_with("HTTP/1.1 200 "), "{saved}");
    let saved_job = json_body(&saved)["job"].clone();
    assert_ne!(saved_job["id"], original["id"]);
    assert_eq!(saved_job["name"], "New fixture");
    let persisted = persistence.load_jobs().await.unwrap();
    assert_eq!(persisted.len(), 2);
    for expected in [updated_job, saved_job] {
        let stored = persisted
            .iter()
            .find(|job| expected["id"] == job.id)
            .unwrap();
        assert_eq!(api_cron_job_body(stored), expected);
    }
}

#[tokio::test]
async fn api_job_patch_enables_a_paused_job_and_persists_delivery() {
    let (tx, mut rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let created = state
        .roundtrip(
            json_request(
                "POST",
                "/api/jobs",
                serde_json::json!({
                    "name": "Paused fixture",
                    "schedule": "0 * * * *",
                    "prompt": "Summarise the fixture",
                    "enabled": false,
                }),
            ),
            None,
        )
        .await;
    assert!(created.starts_with("HTTP/1.1 200 OK"), "{created}");
    let created = json_body(&created);
    let job = &created["job"];
    assert_eq!(job["enabled"], false);
    assert!(job["next_run"].is_null());
    let id = job["id"].as_str().expect("job id");
    let path = format!("/api/jobs/{id}");

    let updated = state
        .roundtrip(
            json_request(
                "PATCH",
                &path,
                serde_json::json!({
                    "enabled": true,
                    "schedule": "15 * * * *",
                    "deliver": {"type": " Matrix ", "chat_id": " fixture-room "},
                    "repeat": 4,
                    "skills": [" daily-summary ", " "],
                }),
            ),
            None,
        )
        .await;
    assert!(updated.starts_with("HTTP/1.1 200 OK"), "{updated}");
    let updated = json_body(&updated);
    let job = &updated["job"];
    assert_eq!(job["id"], id);
    assert_eq!(job["enabled"], true);
    assert_eq!(job["schedule"], "15 * * * *");
    assert!(job["next_run"].is_string());
    assert_eq!(job["repeat"], 4);
    assert_eq!(job["skills"], serde_json::json!(["daily-summary"]));
    assert_eq!(
        job["deliver"],
        serde_json::json!({"target": "matrix", "platform": "fixture-room"})
    );
    let saved = state.roundtrip(empty_request("GET", &path), None).await;
    assert!(saved.starts_with("HTTP/1.1 200 OK"), "{saved}");
    assert_eq!(json_body(&saved)["job"], *job);
    let store = FileJobPersistence::with_dir(state._cron_dir.path().join("cron"));
    let persisted = store.load_jobs().await.expect("persisted job");
    let [saved_job] = persisted.as_slice() else {
        panic!("expected one persisted job");
    };
    assert_eq!(api_cron_job_body(saved_job), *job);
    assert_eq!(rx.try_recv().unwrap_err(), mpsc::error::TryRecvError::Empty);
}

#[test]
fn a_completed_job_maps_to_conflict_not_a_server_error() {
    let (status, body) = cron_error_to_http(CronError::JobCompleted("job-1".into()));
    assert_eq!((status.code, status.reason), (409, "Conflict"));
    assert_eq!(body["error"]["type"], "conflict_error");
    assert_eq!(body["error"]["code"], "409");
    assert_eq!(body["error"]["message"], "Job has already completed: job-1");
}

#[tokio::test]
async fn a_paused_job_maps_to_conflict_and_pause_twice_route_returns_409() {
    let (status, body) = cron_error_to_http(CronError::JobPaused("job-1".into()));
    assert_eq!((status.code, status.reason), (409, "Conflict"));
    assert_eq!(body["error"]["type"], "conflict_error");
    assert_eq!(body["error"]["code"], "409");
    assert_eq!(body["error"]["message"], "Job is paused: job-1");

    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let job = CronJob::new("0 9 * * *", "check");
    let job_id = state.cron_scheduler.create_job(job).await.expect("create");
    let pause_path = format!("/api/jobs/{job_id}/pause");

    let first = state.roundtrip(empty_request("POST", &pause_path), None).await;
    assert!(first.starts_with("HTTP/1.1 200 OK"), "{first}");

    let second = state.roundtrip(empty_request("POST", &pause_path), None).await;
    assert!(second.starts_with("HTTP/1.1 409 Conflict"), "{second}");
    let err = &json_body(&second)["error"];
    assert_eq!(err["type"], "conflict_error");
    assert_eq!(err["code"], "409");
    assert_eq!(err["message"], format!("Job is paused: {job_id}"));
}

fn sample_create_request() -> ApiCronJobCreateRequest {
    serde_json::from_value(serde_json::json!({
        "name": "daily",
        "schedule": "0 9 * * *",
        "prompt": "check",
    }))
    .expect("create request")
}

fn assert_http_err(
    got: (HttpStatus, serde_json::Value),
    want_code: u16,
    want_reason: &str,
    want_type: &str,
) {
    let (status, body) = got;
    assert_eq!((status.code, status.reason), (want_code, want_reason));
    assert_eq!(body["error"]["code"], want_code.to_string());
    assert_eq!(body["error"]["type"], want_type);
}

#[test]
fn validate_api_cron_create_preserves_500_server_errors() {
    let cfg_err =
        validate_api_cron_create_with_config::<String>(sample_create_request(), Err("bad".into()))
            .unwrap_err();
    assert_http_err(cfg_err, 500, "Internal Server Error", "server_error");

    let mut empty_cfg = hermes_config::GatewayConfig::default();
    empty_cfg
        .platform_toolsets
        .insert("cron".to_string(), vec!["cronjob".to_string()]);
    let empty_err =
        validate_api_cron_create_with_config::<String>(sample_create_request(), Ok(empty_cfg))
            .unwrap_err();
    assert_http_err(empty_err, 500, "Internal Server Error", "server_error");
}

#[test]
fn validate_api_cron_create_keeps_400_validation_errors_and_fields() {
    let bad_payloads = [
        serde_json::json!({"schedule": "0 9 * * *", "prompt": "hi"}),
        serde_json::json!({"name": "a".repeat(201), "schedule": "0 9 * * *", "prompt": "hi"}),
        serde_json::json!({"name": "ok", "prompt": "hi"}),
        serde_json::json!({"name": "ok", "schedule": "0 9 * * *", "prompt": "b".repeat(5001)}),
        serde_json::json!({"name": "ok", "schedule": "0 9 * * *"}),
        serde_json::json!({"name": "ok", "schedule": "0 9 * * *", "prompt": "hi", "repeat": 0}),
        serde_json::json!({
            "name": "ok",
            "schedule": "0 9 * * *",
            "prompt": "hi",
            "deliver": "bogus",
        }),
    ];
    for payload in bad_payloads {
        let req: ApiCronJobCreateRequest = serde_json::from_value(payload).unwrap();
        let err = validate_api_cron_create_with_config::<String>(
            req,
            Ok(hermes_config::GatewayConfig::default()),
        )
        .unwrap_err();
        assert_http_err(err, 400, "Bad Request", "invalid_request_error");
    }

    let full_req: ApiCronJobCreateRequest = serde_json::from_value(serde_json::json!({
        "name": " paused ",
        "schedule": " 0 9 * * * ",
        "script": " echo hi ",
        "skills": [" s1 ", " "],
        "no_agent": true,
        "enabled": false,
    }))
    .unwrap();
    let job = validate_api_cron_create_with_config::<String>(
        full_req,
        Ok(hermes_config::GatewayConfig::default()),
    )
    .ok()
    .expect("valid paused job");
    assert_eq!(job.name.as_deref(), Some("paused"));
    assert_eq!(job.status, JobStatus::Paused);
    assert_eq!(job.skills, Some(vec!["s1".to_string()]));
    assert_eq!(job.script.as_deref(), Some("echo hi"));
    assert!(job.no_agent);
}

async fn run_empty_scope_create_child(flag: &str, test_name: &str) {
    let home = tempfile::tempdir().expect("tempdir");
    tokio::fs::write(
        home.path().join("config.yaml"),
        "platform_toolsets:\n  cron:\n    - cronjob\n",
    )
    .await
    .expect("write config");
    let mut child = tokio::process::Command::new(std::env::current_exe().expect("exe"));
    child
        .env_clear()
        .env(flag, "1")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("HERMES_HOME", home.path())
        .envs(Some("SystemRoot").zip(std::env::var_os("SystemRoot")))
        .envs(Some("LLVM_PROFILE_FILE").zip(std::env::var_os("LLVM_PROFILE_FILE")))
        .kill_on_drop(true)
        .args(["--exact", test_name]);
    let output = tokio::time::timeout(Duration::from_secs(15), child.output())
        .await
        .expect("child timeout")
        .expect("child run");
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
        "{output:?}"
    );
}

#[tokio::test]
async fn api_jobs_create_route_returns_500_on_empty_tool_scope() {
    const CHILD_FLAG: &str = "HERMES_API_JOB_EMPTY_SCOPE_CHILD";
    const TEST_NAME: &str =
        "platforms::api_server::tests::api_jobs_create_route_returns_500_on_empty_tool_scope";
    if std::env::var_os(CHILD_FLAG).is_none() {
        run_empty_scope_create_child(CHILD_FLAG, TEST_NAME).await;
        return;
    }
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let body = serde_json::json!({
        "name": "daily",
        "schedule": "0 9 * * *",
        "prompt": "check",
    });
    let response = state
        .roundtrip(json_request("POST", "/api/jobs", body), None)
        .await;
    assert!(
        response.starts_with("HTTP/1.1 500 Internal Server Error"),
        "{response}"
    );
    assert_eq!(json_body(&response)["error"]["code"], "500");
    assert_eq!(json_body(&response)["error"]["type"], "server_error");
}
