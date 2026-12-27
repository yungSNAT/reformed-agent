// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use http_body_util::BodyExt;
use tempfile::TempDir;
use tokio::sync::{Mutex, Semaphore};

use super::http_handlers::{
    password_login_with_limits, LoginFailureThrottle, PasswordLoginRequest,
};
use super::http_tests::{build_basic_security, sample_input};
use crate::security::HttpSecurity;

const PEER: &str = "127.0.0.1";
const THROTTLED: &str = "too many failed sign-in attempts";

struct Fixture {
    security: HttpSecurity,
    throttle: Mutex<LoginFailureThrottle>,
    gate: &'static Semaphore,
    _dir: TempDir,
}

impl Fixture {
    fn new(gate: &'static Semaphore) -> Self {
        let dir = TempDir::new().unwrap();
        Self {
            security: build_basic_security(&dir, true, None),
            throttle: Mutex::default(),
            gate,
            _dir: dir,
        }
    }

    async fn sign_in(&self, username: &str, password: &str) -> (StatusCode, String) {
        let request = PasswordLoginRequest {
            username: username.to_string(),
            password: password.to_string(),
        };
        let peer = PEER.to_string();
        let response =
            password_login_with_limits(&self.security, peer, request, self.gate, &self.throttle)
                .await;
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }
}

#[tokio::test]
async fn repeated_failures_block_one_user_and_a_busy_gate_refuses_more_work() {
    static GATE: Semaphore = Semaphore::const_new(1);
    let fixture = Fixture::new(&GATE);
    for _ in 0..5 {
        let (status, _) = fixture.sign_in("throttle-user", "wrong").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, body) = fixture.sign_in("  THROTTLE-USER ", "wrong").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(body.contains(THROTTLED), "{body}");
    let (status, _) = fixture.sign_in("other-user", "wrong").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let _permit = GATE.try_acquire().unwrap();
    let (status, body) = fixture.sign_in("other-user", "wrong").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(body.contains("sign-in verification busy"), "{body}");
}

#[tokio::test]
async fn a_correct_sign_in_clears_the_users_failures() {
    static GATE: Semaphore = Semaphore::const_new(1);
    let fixture = Fixture::new(&GATE);
    for _ in 0..4 {
        let (status, _) = fixture.sign_in("admin", "wrong").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _) = fixture.sign_in("admin", sample_input()).await;
    assert_eq!(status, StatusCode::OK);
    for _ in 0..5 {
        let (status, _) = fixture.sign_in("admin", "wrong").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _) = fixture.sign_in("admin", sample_input()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_client_that_hangs_up_before_the_answer_is_still_throttled() {
    static GATE: Semaphore = Semaphore::const_new(5);
    let fixture = Fixture::new(&GATE);
    for _ in 0..5 {
        // The zero timeout polls the sign-in once, then drops it whilst the check runs.
        let _ = tokio::time::timeout(Duration::ZERO, fixture.sign_in("admin", "wrong")).await;
    }
    let (status, body) = fixture.sign_in("admin", "wrong").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(body.contains(THROTTLED), "{body}");
}

#[test]
fn failures_expire_after_one_minute() {
    let start = Instant::now();
    let at = |secs| start + Duration::from_secs(secs);
    let mut table = LoginFailureThrottle::default();
    let user = "ip:1:u:a";
    for _ in 0..5 {
        table.record_failure("ip:1", user.to_string(), at(0));
    }
    assert!(table.is_blocked("ip:1", user, at(59)));
    for _ in 0..5 {
        table.record_failure("ip:1", user.to_string(), at(60));
    }
    assert!(table.is_blocked("ip:1", user, at(61)));
    assert!(!table.is_blocked("ip:1", user, at(120)));
}

#[test]
fn one_peer_is_blocked_across_user_names_until_a_sign_in_succeeds() {
    let now = Instant::now();
    let mut table = LoginFailureThrottle::default();
    for i in 0..21 {
        table.record_failure("ip:2", format!("ip:2:u:{i}"), now);
    }
    assert!(table.is_blocked("ip:2", "ip:2:u:fresh", now));
    // Only the attempt that succeeded is taken back, not the peer's earlier failures.
    table.record_success("ip:2", "ip:2:u:0");
    assert!(!table.is_blocked("ip:2", "ip:2:u:fresh", now));
    table.record_failure("ip:2", "ip:2:u:fresh".to_string(), now);
    assert!(table.is_blocked("ip:2", "ip:2:u:fresh", now));
}

#[test]
fn a_full_table_refuses_unknown_users_until_entries_expire() {
    let now = Instant::now();
    let later = now + Duration::from_secs(60);
    let mut table = LoginFailureThrottle::default();
    for i in 0..2_048 {
        table.record_failure(&format!("ip:{i}"), format!("ip:{i}:u:a"), now);
    }
    assert!(!table.is_blocked("ip:0", "ip:0:u:a", now));
    table.record_failure("ip:new", "ip:new:u:a".to_string(), now);
    assert!(table.is_blocked("ip:new", "ip:new:u:a", now));
    assert!(!table.is_blocked("ip:new", "ip:new:u:a", later));
}
