use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use serde_json::{json, Map, Value};

use super::store_guard::{check_store_owner, write_new_owner_only, MAX_STORE_BYTES};
use super::{
    dial_of, judge_address, judged, own_address, read_doc, relay, save, write_doc, DialError,
    StoreError, STORE_NAME,
};

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("expected object: {other}"),
    }
}

fn write_with_mode(path: &Path, bytes: &[u8], mode: u32) {
    std::fs::write(path, bytes).expect("write test store");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod store");
}

fn seed_invalid_token_store(dir: &Path) -> PathBuf {
    let path = dir.join(STORE_NAME);
    let doc = json!({
        "connections": [{
            "id": "badtok",
            "kind": "remote",
            "label": "BadTok",
            "url": "https://gw.example",
            "token": "bad\ntoken"
        }, {
            "id": "utf8tok",
            "kind": "remote",
            "label": "Utf8Tok",
            "url": "https://gw.example",
            "token": "tok\u{00e9}"
        }]
    });
    write_with_mode(&path, doc.to_string().as_bytes(), 0o600);
    path
}

#[test]
fn store_guard_rejects_oversized_fifo_and_foreign_owner_and_tightens_mode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(STORE_NAME);

    // Loose permissions are tightened on the open FD to 0600.
    write_with_mode(&path, b"{\"connections\":[]}", 0o620);
    let (doc, corrupt) = read_doc(&path).expect("read loose store");
    assert!(doc.is_some() && !corrupt, "expected valid doc");
    let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "store permissions were not tightened");

    // Oversized store is refused before loading unbounded memory.
    let big = vec![b' '; MAX_STORE_BYTES + 1];
    write_with_mode(&path, &big, 0o600);
    assert!(
        matches!(read_doc(&path), Err(StoreError::Busy(msg)) if msg.contains("too large")),
        "oversized store should be refused"
    );

    // Owner check rejects foreign UID and allows matching UID.
    assert!(check_store_owner(1000, 1000).is_ok());
    assert!(
        matches!(check_store_owner(0, 1000), Err(StoreError::Busy(msg)) if msg.contains("owns")),
        "foreign owner should be refused"
    );

    // FIFO is opened non-blocking and rejected as non-regular without hanging.
    let fifo = dir.path().join("fifo-store.json");
    let status = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("spawn mkfifo");
    assert!(status.success(), "mkfifo failed");
    assert!(
        matches!(read_doc(&fifo), Err(StoreError::Busy(_))),
        "fifo store should be refused"
    );
}

#[test]
fn corrupt_backup_enforces_owner_only_mode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(STORE_NAME);

    write_with_mode(&path, b"corrupt-with-token", 0o620);
    write_doc(&path, &Map::new(), true).expect("rewrite corrupt store");
    let backup = std::fs::read_dir(dir.path())
        .expect("read_dir")
        .filter_map(Result::ok)
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("gateway-connections.json.corrupt-")
        })
        .expect("corrupt backup created");
    let mode = std::fs::metadata(backup.path())
        .expect("backup meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "corrupt backup must be 0600");
    assert_eq!(
        std::fs::read(backup.path()).expect("read backup"),
        b"corrupt-with-token"
    );
}

#[test]
fn corrupt_backup_refuses_symlinks_oversized_and_overwrite() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("target.json");
    write_with_mode(&target, b"secret", 0o600);
    let link = dir.path().join("linked-store.json");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    assert!(
        matches!(
            write_doc(&link, &Map::new(), true),
            Err(StoreError::Busy(_))
        ),
        "symlink store must not be copied aside"
    );

    let huge = dir.path().join("huge-store.json");
    write_with_mode(&huge, &vec![b'x'; MAX_STORE_BYTES + 1], 0o600);
    assert!(
        matches!(
            write_doc(&huge, &Map::new(), true),
            Err(StoreError::Busy(_))
        ),
        "oversized corrupt store must not be copied aside"
    );

    assert!(
        write_new_owner_only(&target, b"overwrite").is_err(),
        "write_new_owner_only must not overwrite existing file"
    );
}

#[test]
fn judge_address_blocks_ssrf_reserved_ipv4_and_ipv6_ranges() {
    let blocked = [
        "0.0.0.0",
        "0.1.2.3",
        "192.0.0.1",
        "192.0.2.1",
        "198.18.0.1",
        "198.19.255.254",
        "198.51.100.1",
        "203.0.113.1",
        "240.0.0.1",
        "255.255.255.255",
        "2002:a9fe:a9fe::1",
        "2001::1",
        "2001:0:4136:e378::1",
        "64:ff9b:1::1",
        "::ffff:0:127.0.0.1",
        "::ffff:0:169.254.169.254",
        "2001:db8::1",
        "2001:2::1",
        "3fff::1",
        "3fff:0fff::1",
        "64:ff9b::0.1.2.3",
        "64:ff9b::192.0.2.1",
    ];
    for raw in blocked {
        let ip: IpAddr = raw.parse().expect("parse blocked ip");
        assert!(judge_address(ip, false).is_err(), "{raw} allowed (false)");
        assert!(judge_address(ip, true).is_err(), "{raw} allowed (true)");
    }

    let allowed = [
        "1.1.1.1",
        "192.0.1.1",
        "198.17.255.254",
        "198.20.0.1",
        "2606:2800:220:1:248:1893:25c8:1946",
        "3fff:1000::1",
        "2001:2:1::1",
        "2001:db9::1",
    ];
    for raw in allowed {
        let ip: IpAddr = raw.parse().expect("parse allowed ip");
        assert!(judge_address(ip, false).is_ok(), "{raw} refused");
    }
}

#[test]
fn own_address_parses_ipv6_brackets_and_default_http_port() {
    let with_host = |raw: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_str(raw).expect("host hdr"));
        own_address(&headers)
    };
    let expected = |port: u16| Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port));

    assert_eq!(with_host("[::1]"), expected(80));
    assert_eq!(with_host("[::1]:8080"), expected(8080));
    assert_eq!(with_host("127.0.0.1"), expected(80));
    assert_eq!(with_host("127.0.0.1:9120"), expected(9120));
    assert_eq!(with_host("localhost"), expected(80));
    assert_eq!(with_host("localhost:9120"), expected(9120));
    assert_eq!(own_address(&HeaderMap::new()), None);

    for bad in [
        "",
        "   ",
        "[::1",
        "[::1]extra",
        "[::1]:0",
        "[::1]:abc",
        "[bad]:80",
        ":8080",
        "127.0.0.1:0",
        "127.0.0.1:80:90",
    ] {
        assert_eq!(with_host(bad), None, "{bad} should not parse");
    }

    let own_v6 = with_host("[::1]");
    let self_v4 = SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 80);
    assert_eq!(
        judged(vec![self_v4], false, own_v6),
        Err("this gateway itself")
    );
}

#[test]
fn save_and_dial_refuse_invalid_header_session_tokens() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(STORE_NAME);
    for bad_token in [
        "bad\ntoken",
        "bad\rtoken",
        "bad\u{0001}tok",
        "bad\u{007f}tok",
        "tok\u{00e9}",
    ] {
        let payload = obj(json!({
            "kind": "remote",
            "label": "Work",
            "url": "https://gw.example",
            "token": bad_token,
        }));
        assert!(
            matches!(save(&path, &payload), Err(StoreError::Refused(_))),
            "save should reject invalid token {bad_token:?}"
        );
    }

    let seeded = seed_invalid_token_store(dir.path());
    for id in ["badtok", "utf8tok"] {
        match dial_of(&seeded, id) {
            Err(DialError::NotRelayable(msg)) => {
                assert!(msg.contains("cannot send"), "{id}: {msg}");
                assert!(!msg.contains('\n'), "token leaked: {msg}");
            }
            _ => panic!("{id} must not be dialled"),
        }
    }
}

#[tokio::test]
async fn relay_refuses_entry_with_invalid_token_instead_of_dropping_auth() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = seed_invalid_token_store(dir.path());
    let req = Request::builder()
        .uri("/api/relay/badtok/api/status")
        .header("sec-fetch-site", "same-origin")
        .header("sec-fetch-dest", "empty")
        .body(Body::empty())
        .expect("build request");
    let response = relay(&path, "badtok", None, req).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
}
