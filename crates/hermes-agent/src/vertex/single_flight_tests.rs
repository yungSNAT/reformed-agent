use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::Notify;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::concurrency_tests::{auth_for_adc, auth_for_adc_with_waiter, write_adc_file};
use super::credentials::MintError;
use super::http_client::VertexHttpPolicy;
use super::retry_reload_tests::spawn_gated_two_step_token_server;
use super::single_flight::{await_in_flight, InFlightLeaderGuard, SourceSlot};
use super::validate::validate_oauth_endpoint_url;
use super::*;

#[tokio::test]
async fn cancelled_and_completed_flights_before_waiter_registration_never_hang() {
    let policy = VertexHttpPolicy::default();
    let slot = SourceSlot::default();
    let cancelled = SourceSlot::new_in_flight(&policy);
    drop(InFlightLeaderGuard::new(&slot, Arc::clone(&cancelled)));
    let got_cancel = tokio::time::timeout(Duration::from_secs(1), await_in_flight(&cancelled))
        .await
        .expect("cancelled flight must not lose wakeup");
    assert!(got_cancel.is_none());

    let done = SourceSlot::new_in_flight(&policy);
    let _ = InFlightLeaderGuard::new(&slot, Arc::clone(&done))
        .fail_and_finish(MintError::transient("already-done".to_string()));
    let got_done = tokio::time::timeout(Duration::from_secs(1), await_in_flight(&done))
        .await
        .expect("completed flight must return immediately")
        .unwrap()
        .err()
        .unwrap();
    assert_eq!(got_done, "already-done");
}

#[tokio::test]
async fn non_reusable_token_coalesces_concurrent_waiter_without_caching() {
    let dir = tempfile::tempdir().unwrap();
    let (entered, release, waiter_reg) = (
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
    );
    let r1 = "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"access_token\":\"ya29.ephemeral1\",\"expires_in\":60}";
    let r2 = "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"access_token\":\"ya29.ephemeral2\",\"expires_in\":60}";
    let (url, hits, srv) =
        spawn_gated_two_step_token_server(Arc::clone(&entered), Arc::clone(&release), [r1, r2])
            .await;
    let adc = write_adc_file(dir.path(), "adc.json", "rt-ephemeral");
    let auth = auth_for_adc_with_waiter(adc, &url, Arc::clone(&waiter_reg));
    let (a1, a2) = (Arc::clone(&auth), Arc::clone(&auth));
    let t1 = tokio::spawn(async move { a1.access().await.unwrap().token });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    let t2 = tokio::spawn(async move { a2.access().await.unwrap().token });
    tokio::time::timeout(Duration::from_secs(5), waiter_reg.notified())
        .await
        .unwrap();
    release.notify_one();
    assert_eq!(t1.await.unwrap(), "ya29.ephemeral1");
    assert_eq!(t2.await.unwrap(), "ya29.ephemeral1");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(auth.access().await.unwrap().token, "ya29.ephemeral2");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    tokio::time::timeout(Duration::from_secs(5), srv)
        .await
        .unwrap()
        .unwrap();
}

async fn wait_5s<F: std::future::Future>(fut: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .unwrap()
}

#[tokio::test]
async fn waiter_resolves_its_own_region_and_rejects_invalid_config_change() {
    let dir = tempfile::tempdir().unwrap();
    let (entered, release, waiter_reg) = (
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
    );
    let ok = "HTTP/1.1 200 OK\r\nContent-Length: 48\r\n\r\n{\"access_token\":\"ya29.reg-ok\",\"expires_in\":3600}";
    let (url, hits, srv) =
        spawn_gated_two_step_token_server(Arc::clone(&entered), Arc::clone(&release), [ok, ok])
            .await;
    let adc = write_adc_file(dir.path(), "adc.json", "rt-region");
    let region = Arc::new(Mutex::new("us-central1".to_string()));
    let region_ref = Arc::clone(&region);
    let mut auth = VertexAuth::with_env(Arc::new(move |k| match k {
        "NO_GCE_CHECK" => Some("true".into()),
        "GOOGLE_APPLICATION_CREDENTIALS" => Some(adc.clone()),
        "GOOGLE_CLOUD_PROJECT" => Some("proj-reg".into()),
        "VERTEX_REGION" => Some(region_ref.lock().unwrap().clone()),
        _ => None,
    }));
    auth.google_token_endpoint = validate_oauth_endpoint_url(&url).unwrap();
    auth.http_policy.waiter_registered = Some(Arc::clone(&waiter_reg));
    let auth = Arc::new(auth);
    let (a1, a2) = (Arc::clone(&auth), Arc::clone(&auth));
    let t1 = tokio::spawn(async move { a1.access().await });
    wait_5s(entered.notified()).await;
    let t2 = tokio::spawn(async move { a2.access().await });
    wait_5s(waiter_reg.notified()).await;
    *region.lock().unwrap() = "INVALID REGION".to_string();
    release.notify_one();
    assert!(wait_5s(t1).await.unwrap().is_err());
    assert!(wait_5s(t2).await.unwrap().is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    *region.lock().unwrap() = "europe-west4".to_string();
    let cached = auth.access().await.unwrap();
    assert!(cached.base_url.contains("europe-west4-aiplatform."));
    srv.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
}

#[tokio::test]
async fn retryable_503_with_invalid_grant_preserves_rotated_refresh_token() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("refresh_token=rt-503-init"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ya29.init", "expires_in": 3600, "refresh_token": "rt-503-rot"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("refresh_token=rt-503-rot"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({"error": "invalid_grant"})))
        .up_to_n_times(3)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("refresh_token=rt-503-rot"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ya29.kept-rot", "expires_in": 3600
        })))
        .expect(1)
        .mount(&server)
        .await;
    let adc = write_adc_file(dir.path(), "adc.json", "rt-503-init");
    let auth = auth_for_adc(adc, &format!("{}/token", server.uri()), None);
    let first = auth.access().await.unwrap();
    auth.invalidate_token(&first.source, first.generation);
    assert!(auth.access().await.is_err());
    assert_eq!(auth.access().await.unwrap().token, "ya29.kept-rot");
}
