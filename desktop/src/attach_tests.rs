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
            Err("gateway api_origin is missing a port".to_owned()),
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
    let refused = Err("refusing non-loopback gateway api_origin".to_owned());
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
        Err("unsupported gateway api_origin scheme".to_owned())
    );
    assert_eq!(
        parse_loopback_origin("http://127.0.0.1"),
        Err("gateway api_origin is missing a port".to_owned())
    );
    assert_eq!(
        parse_loopback_origin("not a url"),
        Err("invalid gateway api_origin".to_owned())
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
        Err("gateway status refused".to_owned())
    );
    let mut starting = ready_status("/h");
    starting["result"]["state"] = json!("starting");
    assert_eq!(
        parse_status_reply(&starting),
        Err("shared gateway is not ready (state: starting)".to_owned())
    );
    assert_eq!(
        parse_status_reply(&json!({"ok": true, "result": 7})),
        Err("shared gateway is not ready (state: unknown)".to_owned())
    );
}

#[test]
fn status_reply_missing_or_wrongly_typed_fields_are_errors() {
    let cases = [
        (
            "api_origin",
            json!(9191),
            "gateway status missing api_origin",
        ),
        (
            "instance_id",
            json!(""),
            "gateway status missing instance_id",
        ),
        (
            "instance_id",
            json!(null),
            "gateway status missing instance_id",
        ),
        (
            "hermes_home",
            json!(""),
            "gateway status missing hermes_home",
        ),
        (
            "hermes_home",
            json!(["/h"]),
            "gateway status missing hermes_home",
        ),
        (
            "api_origin",
            json!("http://10.1.1.1:1"),
            "refusing non-loopback gateway api_origin",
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
        Err("gateway refused session ticket".to_owned())
    );
    assert_eq!(
        parse_ticket_reply(&json!({"ok": true, "result": {"ticket": 5}})),
        Err("gateway reply missing ticket".to_owned())
    );
    let short = parse_ticket_reply(&json!({"ok": true, "result": {"ticket": "short"}}));
    assert!(short.expect_err("short ticket").contains("ticket must be"));
}

#[test]
fn resolve_local_identifies_then_mints_a_bound_ticket() {
    let verbs = RefCell::new(Vec::new());
    let home = "/home/a";
    let (addr, ticket) = resolve_local(
        Path::new(home),
        gateway(ready_status(home), ticket_reply(home), &verbs),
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
    let result = resolve_local(Path::new(home), |request: &Value| {
        seen.borrow_mut().push(request.clone());
        Ok(if request["verb"] == "identify" {
            ready_status(home)
        } else {
            ticket_reply(home)
        })
    });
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
    let mismatch = Err("permanent: gateway does not match this profile or protocol".to_owned());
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
        );
        assert_eq!(result.map(|_| ()), mismatch.clone(), "{key}");
        assert_eq!(*verbs.borrow(), ["identify"], "{key}: no ticket requested");
    }
}

#[test]
fn crossed_or_mismatched_tickets_are_refused() {
    let crossed = Err("gateway ticket does not match this profile and instance".to_owned());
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
        );
        assert_eq!(result.map(|_| ()), crossed.clone(), "{key}");
    }
}

#[test]
fn transport_and_refusal_errors_pass_through_without_a_ticket() {
    let failing = |_: &Value| -> Result<Value, String> { Err("no gateway".to_owned()) };
    assert_eq!(
        resolve_local(Path::new("/h"), failing).map(|_| ()),
        Err("no gateway".to_owned())
    );
    let verbs = RefCell::new(Vec::new());
    let refused = json!({"ok": false, "error": "authorization", "protocol": 1, "id": 2});
    let result = resolve_local(
        Path::new("/h"),
        gateway(ready_status("/h"), refused, &verbs),
    );
    assert_eq!(result.map(|_| ()), Err("authorization".to_owned()));
    let garbage = resolve_local(
        Path::new("/h"),
        gateway(
            json!("not an object"),
            json!(null),
            &RefCell::new(Vec::new()),
        ),
    );
    assert_eq!(
        garbage.map(|_| ()),
        Err("gateway status refused".to_owned())
    );
}
