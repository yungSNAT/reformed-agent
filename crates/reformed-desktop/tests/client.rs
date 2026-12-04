//! The gateway client against a scripted gateway (`support/fake.rs`). Every error and event
//! the tests see is also checked for the token's text.

#[path = "support/fake.rs"]
mod fake;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fake::{Behaviour, Fake};
use reformed_desktop::client::{Client, Error, Event, Events, Options, Reply, Token, PROTOCOL};
use serde::Deserialize;
use serde_json::{json, Value};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The token's text, built at run time.
fn secret() -> String {
    "tk".repeat(20)
}

fn token() -> Token {
    Token::new(secret()).unwrap()
}

fn clean(shown: &str) {
    assert!(!shown.contains(&secret()), "the token is in {shown}");
}

fn client(options: Options) -> (Client, Events, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&wakes);
    let (client, events) = Client::with_options(options, move || {
        counted.fetch_add(1, Ordering::Relaxed);
    });
    (client, events, wakes)
}

fn options() -> Options {
    Options {
        handshake: Duration::from_secs(1),
        ..Options::default()
    }
}

fn next(events: &mut Events) -> Event {
    let start = Instant::now();
    loop {
        if let Some(event) = events.poll() {
            clean(&format!("{event:?}"));
            if let Event::Disconnected(err) = &event {
                clean(&err.to_string());
            }
            return event;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no event");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn disconnected(events: &mut Events) -> Error {
    match next(events) {
        Event::Disconnected(err) => err,
        other => panic!("expected Disconnected, got {other:?}"),
    }
}

fn connected(events: &mut Events) {
    match next(events) {
        Event::Connected { version } => assert_eq!(version, VERSION),
        other => panic!("expected Connected, got {other:?}"),
    }
}

/// A reply's error, with the token's absence checked.
fn failure<T: serde::de::DeserializeOwned + std::fmt::Debug>(reply: Reply<T>) -> Error {
    let err = reply.wait().unwrap_err();
    clean(&format!("{err} {err:?}"));
    err
}

/// Connects a new client to `fake` and waits for it.
fn connect(fake: &Fake, options: Options) -> (Client, Events) {
    let (client, mut events, _) = client(options);
    client.connect(fake.addr, token());
    connected(&mut events);
    (client, events)
}

#[derive(Debug, Deserialize, PartialEq)]
struct Echo {
    a: u32,
}

#[test]
fn a_request_gets_its_typed_reply_and_the_gateway_gets_the_token_and_subprotocol() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let (client, mut events, wakes) = client(Options::default());
    client.connect(fake.addr, token());
    // Sent before the connection is up: it waits for it.
    let typed = client.request::<Echo>("echo", json!({"a": 7}));
    let bare = client.request::<Value>("echo", Value::Null);
    connected(&mut events);
    assert_eq!(typed.wait(), Ok(Echo { a: 7 }));
    assert_eq!(bare.wait(), Ok(Value::Null));
    let lines = fake.log.lines();
    assert_eq!(lines[0], "health");
    assert_eq!(
        lines[1],
        format!("upgrade /api/ws?token={} offered={PROTOCOL}", secret())
    );
    assert!(wakes.load(Ordering::Relaxed) >= 3);
}

#[test]
fn events_arrive_in_order_and_before_the_reply_that_followed_them() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let (client, mut events) = connect(&fake, Options::default());
    assert_eq!(
        client.request::<String>("events", Value::Null).wait(),
        Ok("done".to_owned())
    );
    for seq in 1..=3 {
        let Event::Gateway(event) = next(&mut events) else {
            panic!("expected a gateway event");
        };
        assert_eq!(event.kind, "message.delta");
        assert_eq!(event.session_id.as_deref(), Some("s1"));
        assert_eq!(event.seq, Some(seq));
        assert_eq!(event.payload, json!({"n": seq}));
    }
    assert_eq!(events.poll(), None);
}

#[test]
fn an_error_reply_and_a_reply_of_the_wrong_shape_are_typed_errors() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let (client, _events) = connect(&fake, Options::default());
    let err = failure(client.request::<Value>("fail", Value::Null));
    assert_eq!(
        err,
        Error::Rpc {
            code: 4000,
            message: "No such session.".into()
        }
    );
    assert_eq!(err.to_string(), "No such session.");
    let err = failure(client.request::<Echo>("echo", json!("not an object")));
    assert_eq!(err, Error::Protocol("a reply of an unexpected shape"));
}

#[test]
fn a_reply_can_be_polled_without_blocking() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let (client, _events) = connect(&fake, Options::default());
    let mut silent = client.request::<Value>("silent", Value::Null);
    assert!(silent.poll().is_none());
    let mut echo = client.request::<Echo>("echo", json!({"a": 1}));
    let start = Instant::now();
    let answer = loop {
        if let Some(answer) = echo.poll() {
            break answer;
        }
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(answer, Ok(Echo { a: 1 }));
    assert!(silent.poll().is_none());
}

#[test]
fn a_close_mid_request_fails_the_reply_and_ends_the_connection() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let (client, mut events) = connect(&fake, Options::default());
    assert_eq!(
        failure(client.request::<Value>("drop", Value::Null)),
        Error::Closed
    );
    assert_eq!(disconnected(&mut events), Error::Closed);
}

#[test]
fn a_close_frame_from_the_gateway_ends_the_connection() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let (client, mut events) = connect(&fake, Options::default());
    assert_eq!(
        failure(client.request::<Value>("close", Value::Null)),
        Error::Closed
    );
    assert_eq!(disconnected(&mut events), Error::Closed);
}

#[test]
fn a_write_that_fails_ends_the_connection_with_the_cause() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let (client, mut events) = connect(&fake, Options::default());
    let dropped = client.request::<Value>("drop", Value::Null);
    // Far more than the sockets can hold, so the write meets the closed socket.
    let huge = client.request::<Value>("echo", json!({"a": "a".repeat(24 << 20)}));
    assert_eq!(failure(dropped), Error::Closed);
    assert_eq!(failure(huge), Error::Closed);
    assert_eq!(disconnected(&mut events), Error::Closed);
}

#[test]
fn an_oversized_frame_ends_the_connection() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let small = Options {
        frame_bytes: 1024,
        ..Options::default()
    };
    let (client, mut events) = connect(&fake, small);
    assert_eq!(
        failure(client.request::<Value>("big", Value::Null)),
        Error::FrameTooLarge
    );
    assert_eq!(disconnected(&mut events), Error::FrameTooLarge);
}

#[test]
fn a_frame_that_is_not_json_rpc_ends_the_connection_and_a_reconnect_works() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let (client, mut events) = connect(&fake, Options::default());
    for method in ["garbage", "binary", "shape"] {
        let err = failure(client.request::<Value>(method, Value::Null));
        assert!(matches!(err, Error::Protocol(_)), "{method}: {err:?}");
        assert_eq!(disconnected(&mut events), err);
        client.connect(fake.addr, token());
        connected(&mut events);
    }
}

#[test]
fn a_ping_is_answered_and_not_delivered() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let (client, mut events) = connect(&fake, Options::default());
    assert_eq!(
        client.request::<String>("ping", Value::Null).wait(),
        Ok("done".to_owned())
    );
    assert!(matches!(next(&mut events), Event::Gateway(_)));
    fake.log.wait_for("pong");
}

#[test]
fn a_gateway_of_another_version_is_refused_before_the_upgrade() {
    let behaviour = Behaviour {
        version: "0.0.1".into(),
        ..Behaviour::default()
    };
    let fake = Fake::start(behaviour, fake::standard);
    let (client, mut events, _) = client(Options::default());
    client.connect(fake.addr, token());
    let err = disconnected(&mut events);
    let shown = err.to_string();
    assert_eq!(
        err,
        Error::VersionMismatch {
            gateway: "0.0.1".into(),
            app: VERSION.into()
        }
    );
    assert!(
        shown.contains("0.0.1") && shown.contains(VERSION),
        "{shown}"
    );
    assert_eq!(fake.log.lines(), ["health"]);
}

#[test]
fn a_gateway_that_does_not_select_the_protocol_or_takes_no_token_is_refused() {
    for protocol in [None, Some("another-protocol")] {
        let behaviour = Behaviour {
            protocol,
            ..Behaviour::default()
        };
        let fake = Fake::start(behaviour, fake::standard);
        let (client, mut events, _) = client(Options::default());
        client.connect(fake.addr, token());
        assert_eq!(
            disconnected(&mut events),
            Error::Protocol("the engine did not select the app's protocol")
        );
    }
    let behaviour = Behaviour {
        refuse: Some(401),
        ..Behaviour::default()
    };
    let fake = Fake::start(behaviour, fake::standard);
    let (client, mut events, _) = client(Options::default());
    client.connect(fake.addr, token());
    assert_eq!(disconnected(&mut events), Error::Refused(401));
}

#[test]
fn the_first_frame_must_be_gateway_ready_on_the_canonical_wire() {
    let scripts: [(fake::Script, Error); 4] = [
        (
            fake::legacy_ready,
            Error::Protocol("the engine did not announce itself"),
        ),
        (
            fake::no_ready,
            Error::Protocol("the engine did not announce itself"),
        ),
        (fake::silent, Error::Timeout),
        (fake::hangs_up, Error::Closed),
    ];
    for (script, expected) in scripts {
        let fake = Fake::start(Behaviour::default(), script);
        let (client, mut events, _) = client(options());
        client.connect(fake.addr, token());
        assert_eq!(disconnected(&mut events), expected);
    }
}

#[test]
fn a_health_answer_that_is_not_a_version_is_refused() {
    let not_http = Error::Protocol("the engine's health answer was not HTTP");
    let cases = [
        ("garbage", not_http.clone()),
        ("HTTP/1.1\r\n\r\n", not_http),
        ("HTTP/1.1 404 Not Found\r\n\r\n", Error::Refused(404)),
        (
            "HTTP/1.1 200 OK\r\n\r\n{}",
            Error::Protocol("the engine did not report its version"),
        ),
    ];
    for (answer, expected) in cases {
        let behaviour = Behaviour {
            health: Some(answer.to_owned()),
            ..Behaviour::default()
        };
        let fake = Fake::start(behaviour, fake::standard);
        let (client, mut events, _) = client(Options::default());
        client.connect(fake.addr, token());
        assert_eq!(disconnected(&mut events), expected, "{answer:?}");
    }
}

#[test]
fn an_address_off_this_computer_is_refused_and_nothing_listening_is_an_error() {
    let (client, mut events, _) = client(Options::default());
    client.connect("192.0.2.1:9".parse().unwrap(), token());
    assert_eq!(disconnected(&mut events), Error::NotLoopback);

    let free: SocketAddr = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    client.connect(free, token());
    // A request made whilst connecting is answered once the attempt fails.
    let waiting = client.request::<Value>("echo", Value::Null);
    let err = disconnected(&mut events);
    assert!(matches!(err, Error::Connect(_)), "{err:?}");
    assert_eq!(failure(waiting), Error::Closed);
}

#[test]
fn a_token_must_be_url_safe_and_shows_no_value() {
    for bad in [
        String::new(),
        "has space".into(),
        "a/b".into(),
        "é".into(),
        "a".repeat(4097),
    ] {
        let err = Token::new(bad).unwrap_err();
        assert_eq!(err, Error::BadToken);
        clean(&err.to_string());
    }
    assert!(Token::new("a".repeat(4096)).is_ok());
    assert!(Token::new("Az09._~-".into()).is_ok());
    let shown = format!("{:?}", token());
    assert_eq!(shown, "Token(..)");
}

#[test]
fn requests_past_the_limit_are_busy() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let one = Options {
        max_pending: 1,
        ..Options::default()
    };
    let (client, _events) = connect(&fake, one);
    let first = client.request::<Value>("silent", Value::Null);
    assert_eq!(
        failure(client.request::<Value>("echo", Value::Null)),
        Error::Busy
    );
    client.close();
    assert_eq!(failure(first), Error::Closed);
}

#[test]
fn close_sends_a_close_frame_and_later_requests_fail() {
    let (client, _events, _) = client(Options::default());
    // Nothing open: both are answered at once.
    client.close();
    assert_eq!(
        failure(client.request::<Value>("echo", Value::Null)),
        Error::Closed
    );

    let fake = Fake::start(Behaviour::default(), fake::standard);
    let (client, mut events) = connect(&fake, Options::default());
    client.close();
    assert_eq!(disconnected(&mut events), Error::Closed);
    fake.log.wait_for("close 1000");
    assert_eq!(
        failure(client.request::<Value>("echo", Value::Null)),
        Error::Closed
    );
}

#[test]
fn a_new_connect_closes_the_old_connection_and_fails_its_replies() {
    let first = Fake::start(Behaviour::default(), fake::standard);
    let second = Fake::start(Behaviour::default(), fake::standard);
    let (client, mut events) = connect(&first, Options::default());
    let waiting = client.request::<Value>("silent", Value::Null);
    client.connect(second.addr, token());
    assert_eq!(failure(waiting), Error::Closed);
    assert_eq!(disconnected(&mut events), Error::Closed);
    connected(&mut events);
    first.log.wait_for("close 1000");
    assert_eq!(
        client.request::<Value>("echo", json!(1)).wait(),
        Ok(json!(1))
    );
}

/// Sets a flag when dropped: the I/O thread drops its wake closure as it ends.
struct Ended(Arc<AtomicBool>);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn dropping_every_client_closes_the_socket_and_ends_the_thread() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let ended = Arc::new(AtomicBool::new(false));
    let guard = Ended(Arc::clone(&ended));
    let (client, mut events) = Client::new(move || {
        let _ = &guard;
    });
    client.connect(fake.addr, token());
    connected(&mut events);
    let other = client.clone();
    drop(client);
    assert!(!ended.load(Ordering::SeqCst));
    drop(other);
    fake.log.wait_for("close 1000");
    let start = Instant::now();
    while !ended.load(Ordering::SeqCst) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the thread did not end"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_full_queue_stops_the_reading_and_loses_nothing() {
    let fake = Fake::start(Behaviour::default(), fake::standard);
    let small = Options {
        event_queue: 2,
        ..Options::default()
    };
    let (client, mut events) = connect(&fake, small);
    let mut reply = client.request::<String>("burst", Value::Null);
    // Nobody polls: the thread holds at the queue's bound, so the reply behind the events
    // has not been read.
    std::thread::sleep(Duration::from_millis(300));
    assert!(reply.poll().is_none());
    let mut seqs = Vec::new();
    let start = Instant::now();
    let answer = loop {
        while let Some(event) = events.poll() {
            let Event::Gateway(event) = event else {
                panic!("expected a gateway event");
            };
            seqs.push(event.seq.unwrap());
        }
        if let Some(answer) = reply.poll() {
            break answer;
        }
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(answer, Ok("done".to_owned()));
    while let Some(Event::Gateway(event)) = events.poll() {
        seqs.push(event.seq.unwrap());
    }
    assert_eq!(seqs, (1..=100).collect::<Vec<u64>>());
}
