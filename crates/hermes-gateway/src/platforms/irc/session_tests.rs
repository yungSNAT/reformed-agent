// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Whole-session IRC tests against a scripted loopback server.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use hermes_core::errors::GatewayError;
use hermes_core::traits::PlatformAdapter;

use super::IrcAdapter;
use crate::gateway::IncomingMessage;

const DEADLINE: Duration = Duration::from_secs(15);
/// What the bot sends NickServ in these tests.
const NICKSERV_REPLY: &str = "ns-secret";

struct Server {
    lines: Lines<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
}

impl Server {
    async fn next(&mut self) -> String {
        timeout(DEADLINE, self.lines.next_line())
            .await
            .expect("client line deadline")
            .expect("read client line")
            .expect("client closed the connection")
    }

    async fn expect(&mut self, prefix: &str) {
        let line = self.next().await;
        assert!(
            line.starts_with(prefix),
            "expected {prefix:?}, got {line:?}"
        );
    }

    async fn stays_quiet(&mut self) -> bool {
        timeout(Duration::from_millis(400), self.lines.next_line())
            .await
            .is_err()
    }

    async fn say(&mut self, line: &str) {
        self.writer
            .write_all(format!("{line}\r\n").as_bytes())
            .await
            .expect("server line");
    }
}

struct Session {
    adapter: Arc<IrcAdapter>,
    server: Server,
    inbound: mpsc::Receiver<IncomingMessage>,
    start: JoinHandle<Result<(), GatewayError>>,
}

impl Session {
    /// Connect and read the registration lines without answering them.
    async fn connect(extra: Value) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let mut config = json!({
            "server": "127.0.0.1", "port": port, "nickname": "hermes",
            "channel": "#test", "use_tls": false, "allowed_users": ["alice!*@trusted.example"],
        });
        let fields = config.as_object_mut().expect("config object");
        fields.extend(extra.as_object().expect("extra object").clone());
        let config = serde_json::from_value(config).expect("IRC config");
        let adapter = Arc::new(IrcAdapter::new(config).expect("adapter"));
        let (tx, inbound) = mpsc::channel(16);
        adapter.set_inbound_sender(tx).await;
        let starting = Arc::clone(&adapter);
        let start = tokio::spawn(async move { starting.start().await });
        let (stream, _) = timeout(DEADLINE, listener.accept())
            .await
            .expect("accept deadline")
            .expect("accept");
        let (reader, writer) = stream.into_split();
        let lines = BufReader::new(reader).lines();
        let mut server = Server { lines, writer };
        server.expect("NICK hermes").await;
        server.expect("USER hermes").await;
        Self {
            adapter,
            server,
            inbound,
            start,
        }
    }

    async fn started(&mut self) {
        timeout(DEADLINE, &mut self.start)
            .await
            .expect("start deadline")
            .expect("start task")
            .expect("start");
    }

    /// Connect, register and join `#test`.
    async fn joined(extra: Value) -> Self {
        let mut session = Self::connect(extra).await;
        session.server.say(":srv 001 hermes :Welcome").await;
        session.server.expect("JOIN #test").await;
        session.server.say(":hermes!b@h JOIN #test").await;
        session.started().await;
        session
    }

    async fn received(&mut self) -> String {
        timeout(DEADLINE, self.inbound.recv())
            .await
            .expect("inbound deadline")
            .expect("inbound message")
            .text
    }

    /// Return once the adapter has processed everything the server has said so far.
    async fn sync(&mut self) {
        self.server
            .say(":alice!a@trusted.example PRIVMSG hermes :sync")
            .await;
        assert_eq!(self.received().await, "sync");
    }

    async fn close(mut self) {
        self.adapter.stop().await.expect("stop");
        self.server.expect("QUIT").await;
    }
}

const IMPOSTERS: [&str; 4] = [
    ":alice!a@evil.example PRIVMSG hermes :wrong host",
    ":bob!b@trusted.example PRIVMSG hermes :bare nick",
    ":alice PRIVMSG hermes :partial prefix",
    "PRIVMSG hermes :no prefix",
];

#[tokio::test]
async fn a_nick_alone_does_not_admit_its_holder() {
    let allowed = json!({"allowed_users": ["alice!*@trusted.example", "bob"]});
    let mut session = Session::joined(allowed).await;
    for line in IMPOSTERS {
        session.server.say(line).await;
    }
    session
        .server
        .say(":ALICE!a@Trusted.Example PRIVMSG hermes :genuine")
        .await;
    assert_eq!(session.received().await, "genuine");
    session.close().await;
}

#[tokio::test]
async fn unverified_nicks_are_admitted_only_when_opted_in() {
    let allowed = json!({"allowed_users": ["bob"], "allow_unverified_nicks": true});
    let mut session = Session::joined(allowed).await;
    for line in IMPOSTERS {
        session.server.say(line).await;
    }
    assert_eq!(session.received().await, "bare nick");
    session.close().await;
}

#[tokio::test]
async fn lines_leave_room_for_the_relayed_sender_prefix() {
    let mut session = Session::joined(json!({})).await;
    let message = "x".repeat(800);
    let sending = session.adapter.send_message("#test", &message, None);
    timeout(DEADLINE, sending)
        .await
        .expect("send deadline")
        .expect("send");
    let relay_prefix = format!(":hermes!{}@{} ", "u".repeat(10), "h".repeat(63));
    let mut text = String::new();
    while text.len() < 800 {
        let line = session.server.next().await;
        assert!(relay_prefix.len() + line.len() <= 510, "{}", line.len());
        text += line.strip_prefix("PRIVMSG #test :").expect("message line");
    }
    assert_eq!(text.len(), 800);
    session.close().await;
}

#[tokio::test]
async fn messages_with_nothing_to_act_on_are_dropped() {
    let mut session = Session::joined(json!({})).await;
    let chatter = ":alice!a@trusted.example PRIVMSG #test :not for the bot";
    session.server.say(chatter).await;
    session.sync().await;
    let blank = session.adapter.send_message("#test", " \n", None);
    timeout(DEADLINE, blank)
        .await
        .expect("send deadline")
        .expect("blank send");
    // `close` expects QUIT next, so the blank message put nothing on the wire.
    session.close().await;
}

#[tokio::test]
async fn a_connection_lost_mid_message_is_a_send_error() {
    let mut session = Session::joined(json!({})).await;
    let adapter = Arc::clone(&session.adapter);
    let sending = tokio::spawn(async move {
        adapter
            .send_message("#test", "1\n2\n3\n4\n5\n6", None)
            .await
    });
    session.server.expect("PRIVMSG #test :1").await;
    drop(session.server);
    let result = timeout(DEADLINE, sending)
        .await
        .expect("send must not hang")
        .expect("send task");
    assert!(
        matches!(result, Err(GatewayError::SendFailed(_))),
        "{result:?}"
    );
    session.adapter.stop().await.expect("stop");
}

#[tokio::test]
async fn paced_sends_finish_with_their_last_line_and_still_answer_pings() {
    // NICK, USER and JOIN use 3 of the 5 burst lines.
    let opened = Instant::now();
    let mut session = Session::joined(json!({})).await;
    let adapter = Arc::clone(&session.adapter);
    let sending = tokio::spawn(async move {
        let result = adapter.send_message("#test", "1\n2\n3\n4", None).await;
        (result, Instant::now())
    });
    session.server.expect("PRIVMSG #test :1").await;
    session.server.expect("PRIVMSG #test :2").await;
    session.server.say("PING :during-pacing").await;
    session.server.expect("PONG :during-pacing").await;
    session.server.expect("PRIVMSG #test :3").await;
    assert!(opened.elapsed() >= Duration::from_secs(2), "sixth line");
    assert!(!sending.is_finished(), "reported success too early");
    session.server.expect("PRIVMSG #test :4").await;
    assert!(opened.elapsed() >= Duration::from_secs(4), "seventh line");
    let (result, finished) = sending.await.expect("send task");
    result.expect("send");
    assert!(finished.duration_since(opened) >= Duration::from_secs(4));
    session.close().await;
}

#[tokio::test]
async fn sends_follow_channel_membership() {
    let mut session = Session::joined(json!({})).await;
    for others in [
        ":op!o@h KICK #test bob :bye",
        ":bob!b@h PART #test",
        ":bob!b@h JOIN #other",
        ":srv 404 hermes #test :Cannot send to channel",
    ] {
        session.server.say(others).await;
    }
    session.sync().await;
    let adapter = Arc::clone(&session.adapter);
    adapter
        .send_message("#TEST", "still here", None)
        .await
        .expect("joined channel");
    session.server.expect("PRIVMSG #TEST :still here").await;

    for departure in [
        ":op!o@h KICK #Test HERMES :bye",
        ":hermes!b@h PART #test",
        ":srv 403 hermes #test :No such channel",
    ] {
        session.server.say(":hermes!b@h JOIN :#test").await;
        session.server.say(departure).await;
        session.sync().await;
        for channel in ["#test", "#other", "&local"] {
            let result = adapter.send_message(channel, "gone", None).await;
            assert!(
                matches!(result, Err(GatewayError::SendFailed(_))),
                "{departure}: {channel}: {result:?}"
            );
        }
    }
    session.close().await;
}

#[tokio::test]
async fn a_refused_join_fails_later_sends() {
    for code in ["403", "471", "473", "474", "475", "477"] {
        let mut session = Session::connect(json!({})).await;
        session.server.say(":srv 001 hermes :Welcome").await;
        session.server.expect("JOIN #test").await;
        let refusal = format!(":srv {code} hermes #test :Cannot join channel");
        session.server.say(&refusal).await;
        session.started().await;
        let result = session.adapter.send_message("#test", "hi", None).await;
        assert!(
            matches!(result, Err(GatewayError::SendFailed(_))),
            "{code}: {result:?}"
        );
        session.close().await;
    }
}

#[tokio::test]
async fn many_channels_are_joined_before_startup_ends() {
    let channels = ["#c1", "#c2", "#c3", "#c4", "#c5", "#c6", "#c7", "#c8"];
    let mut session = Session::connect(json!({"channel": channels.join(", ")})).await;
    session.server.say(":srv 001 hermes :Welcome").await;
    let join = session.server.next().await;
    assert_eq!(join, format!("JOIN {}", channels.join(",")));
    for channel in channels {
        let joined = format!(":hermes!b@h JOIN {channel}");
        session.server.say(&joined).await;
    }
    session.started().await;
    {
        let current = session.adapter.session.read().await;
        let status = current.as_ref().expect("session").status.borrow();
        assert!(channels.iter().all(|channel| status.is_joined(channel)));
    }
    session.close().await;
}

#[tokio::test]
async fn a_server_that_disconnects_during_registration_fails_startup() {
    let session = Session::connect(json!({})).await;
    drop(session.server);
    let result = timeout(DEADLINE, session.start)
        .await
        .expect("start deadline")
        .expect("start task");
    assert!(
        matches!(result, Err(GatewayError::ConnectionFailed(_))),
        "{result:?}"
    );
    assert!(!session.adapter.is_running());
}

#[tokio::test]
async fn a_refused_registration_names_the_code_but_not_the_server_text() {
    for (line, code) in [
        (":srv 432 * hermes :server text", "432"),
        (":srv 436 * hermes :server text", "436"),
        (":srv 464 hermes :server text", "464"),
        (":srv 465 hermes :server text", "465"),
        ("ERROR :server text", "ERROR"),
    ] {
        let mut session = Session::connect(json!({})).await;
        session.server.say(line).await;
        let error = timeout(DEADLINE, session.start)
            .await
            .expect("start deadline")
            .expect("start task")
            .expect_err("registration was refused")
            .to_string();
        let expected = format!("IRC server refused registration ({code})");
        assert!(error.ends_with(&expected), "{error}");
        assert!(!session.adapter.is_running());
    }
}

#[tokio::test]
async fn joining_waits_for_the_nickserv_result() {
    for answer in [
        ":NickServ!s@services NOTICE hermes :You are now identified for hermes.",
        ":NickServ!s@services NOTICE hermes :Invalid password for hermes.",
        ":srv 900 hermes hermes!b@h hermes :You are now logged in",
        ":srv 401 hermes NickServ :No such nick",
    ] {
        let password = json!({"nickserv_password": NICKSERV_REPLY});
        let mut session = Session::connect(password).await;
        session.server.say(":srv 001 hermes :Welcome").await;
        let identify = session.server.next().await;
        assert_eq!(
            identify,
            format!("PRIVMSG NickServ :IDENTIFY {NICKSERV_REPLY}")
        );
        session
            .server
            .say(":NickServ!s@services NOTICE hermes :This nickname is registered.")
            .await;
        for unrelated in [
            ":srv 401 hermes alice :No such nick",
            ":alice!a@h NOTICE hermes :identified",
        ] {
            session.server.say(unrelated).await;
        }
        assert!(session.server.stays_quiet().await, "joined before {answer}");
        let answered = Instant::now();
        session.server.say(answer).await;
        session.server.expect("JOIN #test").await;
        // Without an answer the adapter joins by itself after 5 seconds.
        let waited = answered.elapsed();
        assert!(waited < Duration::from_secs(2), "{answer}: {waited:?}");
        session.server.say(":hermes!b@h JOIN #test").await;
        session.started().await;
        session.close().await;
    }
}

#[tokio::test]
async fn a_silent_nickserv_delays_joining_only_briefly() {
    let mut session = Session::connect(json!({"nickserv_password": NICKSERV_REPLY})).await;
    session.server.say(":srv 001 hermes :Welcome").await;
    session.server.expect("PRIVMSG NickServ :IDENTIFY").await;
    let asked = Instant::now();
    session.server.expect("JOIN #test").await;
    let waited = asked.elapsed();
    assert!(waited >= Duration::from_secs(4), "{waited:?}");
    assert!(waited <= Duration::from_secs(10), "{waited:?}");
    session.server.say(":hermes!b@h JOIN #test").await;
    session.started().await;
    session.close().await;
}

#[tokio::test]
async fn a_fallback_nick_never_sends_the_nickserv_password() {
    let mut session = Session::connect(json!({"nickserv_password": NICKSERV_REPLY})).await;
    session
        .server
        .say(":srv 433 * hermes :Nickname in use")
        .await;
    session.server.expect("NICK hermes_").await;
    session.server.say(":srv 001 hermes_ :Welcome").await;
    session.server.expect("JOIN #test").await;
    session.server.say(":hermes_!b@h JOIN #test").await;
    session.started().await;
    session.close().await;
}

#[tokio::test]
async fn channels_need_a_channel_prefix() {
    for (channel, valid) in [
        ("#a, &b", true),
        ("nick", false),
        ("#a,b", false),
        ("NickServ", false),
    ] {
        let config = json!({"server": "irc.example.test", "channel": channel});
        let config = serde_json::from_value(config).expect("IRC config");
        assert_eq!(IrcAdapter::new(config).is_ok(), valid, "{channel}");
    }
}
