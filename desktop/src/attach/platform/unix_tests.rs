//! Unix control socket discovery: owner and mode refusals, stale sockets, and bounded replies.

use std::io::BufRead;
use std::io::BufReader;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::checked_socket;
use super::current_uid;
use super::query;
use super::resolve;
use crate::rpc::GatewayToken;

const TICKET: &str = "abcdefghijklmnopqrstuvwxyz0123456789-_AB";

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

/// A private home with a listening `gateway.sock` of `mode`.
fn home_with_socket(mode: u32) -> (TempDir, PathBuf, UnixListener) {
    let temp = TempDir::new().expect("tempdir");
    chmod(temp.path(), 0o700);
    let home = std::fs::canonicalize(temp.path()).expect("canonical home");
    let listener = UnixListener::bind(home.join("gateway.sock")).expect("bind socket");
    chmod(&home.join("gateway.sock"), mode);
    (temp, home, listener)
}

/// Answers one request per raw reply in order, returning the parsed requests.
fn serve(listener: UnixListener, replies: Vec<Vec<u8>>) -> JoinHandle<Vec<Value>> {
    thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let (stream, _) = listener.accept().expect("accept");
            let mut line = String::new();
            BufReader::new(&stream)
                .read_line(&mut line)
                .expect("read request");
            requests.push(serde_json::from_str(&line).expect("json request"));
            // A client that stops reading at its size bound may close first.
            let _ = (&stream).write_all(&reply);
        }
        requests
    })
}

fn line(value: &Value) -> Vec<u8> {
    format!("{value}\n").into_bytes()
}

fn identify(home: &Path) -> Value {
    json!({"protocol": 1, "ok": true, "id": 1, "result": {
        "runtime_protocol": 1, "state": "ready", "api_origin": "http://127.0.0.1:9191",
        "instance_id": "ours", "hermes_home": home.to_str().expect("utf-8 home")
    }})
}

fn ticket(home: &Path) -> Value {
    json!({"protocol": 1, "ok": true, "id": 2, "result": {
        "runtime_protocol": 1, "ticket": TICKET,
        "profile_id": home.to_str().expect("utf-8 home"), "instance_id": "ours"
    }})
}

#[test]
fn resolves_the_profile_gateway_and_its_ticket() {
    let (_temp, home, listener) = home_with_socket(0o600);
    let server = serve(listener, vec![line(&identify(&home)), line(&ticket(&home))]);
    let (addr, token) = resolve(&home).expect("attach target");
    assert_eq!(addr, "127.0.0.1:9191".parse().expect("addr"));
    assert_eq!(
        token,
        GatewayToken::ticket(TICKET.to_owned()).expect("valid")
    );
    let verbs: Vec<Value> = server
        .join()
        .expect("server")
        .into_iter()
        .map(|r| r["verb"].clone())
        .collect();
    assert_eq!(verbs, [json!("identify"), json!("session-ticket")]);
}

#[test]
fn no_gateway_and_missing_home_are_retried_not_permanent() {
    let temp = TempDir::new().expect("tempdir");
    chmod(temp.path(), 0o700);
    assert_eq!(
        resolve(temp.path()).map(|_| ()),
        Err("no running local gateway control socket found".to_owned())
    );
    let missing = temp.path().join("absent");
    let err = resolve(&missing).expect_err("missing home");
    assert!(err.starts_with("cannot resolve home "), "{err}");
}

#[test]
fn a_stale_socket_left_by_a_stopped_gateway_is_retried() {
    let (_temp, home, listener) = home_with_socket(0o600);
    drop(listener);
    let err = resolve(&home).expect_err("stale socket");
    assert!(err.starts_with("cannot connect to gateway.sock: "), "{err}");
}

#[test]
fn unsafe_homes_and_sockets_are_refused_before_connecting() {
    let (_temp, home, listener) = home_with_socket(0o666);
    listener.set_nonblocking(true).expect("nonblocking");
    assert_eq!(
        resolve(&home).map(|_| ()),
        Err(
            "permanent: refusing shared gateway socket not owned exclusively by current user"
                .to_owned()
        )
    );
    let accepted = listener.accept().map(|_| ());
    assert_eq!(
        accepted.expect_err("no connection").kind(),
        std::io::ErrorKind::WouldBlock
    );

    chmod(&home, 0o770);
    assert_eq!(
        resolve(&home).map(|_| ()),
        Err("permanent: refusing shared gateway in a home writable by other users".to_owned())
    );

    let file_home = home.join("plain");
    std::fs::write(&file_home, b"x").expect("write file");
    let err = resolve(&file_home).expect_err("file home");
    assert!(
        err.starts_with("permanent: home ") && err.ends_with(" is not a directory"),
        "{err}"
    );
}

#[test]
fn a_regular_file_or_link_named_gateway_sock_is_refused() {
    let temp = TempDir::new().expect("tempdir");
    chmod(temp.path(), 0o700);
    let socket = temp.path().join("gateway.sock");
    std::fs::write(&socket, b"").expect("write file");
    let not_socket = Err("permanent: gateway.sock is not a local Unix socket".to_owned());
    assert_eq!(resolve(temp.path()).map(|_| ()), not_socket);

    let (_real_temp, real_home, _listener) = home_with_socket(0o600);
    std::fs::remove_file(&socket).expect("remove file");
    std::os::unix::fs::symlink(real_home.join("gateway.sock"), &socket).expect("symlink");
    assert_eq!(resolve(temp.path()).map(|_| ()), not_socket);
}

#[test]
fn malformed_and_oversized_replies_are_errors_not_panics() {
    let malformed = Err("malformed control socket reply".to_owned());
    // Valid JSON past the bound is cut short, so it never parses.
    let oversized = line(&json!({ "pad": "x".repeat(70 << 10) }));
    for reply in [
        b"not json\n".to_vec(),
        vec![b'['; 70 << 10],
        oversized,
        Vec::new(),
    ] {
        let (_temp, home, listener) = home_with_socket(0o600);
        let server = serve(listener, vec![reply]);
        assert_eq!(resolve(&home).map(|_| ()), malformed);
        assert_eq!(server.join().expect("server").len(), 1);
    }
}

#[tokio::test]
async fn a_peer_that_closes_before_reading_cannot_accept_a_request() {
    assert_disconnected_request(false).await;
}

#[tokio::test]
async fn a_peer_that_closes_during_the_write_cannot_accept_a_request() {
    assert_disconnected_request(true).await;
}

async fn assert_disconnected_request(read_first_byte: bool) {
    use tokio::io::AsyncReadExt;

    let (_temp, home, listener) = home_with_socket(0o600);
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let listener = tokio::net::UnixListener::from_std(listener).expect("listener");
    let payload = json!({"data": "x".repeat(1 << 20)});
    let uid = current_uid().expect("user ID");
    let socket = home.join("gateway.sock");
    let sent = tokio::time::timeout(Duration::from_secs(5), async {
        // Complete peer verification before choosing when to disconnect.
        let mut stream = super::verified_connection(&socket, uid)
            .await
            .expect("verified peer");
        let (mut peer, _) = listener.accept().await.expect("accept");
        if !read_first_byte {
            drop(peer);
            return super::write_request(&mut stream, &payload).await;
        }
        // Keep the request larger than the send buffer even on a tuned host.
        let socket = socket2::SockRef::from(&stream);
        socket.set_send_buffer_size(16 * 1024).expect("send buffer");
        assert!(socket.send_buffer_size().expect("send buffer") < 1 << 20);
        let close = async move {
            assert_eq!(peer.read_u8().await.expect("first request byte"), b'{');
        };
        let (result, ()) = tokio::join!(super::write_request(&mut stream, &payload), close);
        result
    })
    .await
    .expect("request did not finish");
    let err = sent.expect_err("wrote a full request to a closed socket");
    assert!(
        err.starts_with("the local gateway did not answer: "),
        "{err}"
    );
}

#[test]
fn a_trickle_of_bytes_cannot_extend_the_control_deadline() {
    let (_temp, home, listener) = home_with_socket(0o600);
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut request = String::new();
        BufReader::new(&stream)
            .read_line(&mut request)
            .expect("read request");
        for _ in 0..32 {
            if stream.write_all(b" ").is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let _ = stream.write_all(b"{}\n");
    });
    let err = resolve(&home).expect_err("slow gateway");
    server.join().expect("server");
    assert_eq!(err, "the local gateway did not answer: timed out");
}

#[test]
fn a_gateway_that_never_answers_times_out() {
    let (_temp, home, listener) = home_with_socket(0o600);
    let (release, released) = mpsc::channel::<()>();
    let server = thread::spawn(move || {
        let held = listener.accept().expect("accept");
        let _ = released.recv();
        drop(held);
    });
    let err = resolve(&home).expect_err("silent gateway");
    assert!(
        err.starts_with("the local gateway did not answer: "),
        "{err}"
    );
    release.send(()).expect("release");
    server.join().expect("server");
}

#[tokio::test]
async fn group_or_other_access_and_another_owner_are_refused() {
    let uid = current_uid().expect("user ID");
    let (_temp, home, _listener) = home_with_socket(0o660);
    let refused = |what: &str| Err::<(), _>(format!("permanent: refusing shared gateway {what}"));
    let checked = |uid| checked_socket(&home, uid).map(|_| ());
    let socket = "socket not owned exclusively by current user";
    assert_eq!(checked(uid), refused(socket));
    chmod(&home.join("gateway.sock"), 0o600);
    assert_eq!(checked(uid), Ok(()));

    let writable = "in a home writable by other users";
    assert_eq!(checked(uid + 1), refused(writable));
    chmod(&home, 0o707);
    assert_eq!(checked(uid), refused(writable));
}

#[tokio::test]
async fn a_socket_served_by_another_user_is_refused_after_connecting() {
    let uid = current_uid().expect("user ID");
    let (_temp, home, _listener) = home_with_socket(0o600);
    assert_eq!(
        query(&home.join("gateway.sock"), uid + 1, &json!({})).await,
        Err("permanent: gateway.sock is served by another user".to_owned())
    );
}
