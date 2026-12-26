// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Shared-gateway discovery: loopback-only origins, untrusted replies, and the legacy
//! profile, instance and protocol checks before and after a ticket is minted.

use std::cell::RefCell;
use std::net::SocketAddr;
use std::path::Path;

use serde_json::Value;
use serde_json::json;

use super::parse_loopback_origin;
use super::parse_status_reply;
use super::parse_ticket_reply;
use super::resolve_local;
use crate::rpc::GatewayToken;

const TICKET: &str = "abcdefghijklmnopqrstuvwxyz0123456789-_AB";

fn ready_status(home: &str) -> Value {
    json!({
        "protocol": 1, "ok": true, "id": 1,
        "result": {
            "runtime_protocol": 1, "state": "ready", "api_origin": "http://127.0.0.1:9191",
            "instance_id": "ours", "hermes_home": home
        }
    })
}

fn ticket_reply(home: &str) -> Value {
    json!({
        "protocol": 1, "ok": true, "id": 2,
        "result": {
            "runtime_protocol": 1, "ticket": TICKET, "profile_id": home, "instance_id": "ours"
        }
    })
}

/// Answers `identify` with `status` and `session-ticket` with `ticket`, logging each verb.
fn gateway(
    status: Value,
    ticket: Value,
    verbs: &RefCell<Vec<String>>,
) -> impl Fn(&Value) -> Result<Value, String> + '_ {
    move |request: &Value| {
        let verb = request["verb"].as_str().expect("verb").to_owned();
        verbs.borrow_mut().push(verb.clone());
        Ok(if verb == "identify" {
            status.clone()
        } else {
            ticket.clone()
        })
    }
}

/// A gateway of this app's version.
fn same_version(_: SocketAddr) -> Result<(), String> {
    Ok(())
}

#[test]
fn an_explicit_default_port_is_kept_and_a_missing_port_is_refused() {
    let v4: SocketAddr = "127.0.0.1:80".parse().expect("addr");
    let v6: SocketAddr = "[::1]:80".parse().expect("addr");
    assert_eq!(parse_loopback_origin("http://127.0.0.1:80"), Ok(v4));
    assert_eq!(parse_loopback_origin("ws://127.0.0.1:080/api?a#b"), Ok(v4));
    assert_eq!(parse_loopback_origin("http://[::1]:80"), Ok(v6));
    assert_eq!(parse_loopback_origin("ws://[::1]:80/api"), Ok(v6));
    assert_eq!(parse_loopback_origin("http://localhost:080?q=1"), Ok(v4));
    for origin in [
        "http://127.0.0.1:",
        "http://[::1]",
        "http://[::1]/:80",
        "http://127.0.0.1/path:80",
        "http://[::1]?port=:80",
        "ws://localhost#host:80",
        "http:localhost/path://example:80",
        "ws:localhost?next=ws://example:80",
        "ws://localhost\\path:80",
        "http://[::80]",
        "http://user@localhost",
        "http://localhost:",
    ] {
        assert_eq!(
            parse_loopback_origin(origin),
            Err("The shared gateway gave an address that this app cannot use (no port)".to_owned()),
            "{origin}"
        );
    }
}

#[test]
fn loopback_origins_parse_and_every_other_host_is_refused() {
    let v4: SocketAddr = "127.0.0.1:9191".parse().expect("addr");
    let v6: SocketAddr = "[::1]:9191".parse().expect("addr");
    assert_eq!(parse_loopback_origin("http://127.0.0.1:9191"), Ok(v4));
    assert_eq!(parse_loopback_origin("ws://127.0.0.1:9191/api"), Ok(v4));
    assert_eq!(parse_loopback_origin("http://[::1]:9191"), Ok(v6));
    assert_eq!(parse_loopback_origin("http://LocalHost:9191"), Ok(v4));
    let refused =
        Err("The shared gateway is not on this computer, so the app did not connect".to_owned());
    for origin in [
        "http://10.0.0.1:9191",
        "http://192.168.1.2:9191",
        "http://[2001:db8::1]:9191",
        "http://example.com:9191",
        "http://localhost.example.com:9191",
        "http://0.0.0.0:9191",
    ] {
        assert_eq!(parse_loopback_origin(origin), refused, "{origin}");
    }
    assert_eq!(
        parse_loopback_origin("https://127.0.0.1:9191"),
        Err(
            "The shared gateway gave an address that this app cannot use (not http or ws)"
                .to_owned()
        )
    );
    assert_eq!(
        parse_loopback_origin("http://127.0.0.1"),
        Err("The shared gateway gave an address that this app cannot use (no port)".to_owned())
    );
    assert_eq!(
        parse_loopback_origin("not a url"),
        Err("The shared gateway gave an address that this app cannot use".to_owned())
    );
}

#[test]
fn status_reply_yields_address_instance_and_profile() {
    let parsed = parse_status_reply(&ready_status("/home/a")).expect("ready");
    assert_eq!(
        parsed,
        (
            "127.0.0.1:9191".parse().expect("addr"),
            "ours".to_owned(),
            "/home/a".to_owned()
        )
    );
}

#[test]
fn status_reply_refusals_and_unready_states_are_errors() {
    let refused = json!({"ok": false, "error": "authorization"});
    assert_eq!(
        parse_status_reply(&refused),
        Err("authorization".to_owned())
    );
    assert_eq!(
        parse_status_reply(&json!({"ok": "true"})),
        Err("The shared gateway refused to give its status".to_owned())
    );
    let mut starting = ready_status("/h");
    starting["result"]["state"] = json!("starting");
    assert_eq!(
        parse_status_reply(&starting),
        Err("The shared gateway is not ready (it reports: starting)".to_owned())
    );
    assert_eq!(
        parse_status_reply(&json!({"ok": true, "result": 7})),
        Err("The shared gateway is not ready (it reports: unknown)".to_owned())
    );
}

#[test]
fn status_reply_missing_or_wrongly_typed_fields_are_errors() {
    let cases = [
        (
            "api_origin",
            json!(9191),
            "The answer from the shared gateway is incomplete (no api_origin)",
        ),
        (
            "instance_id",
            json!(""),
            "The answer from the shared gateway is incomplete (no instance_id)",
        ),
        (
            "instance_id",
            json!(null),
            "The answer from the shared gateway is incomplete (no instance_id)",
        ),
        (
            "hermes_home",
            json!(""),
            "The answer from the shared gateway is incomplete (no hermes_home)",
        ),
        (
            "hermes_home",
            json!(["/h"]),
            "The answer from the shared gateway is incomplete (no hermes_home)",
        ),
        (
            "api_origin",
            json!("http://10.1.1.1:1"),
            "The shared gateway is not on this computer, so the app did not connect",
        ),
    ];
    for (key, value, want) in cases {
        let mut reply = ready_status("/h");
        reply["result"][key] = value;
        assert_eq!(parse_status_reply(&reply), Err(want.to_owned()), "{key}");
    }
}

#[test]
fn ticket_reply_validates_the_ticket() {
    let token = parse_ticket_reply(&ticket_reply("/h")).expect("ticket");
    assert_eq!(
        token,
        GatewayToken::ticket(TICKET.to_owned()).expect("valid")
    );
    assert!(token.is_ticket());
    assert_eq!(
        parse_ticket_reply(&json!({"ok": false, "error": "profile_mismatch"})),
        Err("profile_mismatch".to_owned())
    );
    assert_eq!(
        parse_ticket_reply(&json!({"ok": false})),
        Err("The shared gateway refused the connection".to_owned())
    );
    assert_eq!(
        parse_ticket_reply(&json!({"ok": true, "result": {"ticket": 5}})),
        Err("The answer from the shared gateway is incomplete (no ticket)".to_owned())
    );
    let short = parse_ticket_reply(&json!({"ok": true, "result": {"ticket": "short"}}));
    // The attach loop puts its own full stop after a reason.
    assert_eq!(
        short.expect_err("short ticket"),
        "The app cannot use its gateway token: it must be 32 to 4,095 letters, digits or the signs . _ ~ -"
    );
}

#[test]
fn resolve_local_identifies_then_mints_a_bound_ticket() {
    let verbs = RefCell::new(Vec::new());
    let home = "/home/a";
    let (addr, ticket) = resolve_local(
        Path::new(home),
        gateway(ready_status(home), ticket_reply(home), &verbs),
        same_version,
    )
    .expect("attach target");
    assert_eq!(addr, "127.0.0.1:9191".parse().expect("addr"));
    assert_eq!(
        ticket,
        GatewayToken::ticket(TICKET.to_owned()).expect("valid")
    );
    assert_eq!(*verbs.borrow(), ["identify", "session-ticket"]);
}

#[test]
fn ticket_request_names_the_identified_profile_and_instance() {
    let seen = RefCell::new(Vec::new());
    let home = "/home/a";
    let answer = |request: &Value| {
        seen.borrow_mut().push(request.clone());
        Ok(if request["verb"] == "identify" {
            ready_status(home)
        } else {
            ticket_reply(home)
        })
    };
    let result = resolve_local(Path::new(home), answer, same_version);
    assert!(result.is_ok());
    let seen = seen.borrow();
    assert_eq!(
        seen[0],
        json!({"protocol": 1, "id": 1, "verb": "identify", "params": {}})
    );
    assert_eq!(
        seen[1],
        json!({"protocol": 1, "id": 2, "verb": "session-ticket", "params": {
            "profile_id": home, "instance_id": "ours", "purpose": "interactive", "scope": "profile"
        }})
    );
}

#[test]
fn a_gateway_for_another_profile_or_protocol_is_never_asked_for_a_ticket() {
    let mismatch = Err("permanent: The shared gateway is for another profile or does not work with this version of the app".to_owned());
    let cases: [(&str, Value); 4] = [
        ("hermes_home", json!("/home/b")),
        ("runtime_protocol", json!(2)),
        ("protocol", json!(2)),
        ("id", json!(9)),
    ];
    for (key, value) in cases {
        let mut status = ready_status("/home/a");
        if key == "hermes_home" || key == "runtime_protocol" {
            status["result"][key] = value;
        } else {
            status[key] = value;
        }
        let verbs = RefCell::new(Vec::new());
        let result = resolve_local(
            Path::new("/home/a"),
            gateway(status, ticket_reply("/home/a"), &verbs),
            same_version,
        );
        assert_eq!(result.map(|_| ()), mismatch.clone(), "{key}");
        assert_eq!(*verbs.borrow(), ["identify"], "{key}: no ticket requested");
    }
}

#[test]
fn a_gateway_of_another_version_is_never_asked_for_a_ticket() {
    let verbs = RefCell::new(Vec::new());
    let result = resolve_local(
        Path::new("/home/a"),
        gateway(ready_status("/home/a"), ticket_reply("/home/a"), &verbs),
        |addr| Err(format!("{addr} is another version")),
    );
    assert_eq!(
        result.map(|_| ()),
        Err("127.0.0.1:9191 is another version".to_owned())
    );
    assert_eq!(*verbs.borrow(), ["identify"], "no ticket requested");
}

#[test]
fn crossed_or_mismatched_tickets_are_refused() {
    let crossed = Err("The answer from the shared gateway did not match this profile".to_owned());
    let cases: [(&str, Value); 5] = [
        ("profile_id", json!("/home/b")),
        ("instance_id", json!("theirs")),
        ("runtime_protocol", json!(2)),
        ("protocol", json!(2)),
        ("id", json!(1)),
    ];
    for (key, value) in cases {
        let mut ticket = ticket_reply("/home/a");
        if key == "protocol" || key == "id" {
            ticket[key] = value;
        } else {
            ticket["result"][key] = value;
        }
        let verbs = RefCell::new(Vec::new());
        let result = resolve_local(
            Path::new("/home/a"),
            gateway(ready_status("/home/a"), ticket, &verbs),
            same_version,
        );
        assert_eq!(result.map(|_| ()), crossed.clone(), "{key}");
    }
}

#[test]
fn transport_and_refusal_errors_pass_through_without_a_ticket() {
    let failing = |_: &Value| -> Result<Value, String> { Err("no gateway".to_owned()) };
    assert_eq!(
        resolve_local(Path::new("/h"), failing, same_version).map(|_| ()),
        Err("no gateway".to_owned())
    );
    let verbs = RefCell::new(Vec::new());
    let refused = json!({"ok": false, "error": "authorization", "protocol": 1, "id": 2});
    let result = resolve_local(
        Path::new("/h"),
        gateway(ready_status("/h"), refused, &verbs),
        same_version,
    );
    assert_eq!(result.map(|_| ()), Err("authorization".to_owned()));
    let garbage = resolve_local(
        Path::new("/h"),
        gateway(
            json!("not an object"),
            json!(null),
            &RefCell::new(Vec::new()),
        ),
        same_version,
    );
    assert_eq!(
        garbage.map(|_| ()),
        Err("The shared gateway refused to give its status".to_owned())
    );
}
