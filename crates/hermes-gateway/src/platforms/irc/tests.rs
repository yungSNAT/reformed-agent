// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Recorded-fixture unit and loopback TCP server tests for the pure-Rust IRC adapter.
//!
//! Explicitly not live-tested against a hosted IRC network.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Mutex};

use hermes_config::PlatformConfig;
use hermes_core::traits::{ParseMode, PlatformAdapter};

use crate::gateway::IncomingMessage;

use super::config::parse_use_tls;
use super::protocol::{
    chunk_utf8_line, extract_nick, is_valid_irc_token, join_lines, next_collision_nick,
    parse_inbound_privmsg, parse_irc_message, prepare_privmsg_lines, strip_irc_control_chars,
    strip_markdown,
};
use super::transport::{build_tls_connection, write_irc_line};
use super::{IrcAdapter, IrcConfig};

#[test]
fn protocol_parsing_sanitisation_and_utf8_chunking_are_safe() {
    let msg = parse_irc_message(":alice!u@h PRIVMSG #hermes :hello world\r\n");
    assert_eq!(extract_nick(&msg.prefix), "alice");
    assert_eq!(msg.command, "PRIVMSG");
    assert_eq!(msg.params, vec!["#hermes", "hello world"]);
    assert_eq!(parse_irc_message(":onlyprefix").command, "");

    assert!(is_valid_irc_token("#hermes") && !is_valid_irc_token("#bad\r\nQUIT"));
    for bad in [
        ":leading",
        "has space",
        "#a,#b",
        "nick\x01",
        "nick\x07",
        "nick\x7f",
        "nick\u{00a0}x",
        "nick\u{0080}x",
    ] {
        assert!(!is_valid_irc_token(bad), "{bad:?}");
    }
    assert_eq!(strip_irc_control_chars("a\rb\nc\0d\x01e"), "abcde");
    let mut sink = Vec::<u8>::new();
    assert!(write_irc_line(&mut sink, "PING :ok").is_ok());
    for bad_line in ["A\rB", "A\nB", "A\0B"] {
        assert!(write_irc_line(&mut sink, bad_line).is_err(), "{bad_line:?}");
    }
    assert_eq!(strip_markdown(""), "");
    let plain =
        strip_markdown("**hi** *there* `x` ![alt](https://i.test/a.png) [doc](https://d.test)");
    assert!(plain.contains("hi there x") && plain.contains("https://i.test/a.png"));
    assert!(plain.contains("doc (https://d.test)"));

    assert_eq!(next_collision_nick("bot", "bot"), "bot_");
    assert_eq!(next_collision_nick("bot", "bot_"), "bot_1");
    assert_eq!(next_collision_nick("bot", "bot_1"), "bot_2");

    let chunks = chunk_utf8_line("alpha beta gamma delta", 11);
    assert!(chunks.len() >= 2 && chunks.iter().all(|c| c.len() <= 11));
    assert_eq!(chunk_utf8_line("      hello", 5), vec!["hello"]);
    assert_eq!(chunk_utf8_line("🎉", 2), vec!["🎉"]);
    assert_eq!(chunk_utf8_line("🎉ab", 1), ["🎉", "a", "b"]);
    assert_eq!(chunk_utf8_line("ab cdEF", 6), ["ab cdE", "F"]);
    assert_eq!(chunk_utf8_line("abc defghi", 6), ["abc", "defghi"]);
    assert_eq!(
        prepare_privmsg_lines("**hi**\n\nline2", 450, true),
        vec!["hi", "line2"]
    );
}

#[test]
fn outbound_frames_respect_the_wire_limit_before_writing() {
    use super::protocol::privmsg_wire_room;

    // ":bot!" + 10 + "@" + 63 + " " is 80 bytes and "PRIVMSG #a :" is 12.
    assert_eq!(privmsg_wire_room("bot", "#a"), 510 - 80 - 12);
    assert_eq!(privmsg_wire_room("longer-bot", "#a"), 510 - 87 - 12);
    assert_eq!(privmsg_wire_room("bot", "#café"), 510 - 80 - 16);
    assert_eq!(privmsg_wire_room("bot", &"a".repeat(500)), 0);
    let mut wire = Vec::new();
    let full = "é".repeat(255);
    write_irc_line(&mut wire, &full).expect("510 bytes plus CRLF");
    assert_eq!(wire.len(), 512);
    let error = write_irc_line(&mut wire, &format!("{full}x")).expect_err("511 bytes");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(wire.len(), 512, "oversized line was partly written");
}

#[test]
fn joins_share_a_line_up_to_the_wire_limit() {
    let long = format!("#{}", "a".repeat(251));
    let full = join_lines([long.as_str(), long.as_str()].into_iter());
    assert_eq!(full, [format!("JOIN {long},{long}")]);
    assert_eq!(full[0].len(), 510);

    let longer = format!("{long}a");
    let split = join_lines([long.as_str(), longer.as_str(), "#b"].into_iter());
    assert_eq!(split, [format!("JOIN {long}"), format!("JOIN {longer},#b")]);
}

#[test]
fn inbound_privmsg_filters_channels_ctcp_and_self() {
    assert!(parse_inbound_privmsg("bot", "#c", "bot: hi", "bot").is_none());
    assert!(parse_inbound_privmsg("alice", "#c", "\x01VERSION\x01", "bot").is_none());
    assert!(parse_inbound_privmsg("alice", "#c", "unaddressed", "bot").is_none());
    assert!(parse_inbound_privmsg("alice", "#c", "bot: ", "bot").is_none());

    let chan =
        parse_inbound_privmsg("Alice", "#hermes", "BOT: status", "bot").expect("addressed channel");
    assert_eq!(
        (chan.chat_id.as_str(), chan.text.as_str(), chan.is_dm),
        ("#hermes", "status", false)
    );
    for text in ["bot, hi", "bot hi"] {
        let addressed = parse_inbound_privmsg("alice", "#c", text, "bot").expect(text);
        assert_eq!(addressed.text, "hi", "{text}");
    }
    let dm =
        parse_inbound_privmsg("alice", "bot", "\x01ACTION waves\x01", "bot").expect("dm action");
    assert_eq!(
        (dm.chat_id.as_str(), dm.text.as_str(), dm.is_dm),
        ("alice", "* alice waves", true)
    );
    assert!(parse_inbound_privmsg("alice", "$*", "hi", "bot").is_none());
    assert!(parse_inbound_privmsg("", "bot", "hi", "bot").is_none());
    assert!(parse_inbound_privmsg("BOT", "bot", "hi", "bot").is_none());
}

#[test]
fn irc_prompt_overrides_are_explicit_and_fail_closed() {
    let platform = PlatformConfig {
        token: Some("fixture-pass".into()),
        allowed_users: vec!["carol".into()],
        ..Default::default()
    };
    let cfg = IrcConfig::with_env(&platform, |key| match key {
        "IRC_ALLOWED_USERS" => Some(" alice, ,Bob ".into()),
        "IRC_ALLOW_ALL_USERS" => Some("typo".into()),
        "IRC_USE_TLS" => Some("no".into()),
        _ => None,
    });
    assert_eq!(cfg.allowed_users, ["alice", "Bob"]);
    assert!(!cfg.allow_all_users);
    assert_eq!((cfg.port, cfg.use_tls), (6667, false));
    assert_eq!(cfg.server_password.as_deref(), Some("fixture-pass"));
    let defaults = IrcConfig::with_env(&platform, |_| None);
    assert_eq!(defaults.allowed_users, ["carol"]);
    assert_eq!((defaults.port, defaults.use_tls), (6697, true));
    assert!(!defaults.allow_all_users && !defaults.allow_unverified_nicks);
    let cfg = IrcConfig::with_env(&platform, |key| match key {
        "IRC_PORT" => Some("1234".into()),
        "IRC_ALLOW_ALL_USERS" | "IRC_ALLOW_UNVERIFIED_NICKS" => Some("yes".into()),
        _ => None,
    });
    assert!(cfg.allow_all_users && cfg.allow_unverified_nicks);
    assert_eq!(cfg.port, 1234);
}

#[test]
fn config_parsing_and_validation_reject_unsafe_values() {
    assert!(parse_use_tls("ture") && parse_use_tls("on") && parse_use_tls("yes"));
    assert!(!parse_use_tls("false") && !parse_use_tls("0") && !parse_use_tls("NO"));
    let mut extra = HashMap::new();
    extra.insert("server".into(), json!("127.0.0.1"));
    extra.insert("port".into(), json!(6667));
    extra.insert("nickname".into(), json!("hermes"));
    extra.insert("channel".into(), json!("#a, #b"));
    extra.insert("use_tls".into(), json!(false));
    extra.insert("server_password".into(), json!("srv-pw"));
    extra.insert("nickserv_password".into(), json!("ns-pw"));
    extra.insert("allow_all_users".into(), json!(true));
    extra.insert("allow_unverified_nicks".into(), json!(true));
    extra.insert("max_message_length".into(), json!(300));
    let platform = PlatformConfig {
        enabled: true,
        allowed_users: vec!["alice".into()],
        extra,
        ..Default::default()
    };
    let cfg = IrcConfig::with_env(&platform, |_| None);
    assert!(cfg.allow_unverified_nicks);
    let dbg = format!("{cfg:?}");
    assert!(dbg.contains("server_password") && dbg.contains("fp="));
    assert!(!dbg.contains("srv-pw") && !dbg.contains("ns-pw"));
    assert_eq!(
        (cfg.port, cfg.use_tls, cfg.max_message_length),
        (6667, false, 300)
    );
    assert_eq!(
        IrcAdapter::new(cfg.clone())
            .expect("adapter")
            .config()
            .nickname,
        "hermes"
    );
}

#[test]
fn config_validation_rejects_unsafe_values() {
    let cfg = IrcConfig {
        server: "127.0.0.1".into(),
        port: 6667,
        nickname: "hermes".into(),
        channel: "#a".into(),
        use_tls: false,
        server_password: None,
        nickserv_password: None,
        allowed_users: Vec::new(),
        allow_unverified_nicks: false,
        allow_all_users: false,
        max_message_length: 300,
    };
    let mut ipv6 = cfg.clone();
    ipv6.server = "::1".into();
    assert!(IrcAdapter::new(ipv6).is_ok());
    let mut bad = cfg.clone();
    bad.server = "bad host".into();
    assert!(IrcAdapter::new(bad).is_err());
    let mut bad_port = cfg.clone();
    bad_port.port = 0;
    assert!(IrcAdapter::new(bad_port).is_err());
    let mut bad_nick = cfg.clone();
    bad_nick.nickname = "a\nb".into();
    assert!(IrcAdapter::new(bad_nick).is_err());
    let mut bad_chan = cfg.clone();
    bad_chan.channel = "".into();
    assert!(IrcAdapter::new(bad_chan).is_err());
    let mut bad_pw = cfg;
    bad_pw.server_password = Some("ok\r\nQUIT".into());
    assert!(IrcAdapter::new(bad_pw).is_err());
    assert!(build_tls_connection("irc.example.test").is_ok());
    assert!(build_tls_connection("invalid host name!").is_err());
}

async fn spawn_mock_irc_server() -> (u16, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_bg = Arc::clone(&seen);
    let task = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let (r, mut w) = stream.into_split();
        let mut lines = BufReader::new(r).lines();
        let mut collided = false;
        while let Ok(Some(line)) = lines.next_line().await {
            seen_bg.lock().await.push(line.clone());
            if line.starts_with("NICK ") && !collided {
                collided = true;
                let _ = w.write_all(b":srv 433 * hermes :Nickname in use\r\n").await;
            } else if line.starts_with("NICK ") {
                let nick = line.trim_start_matches("NICK ").trim();
                let _ = w
                    .write_all(format!(":srv 001 {nick} :Welcome\r\n").as_bytes())
                    .await;
                let _ = w.write_all(b"PING :tok-42\r\x00\r\n").await;
                let _ = w
                    .write_all(format!(":{nick}!b@h NICK bad,nick\r\n").as_bytes())
                    .await;
                let _ = w
                    .write_all(format!(":{nick}!b@h NICK {nick}2\r\n").as_bytes())
                    .await;
            } else if line.starts_with("JOIN ") {
                let _ = w.write_all(b":hermes_2!b@h JOIN #hermes\r\n").await;
                let _ = w
                    .write_all(b":alice!u@h PRIVMSG #hermes :hermes_2: ping\r\n")
                    .await;
            } else if line == "PRIVMSG #hermes :pong" {
                w.write_all(b":alice!u@h PRIVMSG #hermes :hermes_2: received\r\n")
                    .await
                    .expect("acknowledge pong");
            } else if line.starts_with("QUIT") {
                break;
            }
        }
    });
    (port, seen, task)
}

fn fixture_irc_adapter(port: u16, use_tls: bool) -> IrcAdapter {
    IrcAdapter::new(IrcConfig {
        server: "127.0.0.1".into(),
        port,
        nickname: "hermes".into(),
        channel: "#hermes".into(),
        use_tls,
        server_password: Some("srv-secret".into()),
        nickserv_password: Some("ns-secret".into()),
        allowed_users: vec!["alice!u@h".into()],
        allow_unverified_nicks: false,
        allow_all_users: false,
        max_message_length: 400,
    })
    .expect("adapter")
}

#[tokio::test]
async fn recorded_fixture_loopback_irc_session_lifecycle() {
    let (port, seen, server_task) = spawn_mock_irc_server().await;
    let adapter = fixture_irc_adapter(port, false);
    assert_eq!(adapter.platform_name(), "irc");
    assert!(adapter.splits_long_messages());
    assert!(adapter
        .send_message("#hermes", "early", None)
        .await
        .is_err());

    let (tx, mut rx) = mpsc::channel::<IncomingMessage>(8);
    adapter.set_inbound_sender(tx).await;
    adapter.start().await.expect("start irc");
    assert!(adapter.is_running());

    let inbound = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
        .await
        .expect("inbound timeout")
        .expect("inbound msg");
    assert_eq!(
        (inbound.chat_id.as_str(), inbound.text.as_str()),
        ("#hermes", "ping")
    );

    // The relayed line is ":hermes_2!" + 10 + "@" + 63 + " PRIVMSG " + target + " :" + text.
    let exact = "b".repeat(411);
    adapter
        .send_message(&exact, "🎉", None)
        .await
        .expect("a 510-byte frame fits");
    let long_target = "a".repeat(413);
    assert!(
        adapter
            .send_message(&long_target, "a\n🎉", None)
            .await
            .is_err(),
        "a multi-byte character cannot fit the remaining 2 bytes"
    );
    adapter
        .send_message("#hermes", "**pong**", Some(ParseMode::Markdown))
        .await
        .expect("send");
    adapter
        .edit_message("#hermes", "1", "noop")
        .await
        .expect("edit noop");
    assert!(adapter
        .send_file("#hermes", "/tmp/x.txt", Some("Note"))
        .await
        .is_err());
    assert!(adapter.send_message("#bad\r\n", "x", None).await.is_err());

    let ack = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
        .await
        .expect("ack timeout")
        .expect("server acknowledgement");
    assert_eq!(ack.text, "received");
    adapter.stop().await.expect("stop");
    assert!(!adapter.is_running());
    server_task.await.expect("mock server");

    let transcript = seen.lock().await.join("\n");
    assert!(transcript.contains("PASS :srv-secret") && transcript.contains("PONG :tok-42"));
    assert!(
        !transcript.contains("ns-secret"),
        "identified as another nick"
    );
    assert!(transcript.contains("JOIN #hermes") && transcript.contains("PRIVMSG #hermes :pong"));
    assert!(transcript.contains(&format!("PRIVMSG {exact} :🎉")));
    assert!(!transcript.contains("x.txt"));
    assert!(
        !transcript.contains(&long_target),
        "sent part of an invalid message"
    );
    assert!(adapter.inbound_tx.read().await.is_some());
}

async fn serve_welcome(stream: tokio::net::TcpStream) {
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.starts_with("NICK ") {
            let _ = w.write_all(b":srv 001 hermes2 :Welcome\r\n").await;
        } else if line.starts_with("JOIN ") {
            let _ = w.write_all(b":hermes2!b@h JOIN #hermes\r\n").await;
        } else if line.starts_with("QUIT") {
            break;
        }
    }
}

#[tokio::test]
async fn restart_replaces_existing_session_and_resets_nick() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel::<()>();
    let srv = tokio::spawn(async move {
        let Ok((s1, _)) = listener.accept().await else {
            return;
        };
        let t1 = tokio::spawn(serve_welcome(s1));
        let Ok((s2, _)) = listener.accept().await else {
            return;
        };
        drop(listener);
        let _ = dropped_tx.send(());
        serve_welcome(s2).await;
        let _ = t1.await;
    });
    let adapter = fixture_irc_adapter(port, false);
    adapter.start().await.expect("first start");
    assert_eq!(adapter.current_nick.read().await.as_str(), "hermes2");
    adapter.start().await.expect("second start replaces first");
    assert!(adapter.is_running());
    let _ = dropped_rx.await;
    assert!(adapter.start().await.is_err());
    assert!(!adapter.is_running());
    let _ = srv.await;
}

#[tokio::test]
async fn tls_mode_against_plain_socket_fails_closed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let dropper = tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let _ = s.write_all(b"NOT-TLS\r\n").await;
        }
    });
    let adapter = IrcAdapter::new(IrcConfig {
        server: "127.0.0.1".into(),
        port,
        nickname: "hermes".into(),
        channel: "#hermes".into(),
        use_tls: true,
        server_password: None,
        nickserv_password: None,
        allowed_users: Vec::new(),
        allow_unverified_nicks: false,
        allow_all_users: true,
        max_message_length: 400,
    })
    .expect("tls adapter");
    assert!(adapter.start().await.is_err());
    assert!(!adapter.is_running());
    let _ = dropper.await;
}

#[tokio::test]
async fn server_disconnect_marks_adapter_stopped() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (disconnect, registered) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (r, mut w) = stream.into_split();
        let mut lines = BufReader::new(r).lines();
        while let Some(line) = lines.next_line().await.expect("registration line") {
            if line.starts_with("NICK ") {
                w.write_all(b":srv 001 hermes2 :Welcome\r\n:hermes2!b@h JOIN #hermes\r\n")
                    .await
                    .expect("welcome and join");
                registered.await.expect("registration completed");
                w.shutdown().await.expect("disconnect");
                return;
            }
        }
        panic!("client disconnected before NICK");
    });
    let adapter = fixture_irc_adapter(port, false);
    adapter.start().await.expect("start");
    assert!(adapter.is_running());
    disconnect.send(()).expect("release server");
    server.await.expect("server task");
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while adapter.is_running() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("adapter stops on EOF");
    adapter.stop().await.expect("clean up session");
}
