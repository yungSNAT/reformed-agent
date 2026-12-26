// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::time::Duration;

use super::super::auth::{self, Sessions};
use super::*;

#[test]
fn a_launch_link_names_this_listener_and_a_43_character_ticket() {
    let dashboard = Dashboard::new(".".into(), "127.0.0.1:9119".parse().unwrap(), stopped);
    let link = dashboard.launch_link(false).unwrap();
    let ticket = link
        .strip_prefix("http://127.0.0.1:9119/launch#ticket=")
        .unwrap();
    assert_eq!(ticket.len(), 43);
    assert!(ticket
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    // A printed ticket spends without the owner check; a launcher's needs it.
    assert_eq!(
        dashboard.tickets.take_handoff(ticket, || false),
        Some(GENERATION)
    );
    let launch = dashboard.launch_link(true).unwrap();
    let launch = launch.split_once("#ticket=").unwrap().1;
    assert_eq!(dashboard.tickets.take_handoff(launch, || false), None);
    assert_eq!(
        dashboard.tickets.take_handoff(launch, || true),
        Some(GENERATION)
    );
}

#[cfg(not(unix))]
#[test]
fn same_user_is_false_off_unix() {
    assert!(!same_user(
        "127.0.0.1:1".parse().unwrap(),
        "127.0.0.1:2".parse().unwrap(),
    ));
}

/// `by` after `from`, with the computer awake.
fn later(from: Moment, by: Duration) -> Moment {
    Moment {
        steady: from.steady + by,
        wall: from.wall + by,
    }
}

/// Checks both session limits, with `at` giving the clocks' readings after a length of time.
fn assert_session_limits(at: impl Fn(Duration) -> Moment) {
    let second = Duration::from_secs(1);
    let sessions = Sessions::default();
    let idle = sessions.start(at(Duration::ZERO));
    assert!(sessions.check(&idle, at(auth::IDLE - second)));
    // Using it restarts the idle clock.
    assert!(sessions.check(&idle, at(auth::IDLE + second)));
    let late = at(auth::IDLE + second + auth::IDLE);
    assert!(!sessions.check(&idle, late), "idle for exactly IDLE");

    // Kept busy, a session still ends at its lifetime.
    let busy = sessions.start(at(Duration::ZERO));
    let mut used = Duration::ZERO;
    while used + auth::IDLE / 2 < auth::LIFETIME {
        used += auth::IDLE / 2;
        assert!(sessions.check(&busy, at(used)));
    }
    assert!(!sessions.check(&busy, at(auth::LIFETIME)));
}

#[test]
fn sessions_end_when_idle_too_long_past_their_lifetime_or_signed_out() {
    assert_eq!(auth::IDLE, Duration::from_secs(1800));
    assert_eq!(auth::LIFETIME, Duration::from_secs(28_800));
    let t0 = Moment::now();
    assert_session_limits(|by| later(t0, by));

    let sessions = Sessions::default();
    let ended = sessions.start(t0);
    sessions.end(&ended);
    assert!(!sessions.check(&ended, t0));
    assert!(!sessions.check("", t0));
}

#[test]
fn session_limits_count_sleep_and_survive_a_clock_set_back() {
    let t0 = Moment::now();
    // Asleep, only the system clock moves on.
    assert_session_limits(|by| Moment {
        wall: t0.wall + by,
        ..t0
    });
    assert_session_limits(|by| Moment {
        steady: t0.steady + by,
        wall: t0.wall - by,
    });
}

#[test]
fn a_new_session_past_the_cap_ends_the_oldest() {
    let sessions = Sessions::default();
    let t0 = Moment::now();
    let ids: Vec<String> = (0..auth::MAX_SESSIONS)
        .map(|_| sessions.start(t0))
        .collect();
    for id in &ids {
        assert!(sessions.check(id, t0));
    }
    let newest = sessions.start(t0);
    assert!(!sessions.check(&ids[0], t0), "the oldest ended");
    assert!(sessions.check(&ids[1], t0));
    assert!(sessions.check(&newest, t0));
}

#[test]
fn a_new_session_reclaims_idle_slots_before_evicting_the_oldest() {
    let sessions = Sessions::default();
    let start = Moment::now();
    let first = sessions.start(start);
    for _ in 1..auth::MAX_SESSIONS {
        sessions.start(start);
    }
    assert!(sessions.check(&first, later(start, Duration::from_secs(1))));
    let now = later(start, auth::IDLE);
    let newest = sessions.start(now);
    assert!(sessions.check(&first, now));
    assert!(sessions.check(&newest, now));
}

#[test]
fn the_session_cookie_is_found_by_its_exact_name() {
    let name = "ra_dashboard_9119";
    let with = |values: &[&str]| {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(header::COOKIE, value.parse().unwrap());
        }
        auth::session_cookie(&headers, name).map(str::to_string)
    };
    assert_eq!(with(&[]), None);
    assert_eq!(with(&["ra_dashboard_9119=abc"]).as_deref(), Some("abc"));
    assert_eq!(
        with(&["a=1; ra_dashboard_9119=abc; b=2"]).as_deref(),
        Some("abc")
    );
    assert_eq!(
        with(&["a=1", "ra_dashboard_9119=abc"]).as_deref(),
        Some("abc")
    );
    assert_eq!(
        with(&["xra_dashboard_9119=abc; ra_dashboard_91190=def"]),
        None
    );
    assert_eq!(with(&["ra_dashboard=old; ra_dashboard_9120=other"]), None);
    assert_eq!(
        auth::cookie(name, "abc"),
        "ra_dashboard_9119=abc; HttpOnly; SameSite=Strict; Path=/"
    );
    assert_eq!(
        auth::cleared(name),
        "ra_dashboard_9119=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0"
    );
}

#[tokio::test]
async fn dashboards_on_different_ports_sign_in_and_out_independently() {
    let first = Served::start(PLAIN_CONFIG, stopped).await;
    let second = Served::start(PLAIN_CONFIG, stopped).await;
    let cookies = format!("{}; {}", first.sign_in().await, second.sign_in().await);
    let headers = [("Cookie", cookies.as_str())];
    let origin = second.origin();
    let refused = first
        .call("POST", "/logout", &[headers[0], ("Origin", &origin)])
        .await;
    assert_eq!(refused.status, 403);
    assert!(refused.header("set-cookie").is_none());
    for server in [&first, &second] {
        assert_eq!(server.call("GET", "/", &headers).await.status, 200);
    }
    let out = first.post("/logout", &headers).await;
    assert_eq!(
        out.header("set-cookie"),
        Some(auth::cleared(&first.dashboard.cookie_name))
    );
    assert_eq!(first.call("GET", "/", &headers).await.status, 401);
    assert_eq!(second.call("GET", "/", &headers).await.status, 200);
    first.stop().await;
    second.stop().await;
}

#[tokio::test]
async fn a_launch_ticket_buys_one_strict_http_only_session() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let ticket = served.ticket(false);
    let first = served.redeem(&ticket).await;
    assert_eq!(first.status, 204);
    first.assert_strict();
    let cookie = first.header("set-cookie").unwrap();
    let id = cookie
        .strip_prefix(&format!("ra_dashboard_{}=", served.addr.port()))
        .and_then(|rest| rest.strip_suffix("; HttpOnly; SameSite=Strict; Path=/"))
        .unwrap();
    assert_eq!(id.len(), 43, "{cookie}");
    assert!(!cookie.to_ascii_lowercase().contains("max-age"), "{cookie}");
    assert!(!cookie.to_ascii_lowercase().contains("expires"), "{cookie}");

    let replayed = served.redeem(&ticket).await;
    assert_eq!(replayed.status, 403, "a ticket works once");
    assert_eq!(replayed.header("set-cookie"), None);
    replayed.assert_strict();
    let missing = served.post("/launch/redeem", &[]).await;
    assert_eq!(missing.status, 403);
    served.stop().await;
}

#[tokio::test]
async fn an_expired_ticket_is_refused() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let almost = served.ticket(false);
    served
        .dashboard
        .tickets
        .backdate(handoff::LAUNCH_TTL - Duration::from_secs(1));
    assert_eq!(served.redeem(&almost).await.status, 204);
    let expired = served.ticket(false);
    served.dashboard.tickets.backdate(handoff::LAUNCH_TTL);
    let reply = served.redeem(&expired).await;
    assert_eq!(reply.status, 403);
    assert_eq!(reply.header("set-cookie"), None);
    served.stop().await;
}

/// A connection with no `/proc` row (none on this machine joins these 2 ports) is no user's.
#[test]
fn an_unknown_connection_is_not_this_users() {
    let client: SocketAddr = "127.0.0.1:1".parse().unwrap();
    let server: SocketAddr = "127.0.0.1:2".parse().unwrap();
    assert!(!same_user(client, server));
}

/// Linux reads the redeeming connection's owner from `/proc`: this test's own connection passes.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_launchers_ticket_is_spent_by_a_connection_of_this_user() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let reply = served.redeem(&served.ticket(true)).await;
    assert_eq!(reply.status, 204, "{}", reply.head);
    served.stop().await;
}

#[tokio::test]
async fn a_missing_wrong_or_signed_out_cookie_gets_the_sign_in_again_page() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let missing = served.call("GET", "/", &[]).await;
    assert_eq!(missing.status, 401);
    missing.assert_strict();
    assert!(missing.body.contains("Sign in again"), "{}", missing.body);
    assert!(missing.body.contains("reformed dashboard"));
    assert!(missing.body.contains("used already or expired"));
    assert!(
        !missing.body.contains("Sign out"),
        "no sign-out form while signed out"
    );
    let wrong = format!(
        "{}={}",
        served.dashboard.cookie_name,
        handoff::random_token()
    );
    assert_eq!(
        served
            .call("GET", "/", &[("Cookie", wrong.as_str())])
            .await
            .status,
        401
    );

    let cookie = served.sign_in().await;
    let page = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    assert_eq!(page.status, 200);
    let out = served.post("/logout", &[("Cookie", cookie.as_str())]).await;
    assert_eq!(out.status, 303);
    let after = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    assert_eq!(after.status, 401, "the old cookie no longer works");
    served.stop().await;
}
