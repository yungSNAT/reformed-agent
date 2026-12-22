//! Offline IRC transport and lifecycle edge cases.

use std::io::{self, Cursor, Read, Write};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use hermes_config::PlatformConfig;
use hermes_core::traits::PlatformAdapter;
use tokio::sync::mpsc;

use super::protocol::{chunk_utf8_line, parse_inbound_privmsg, prepare_privmsg_lines};
use super::transport::{build_tls_connection, drive_irc_io};
use super::{IrcAdapter, IrcConfig};

fn minimal_config() -> IrcConfig {
    serde_json::from_str(r##"{"server":"127.0.0.1","channel":"#test"}"##)
        .expect("minimal IRC config")
}

#[test]
fn irc_defaults_and_plain_text() {
    let cfg = minimal_config();
    assert_eq!(cfg.port, 6697);
    assert!(cfg.use_tls);
    assert_eq!(
        cfg.max_message_length,
        super::protocol::DEFAULT_IRC_MAX_MESSAGE_LEN
    );
    assert_eq!(chunk_utf8_line("    abcde", 3), ["abc", "de"]);
    assert_eq!(
        prepare_privmsg_lines("**raw**", "#c", 80, true),
        ["**raw**"]
    );
    assert!(parse_inbound_privmsg("alice", "#c", "bot: ", "bot", &[], true).is_none());
}

#[test]
fn dual_stack_connection_leaves_time_for_fallback_and_tls() {
    let budget = std::time::Duration::from_secs(10);
    assert_eq!(super::transport::address_timeout(1), budget / 2);
    assert_eq!(super::transport::address_timeout(2), budget / 3);
}

#[tokio::test]
async fn cancelled_or_stalled_setup_returns_a_connection_error() {
    use hermes_core::errors::GatewayError;

    tokio::time::pause();
    let cancelled = tokio::spawn(std::future::pending::<Result<(), GatewayError>>());
    cancelled.abort();
    assert!(matches!(
        super::transport::wait_for_connection(cancelled).await,
        Err(GatewayError::ConnectionFailed(_))
    ));
    let stalled = tokio::spawn(std::future::pending::<Result<(), GatewayError>>());
    let err = super::transport::wait_for_connection(stalled)
        .await
        .expect_err("setup deadline");
    assert!(err.to_string().contains("timed out"));
}

#[tokio::test]
async fn irc_config_reads_only_fixture_environment() {
    const CHILD: &str = "IRC_TEST_CONFIG_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let config = IrcConfig::from_platform_config(&PlatformConfig::default());
        assert_eq!(config.port, 6667);
        assert!(!config.use_tls);
        assert_eq!(config.allowed_users, ["alice", "bob"]);
        return;
    }
    let mut child = tokio::process::Command::new(std::env::current_exe().expect("test executable"));
    child
        .env_clear()
        .env(CHILD, "1")
        .env("IRC_USE_TLS", "false")
        .env("IRC_ALLOWED_USERS", "alice,bob")
        .envs(Some("SystemRoot").zip(std::env::var_os("SystemRoot")))
        .envs(Some("LLVM_PROFILE_FILE").zip(std::env::var_os("LLVM_PROFILE_FILE")))
        .kill_on_drop(true)
        .args([
            "--exact",
            "platforms::irc::transport_tests::irc_config_reads_only_fixture_environment",
        ]);
    let result = tokio::time::timeout(Duration::from_secs(10), child.output())
        .await
        .expect("config child timeout")
        .expect("run config child");
    assert!(result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
}

#[tokio::test]
async fn channel_traffic_is_limited_to_configured_joins_even_with_open_senders() {
    let cfg = IrcConfig {
        channel: "#test, &Team".into(),
        allow_all_users: true,
        ..minimal_config()
    };
    let nick = tokio::sync::RwLock::new(cfg.nickname.clone());
    let (tx, mut rx) = mpsc::channel(4);
    let inbound = tokio::sync::RwLock::new(Some(tx));
    let (out, _rx) = mpsc::channel(1);
    let mut reg = None;
    for target in ["#test-other", "&other", "&team", "#Test", "hermes-bot"] {
        let raw = format!(":alice!u@h PRIVMSG {target} :hermes-bot: status");
        IrcAdapter::handle_server_line(&raw, &cfg, &[], &nick, &out, &inbound, &mut reg).await;
    }
    assert_eq!(rx.try_recv().expect("local channel").chat_id, "&team");
    assert_eq!(rx.try_recv().expect("joined channel").chat_id, "#Test");
    assert_eq!(rx.try_recv().expect("direct message").chat_id, "alice");
    assert!(rx.try_recv().is_err(), "received an unconfigured channel");
}

#[tokio::test]
async fn server_commands_ignore_unknown_blocked_and_disconnected_senders() {
    let cfg = minimal_config();
    let nick = tokio::sync::RwLock::new(cfg.nickname.clone());
    let inbound = tokio::sync::RwLock::new(None);
    let (out, mut replies) = mpsc::channel(4);
    let mut reg = None;
    let allowed = ["alice".to_owned()];
    for raw in [
        "NOTICE hello",
        "001",
        ":mallory!u@h PRIVMSG hermes-bot :ignored",
        ":alice!u@h PRIVMSG hermes-bot :no receiver",
    ] {
        IrcAdapter::handle_server_line(raw, &cfg, &allowed, &nick, &out, &inbound, &mut reg).await;
    }
    let (tx, mut incoming) = mpsc::channel(1);
    *inbound.write().await = Some(tx);
    for raw in [
        ":alice!u@h PRIVMSG hermes-bot :first",
        ":alice!u@h PRIVMSG hermes-bot :full",
        "PING :alive",
    ] {
        IrcAdapter::handle_server_line(raw, &cfg, &allowed, &nick, &out, &inbound, &mut reg).await;
    }
    assert_eq!(incoming.try_recv().expect("first message").text, "first");
    assert_eq!(
        replies.try_recv().expect("responsive to ping"),
        "PONG :alive"
    );
    assert_eq!(*nick.read().await, "hermes-bot");
}

#[tokio::test]
async fn registration_without_passwords_and_closed_writer() {
    let adapter = IrcAdapter::new(minimal_config()).expect("adapter");
    let (tx, mut rx) = mpsc::channel(4);
    adapter
        .send_registration_handshake(&tx)
        .await
        .expect("register");
    adapter.finish_post_welcome(&tx).await.expect("join");
    assert_eq!(rx.try_recv().expect("NICK"), "NICK hermes-bot");
    assert!(rx.try_recv().expect("USER").starts_with("USER "));
    assert_eq!(rx.try_recv().expect("channel"), "JOIN #test");
    drop(rx);
    assert!(adapter.send_registration_handshake(&tx).await.is_err());
    assert!(adapter.finish_post_welcome(&tx).await.is_err());
    *adapter.session.write().await = Some(super::IrcSession {
        outbound_tx: tx,
        stop_flag: Arc::new(AtomicBool::new(false)),
        reader_task: tokio::spawn(async {}),
        io_task: tokio::spawn(async {}),
    });
    assert!(adapter.send_message("#test", "text", None).await.is_err());
    adapter.stop().await.expect("close");
}

#[tokio::test]
async fn tls_io_task_closes_its_channel_on_peer_eof() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
    let stream =
        std::net::TcpStream::connect(listener.local_addr().expect("addr")).expect("connect");
    let (peer, _) = listener.accept().expect("accept");
    drop(peer);
    let tls = build_tls_connection("localhost").expect("TLS client");
    let (_tx, rx) = mpsc::channel(1);
    let (lines, mut input) = mpsc::channel(1);
    let task = IrcAdapter::spawn_io_task(
        stream,
        Some(tls),
        rx,
        lines,
        Arc::new(AtomicBool::new(false)),
    );
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("IO deadline")
        .expect("IO task");
    assert!(input.recv().await.is_none());
}

#[test]
fn oversized_input_queue_pressure_and_bad_output_end_the_pump() {
    let (tx, rx) = mpsc::channel(1);
    let (lines, mut input) = mpsc::channel(1);
    let run = Arc::new(AtomicBool::new(false));
    drive_irc_io(
        Cursor::new(b"one\ntwo\n".to_vec()),
        rx,
        lines,
        Arc::clone(&run),
    );
    assert_eq!(input.try_recv().expect("first line"), "one");
    assert!(input.is_closed() && tx.is_closed());

    let (tx, rx) = mpsc::channel(1);
    let (lines, input) = mpsc::channel(1);
    drop(input);
    let mut stream = Cursor::new(vec![b'\n'; 8192]);
    drive_irc_io(&mut stream, rx, lines, Arc::clone(&run));
    assert!(tx.is_closed());
    assert!(stream.position() < 8192, "read past the closed receiver");

    let (_tx, rx) = mpsc::channel(1);
    let (lines, mut input) = mpsc::channel(1);
    let mut oversized = vec![b'x'; 65537];
    oversized.push(b'\n');
    drive_irc_io(Cursor::new(oversized), rx, lines, Arc::clone(&run));
    assert!(input.try_recv().is_err());

    let (tx, rx) = mpsc::channel(1);
    tx.try_send("bad\nline".to_owned()).expect("outbound");
    let (lines, mut input) = mpsc::channel(1);
    drive_irc_io(Cursor::new(b"unused\n".to_vec()), rx, lines, run);
    assert!(input.try_recv().is_err());
}

#[test]
fn io_retries_interrupts_but_stops_on_connection_reset() {
    struct Interrupted(usize);
    impl Read for Interrupted {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.0 += 1;
            match self.0 {
                1 => Err(io::ErrorKind::Interrupted.into()),
                2 => Err(io::ErrorKind::ConnectionReset.into()),
                _ => panic!("retried a permanent error"),
            }
        }
    }
    impl Write for Interrupted {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("unexpected write")
        }
        fn flush(&mut self) -> io::Result<()> {
            panic!("unexpected flush")
        }
    }
    let (_tx, rx) = mpsc::channel(1);
    let (lines, _input) = mpsc::channel(1);
    let mut stream = Interrupted(0);
    drive_irc_io(&mut stream, rx, lines, Arc::new(AtomicBool::new(false)));
    assert_eq!(stream.0, 2);
}
