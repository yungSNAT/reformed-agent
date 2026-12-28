// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ConnectInfo;
use axum::http::StatusCode;
use axum::{Extension, Json};
use http_body_util::BodyExt;
use tempfile::TempDir;
use tokio::sync::{Mutex, Semaphore};

use super::http_handlers::{
    password_login, password_login_with_limits, throttle_user_key, LoginFailureThrottle,
    PasswordLoginRequest,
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
async fn failures_count_against_the_address_they_came_from() {
    let dir = TempDir::new().unwrap();
    let security = Arc::new(build_basic_security(&dir, true, None));
    let sign_in = |address: &str| {
        let address: SocketAddr = address.parse().unwrap();
        let request = PasswordLoginRequest {
            username: "address-user".to_string(),
            password: "wrong".to_string(),
        };
        password_login(
            Extension(Arc::clone(&security)),
            Some(Extension(ConnectInfo(address))),
            Json(request),
        )
    };
    // A new port is still the same address.
    for port in 1..=5 {
        let response = sign_in(&format!("192.0.2.1:{port}")).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let blocked = sign_in("192.0.2.1:6").await;
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    let other = sign_in("192.0.2.2:1").await;
    assert_eq!(other.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_correct_sign_in_is_not_counted_and_keeps_earlier_failures() {
    static GATE: Semaphore = Semaphore::const_new(1);
    let fixture = Fixture::new(&GATE);
    for _ in 0..4 {
        let (status, _) = fixture.sign_in("admin", "wrong").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    for _ in 0..2 {
        let (status, _) = fixture.sign_in("admin", sample_input()).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, _) = fixture.sign_in("admin", "wrong").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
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
    let user = throttle_user_key("a");
    for _ in 0..5 {
        table.record_attempt("1", user, at(0));
    }
    assert!(table.is_blocked("1", user, at(59)));
    assert!(!table.is_blocked("1", user, at(60)));
    for _ in 0..5 {
        table.record_attempt("1", user, at(60));
    }
    assert!(table.is_blocked("1", user, at(61)));
    assert!(!table.is_blocked("1", user, at(120)));
}

#[test]
fn one_peer_is_blocked_across_user_names() {
    let now = Instant::now();
    let mut table = LoginFailureThrottle::default();
    let fresh = throttle_user_key("fresh");
    for i in 0..19 {
        table.record_attempt("2", throttle_user_key(&format!("user {i}")), now);
    }
    assert!(!table.is_blocked("2", fresh, now));
    table.record_attempt("2", fresh, now);
    assert!(table.is_blocked("2", throttle_user_key("another"), now));
    assert!(!table.is_blocked("3", fresh, now));
}

#[test]
fn a_success_takes_back_its_own_attempt_when_checks_finish_out_of_order() {
    let start = Instant::now();
    let at = |secs| start + Duration::from_secs(secs);
    let mut table = LoginFailureThrottle::default();
    let user = throttle_user_key("a");
    let slow_success = table.record_attempt("1", user, at(0));
    for _ in 0..4 {
        table.record_attempt("1", user, at(30));
    }
    assert!(table.is_blocked("1", user, at(31)));
    table.record_success("1", slow_success);
    assert!(!table.is_blocked("1", user, at(31)));
    table.record_attempt("1", user, at(31));
    // The success came from the oldest attempt, so all 5 failures are still inside the minute.
    assert!(table.is_blocked("1", user, at(61)));
}

#[test]
fn a_full_table_admits_new_peers_and_forgets_the_least_used_first() {
    let start = Instant::now();
    let at = |secs| start + Duration::from_secs(secs);
    let mut table = LoginFailureThrottle::default();
    let user = throttle_user_key("a");
    // The oldest peer is at its limit. The 4,095 others are blocked for one user name.
    for i in 0..20 {
        table.record_attempt("attacker", throttle_user_key(&format!("user {i}")), at(0));
    }
    for i in 1..4_096 {
        for _ in 0..5 {
            table.record_attempt(&format!("peer {i}"), user, at(1));
        }
    }
    // A known peer needs no new place, so nobody is forgotten yet.
    table.record_attempt("peer 1", user, at(2));
    let blocked = |table: &mut LoginFailureThrottle| {
        (1..4_096)
            .filter(|i| table.is_blocked(&format!("peer {i}"), user, at(2)))
            .count()
    };
    assert_eq!(blocked(&mut table), 4_095);

    assert!(!table.is_blocked("newcomer", user, at(2)));
    for _ in 0..5 {
        table.record_attempt("newcomer", user, at(2));
    }
    assert!(table.is_blocked("newcomer", user, at(2)));
    assert_eq!(blocked(&mut table), 4_094);
    // Of equally used peers, the one idle longest goes first, so the newcomer stays.
    let forgotten = table.record_attempt("second newcomer", user, at(3));
    assert!(table.is_blocked("newcomer", user, at(3)));
    assert_eq!(blocked(&mut table), 4_093);
    // The next one takes the place of the second newcomer, which has a single attempt.
    table.record_attempt("third newcomer", user, at(3));
    // A sign-in that succeeds after its peer was forgotten changes nothing.
    table.record_success("second newcomer", forgotten);
    assert_eq!(blocked(&mut table), 4_093);
    assert!(table.is_blocked("attacker", user, at(3)));

    // Once the attacker's attempts have expired, its place is the first to go.
    table.record_attempt("fourth newcomer", user, at(60));
    assert_eq!(blocked(&mut table), 4_093);
    assert!(!table.is_blocked("attacker", user, at(3)));
}
