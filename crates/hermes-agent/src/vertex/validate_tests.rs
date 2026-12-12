use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::json;

use super::credentials::{
    authorized_user_from_info, cloud_sdk_adc_path_for, has_local_adc, load_service_account_file,
    parse_access_token, token_endpoint_error,
};
use super::metadata::{
    gcloud_config_project_with, gcloud_program, metadata_timeout, resolved_metadata_probe,
    resolved_metadata_root,
};
use super::validate::{
    check_metadata_mtls_mode, validate_metadata_host_authority, validate_metadata_ip_authority,
    validate_oauth_endpoint_url, validate_project_id, validate_region,
};
use super::*;

#[test]
fn pre_trim_project_region_and_mtls_validation_enforce_boundaries() {
    for bad_region in [
        "",
        " us-central1",
        "us-central1 ",
        "-us",
        "us-",
        "US-CENTRAL1",
        &"a".repeat(53),
    ] {
        assert!(validate_region(bad_region).is_err());
    }
    assert!(validate_region("global").is_ok());
    assert!(validate_region("us-central1").is_ok());

    for bad_proj in [
        "", " proj", "proj ", ".", "..", "a..b", ".proj", "proj:", "a/b",
    ] {
        assert!(validate_project_id(bad_proj).is_err());
    }
    assert!(validate_project_id(&"a".repeat(129)).is_err());
    assert!(validate_project_id("example.com:my-proj-1").is_ok());

    let hostile_mtls: EnvLookup =
        Arc::new(|k| (k == "GCE_METADATA_MTLS_MODE").then(|| "evil\r\nInject: header".to_string()));
    let err = check_metadata_mtls_mode(&hostile_mtls).unwrap_err();
    assert!(err.contains("GCE_METADATA_MTLS_MODE=custom requires mutual TLS"));
    assert!(!err.contains("Inject"));
}

#[test]
fn metadata_ip_authority_is_strictly_restricted() {
    let mut with_at = String::from("user");
    with_at.push('@');
    with_at.push_str("127.0.0.1");

    for ok_ip in ["169.254.169.254", "127.0.0.1:8080", "[::1]", "[::1]:8080"] {
        assert!(validate_metadata_ip_authority(ok_ip).is_ok());
    }
    for bad_ip in [
        "",
        " 127.0.0.1",
        "metadata.google.internal",
        "localhost",
        "10.0.0.1",
        "127.1",
        "[::ffff:127.0.0.1]",
        "%6cocalhost",
        &with_at,
        "127.0.0.1/path",
        "127.0.0.1:",
        "127.0.0.1:0",
        "127.0.0.1:080",
        "127.0.0.1:+80",
        "127.0.0.1:99999",
        "[::1",
        "[::1]extra",
    ] {
        assert!(validate_metadata_ip_authority(bad_ip).is_err());
    }
}

#[test]
fn metadata_host_authority_is_strictly_restricted() {
    let mut with_at = String::from("user");
    with_at.push('@');
    with_at.push_str("127.0.0.1");

    for ok_host in [
        "metadata.google.internal",
        "169.254.169.254",
        "127.0.0.1:9000",
        "[::1]:9000",
        "localhost:9000",
    ] {
        assert!(validate_metadata_host_authority(ok_host, "GCE_METADATA_HOST").is_ok());
    }
    for bad_host in [
        "evil.example",
        "metadata.google.internal.evil.com",
        "localhost.",
        "%6cocalhost",
        "10.0.0.1",
        &with_at,
        "localhost/escape",
    ] {
        assert!(validate_metadata_host_authority(bad_host, "GCE_METADATA_HOST").is_err());
    }
}

#[test]
fn oauth_endpoint_url_rejects_malformed_and_non_canonical_loopback() {
    let mut with_at = String::from("https://user");
    with_at.push('@');
    with_at.push_str("oauth2.googleapis.com/token");
    let mut triple_slash_at = String::from("https:///");
    triple_slash_at.push('@');
    triple_slash_at.push_str("oauth2.googleapis.com:0443/token");

    for ok in [
        "https://oauth2.googleapis.com/token",
        "http://127.0.0.1/token",
        "http://127.0.0.1:8080/token",
        "http://[::1]:8080/token",
        "http://localhost:8080/token",
    ] {
        assert!(validate_oauth_endpoint_url(ok).is_ok());
    }
    for bad in [
        "",
        " https://oauth2.googleapis.com/token",
        "https://oauth2.googleapis.com\\token",
        "https:/oauth2.googleapis.com/token",
        &triple_slash_at,
        &with_at,
        "https://127.1/token",
        "https://[::0:1]/token",
        "https://localhost./token",
        "https://%6cocalhost/token",
        "http://[::g]:8080/token",
        "https://oauth2.googleapis.com/token?q=1",
        "https://oauth2.googleapis.com/token#f",
        "http://oauth2.googleapis.com/token",
        "ftp://127.0.0.1/token",
    ] {
        assert!(validate_oauth_endpoint_url(bad).is_err());
    }
}

#[test]
fn metadata_defaults_and_clamps_work() {
    let empty_env: EnvLookup = Arc::new(|_| None);
    assert_eq!(
        resolved_metadata_root(&empty_env).unwrap().url.host_str(),
        Some("metadata.google.internal")
    );
    let (probe, retries) = resolved_metadata_probe(&empty_env).unwrap();
    assert_eq!(probe.url.host_str(), Some("169.254.169.254"));
    assert_eq!(retries, 3);
    assert_eq!(metadata_timeout(&empty_env), Duration::from_secs(3));
    let clamped_env: EnvLookup = Arc::new(|k| match k {
        "GCE_METADATA_TIMEOUT" => Some("999".into()),
        "GCE_METADATA_DETECT_RETRIES" => Some("99".into()),
        _ => None,
    });
    assert_eq!(metadata_timeout(&clamped_env), Duration::from_secs(30));
    assert_eq!(resolved_metadata_probe(&clamped_env).unwrap().1, 5);
}

#[test]
fn token_error_sanitization_and_expiry_parsing_work() {
    assert!(authorized_user_from_info(&json!({})).is_err());
    assert_eq!(
        token_endpoint_error(StatusCode::BAD_REQUEST, &json!({"error": "invalid_grant"})),
        "token endpoint rejected the request: invalid_grant"
    );
    assert_eq!(
        token_endpoint_error(
            StatusCode::BAD_REQUEST,
            &json!({"error": "invalid_grant", "error_description": "bad\r\nline"}),
        ),
        "token endpoint rejected the request: invalid_grant: badline"
    );
    assert_eq!(
        token_endpoint_error(StatusCode::BAD_GATEWAY, &json!({})),
        "token endpoint returned HTTP 502"
    );
    for no_cache in [
        json!({"access_token": "a"}),
        json!({"access_token": "a", "expires_in": -5}),
        json!({"access_token": "a", "expires_in": -1.5}),
    ] {
        assert!(parse_access_token(&no_cache).unwrap().expires_at.is_none());
    }
    assert!(
        parse_access_token(&json!({"access_token": "a", "expires_in": 3600.5}))
            .unwrap()
            .expires_at
            .is_some()
    );
}

#[test]
fn platform_paths_and_file_read_errors_work() {
    let empty_env: EnvLookup = Arc::new(|_| None);
    let _ = has_local_adc(&empty_env);
    let appdata: EnvLookup =
        Arc::new(|k| (k == "APPDATA").then(|| "C:\\Users\\test\\AppData".into()));
    assert!(cloud_sdk_adc_path_for(&appdata, true)
        .unwrap()
        .ends_with("application_default_credentials.json"));
    let drive: EnvLookup = Arc::new(|k| (k == "SystemDrive").then(|| "D:".into()));
    assert_eq!(
        cloud_sdk_adc_path_for(&drive, true).unwrap(),
        PathBuf::from("D:\\")
            .join("gcloud")
            .join("application_default_credentials.json")
    );
    assert_eq!(
        cloud_sdk_adc_path_for(&empty_env, true).unwrap(),
        PathBuf::from("C:\\")
            .join("gcloud")
            .join("application_default_credentials.json")
    );
    assert_eq!(gcloud_program(true), "gcloud.cmd");
    assert_eq!(gcloud_program(false), "gcloud");

    let dir = tempfile::tempdir().unwrap();
    assert!(load_service_account_file(dir.path())
        .err()
        .unwrap()
        .contains("could not read the service account file"));
    let sa_path = dir.path().join("sa.json");
    std::fs::write(&sa_path, "{}").unwrap();
    let path_str = sa_path.to_string_lossy().into_owned();
    let auth = VertexAuth::with_env(Arc::new(move |k| {
        (k == "VERTEX_CREDENTIALS_PATH").then(|| path_str.clone())
    }));
    assert!(auth.has_credentials());
}

#[tokio::test]
async fn gcloud_subprocess_handles_success_missing_and_overflow() {
    assert!(
        gcloud_config_project_with("missing-gcloud-bin", &[], Duration::MAX)
            .await
            .is_none()
    );
    assert!(gcloud_config_project_with(
        "missing-gcloud-bin-vertex-test",
        &[],
        Duration::from_secs(1)
    )
    .await
    .is_none());
    let (ok_prog, ok_args): (&str, &[&str]) = if cfg!(windows) {
        ("cmd", &["/D", "/C", "echo wattle-proj"])
    } else {
        ("sh", &["-c", "printf 'wattle-proj\n'"])
    };
    assert_eq!(
        gcloud_config_project_with(ok_prog, ok_args, Duration::from_secs(3))
            .await
            .as_deref(),
        Some("wattle-proj")
    );
}

#[tokio::test]
async fn gcloud_subprocess_enforces_timeout_cancellation_and_stdout_cap() {
    let (prog, sleep_args): (&str, &[&str]) = if cfg!(windows) {
        ("cmd", &["/D", "/C", "ping -n 6 127.0.0.1 >nul"])
    } else {
        ("sh", &["-c", "sleep 5"])
    };
    let started = std::time::Instant::now();
    assert!(
        gcloud_config_project_with(prog, sleep_args, Duration::from_millis(120))
            .await
            .is_none()
    );
    assert!(started.elapsed() < Duration::from_secs(3));

    let cancel = tokio::spawn(async move {
        gcloud_config_project_with(prog, sleep_args, Duration::from_secs(10)).await
    });
    tokio::time::sleep(Duration::from_millis(40)).await;
    cancel.abort();
    assert!(cancel.await.is_err());

    let (big_prog, big_args): (&str, &[&str]) = if cfg!(windows) {
        (
            "cmd",
            &[
                "/D",
                "/C",
                "for /L %i in (1,1,200) do @echo 012345678901234567890123456789",
            ],
        )
    } else {
        ("sh", &["-c", "head -c 5000 /dev/zero | tr '\\0' a"])
    };
    assert!(
        gcloud_config_project_with(big_prog, big_args, Duration::from_secs(3))
            .await
            .is_none()
    );
}
