//! Offline IRC transport and lifecycle edge cases.

use std::io::{self, Cursor, Read, Write};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use hermes_config::PlatformConfig;
use hermes_core::traits::PlatformAdapter;
use tokio::sync::mpsc;

use super::access::SenderFilter;
use super::protocol::{chunk_utf8_line, parse_irc_message, prepare_privmsg_lines};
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
        prepare_privmsg_lines("**raw**", "#c", 80, false),
        ["**raw**"]
    );
}

#[test]
fn host_and_password_checks_reject_each_forbidden_character() {
    for host in [
        "irc,chat",
        "irc\u{a0}chat",
        "irc\u{85}chat",
        "irc\u{80}chat",
        "irc\u{7f}chat",
    ] {
        assert!(
            IrcAdapter::new(IrcConfig {
                server: host.into(),
                ..minimal_config()
            })
            .is_err(),
            "{host:?}"
        );
    }
    for password in ["a\rb", "a\nb", "a\0b"] {
        assert!(IrcAdapter::new(IrcConfig {
            nickserv_password: Some(password.into()),
            ..minimal_config()
        })
        .is_err());
    }
}

#[tokio::test]
async fn dropping_the_session_stops_its_writer_and_aborts_its_reader() {
    let (tx, _rx) = mpsc::channel(1);
    let flag = Arc::new(AtomicBool::new(false));
    let (held, closed) = tokio::sync::oneshot::channel::<()>();
    let reader_task = tokio::spawn(async move {
        let _held = held;
        std::future::pending::<()>().await;
    });
    drop(super::IrcSession {
        outbound_tx: tx,
        stop_flag: Arc::clone(&flag),
        reader_task,
        io_task: tokio::spawn(async {}),
    });
    assert!(flag.load(std::sync::atomic::Ordering::Acquire));
    tokio::time::timeout(Duration::from_secs(2), closed)
        .await
        .expect("reader aborted")
        .expect_err("reader dropped the sender");
}

#[tokio::test]
async fn explicit_termination_waits_for_the_writer() {
    let (tx, _rx) = mpsc::channel(1);
    let (done, mut observed) = tokio::sync::oneshot::channel();
    let session = super::IrcSession {
        outbound_tx: tx,
        stop_flag: Arc::new(AtomicBool::new(false)),
        reader_task: tokio::spawn(std::future::pending::<()>()),
        io_task: tokio::spawn(async move {
            tokio::task::yield_now().await;
            let _ = done.send(());
        }),
    };
    tokio::time::timeout(
        Duration::from_secs(2),
        IrcAdapter::terminate_session(session),
    )
    .await
    .expect("termination deadline");
    observed
        .try_recv()
        .expect("writer completed before termination returned");
}

#[test]
fn full_line_buffer_accepts_a_terminating_newline() {
    let (_tx, rx) = mpsc::channel(1);
    let (lines, mut input) = mpsc::channel(1);
    let mut payload = vec![b'x'; 65535];
    payload.push(b'\n');
    drive_irc_io(
        Cursor::new(payload),
        rx,
        lines,
        Arc::new(AtomicBool::new(false)),
    );
    assert_eq!(input.try_recv().expect("line at cap").command.len(), 65535);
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
        IrcAdapter::handle_server_message(
            &parse_irc_message(&raw),
            &cfg,
            &SenderFilter::from_config(&cfg),
            &nick,
            &out,
            &inbound,
            &mut reg,
        )
        .await;
    }
    assert_eq!(rx.try_recv().expect("local channel").chat_id, "&team");
    assert_eq!(rx.try_recv().expect("joined channel").chat_id, "#Test");
    assert_eq!(rx.try_recv().expect("direct message").chat_id, "alice");
    assert!(rx.try_recv().is_err(), "received an unconfigured channel");
}

#[tokio::test]
async fn server_commands_ignore_unknown_blocked_and_disconnected_senders() {
    let cfg = IrcConfig {
        allowed_users: vec!["alice!*@h".into()],
        ..minimal_config()
    };
    let nick = tokio::sync::RwLock::new(cfg.nickname.clone());
    let inbound = tokio::sync::RwLock::new(None);
    let (out, _replies) = mpsc::channel(4);
    let mut reg = None;
    let allowed = SenderFilter::from_config(&cfg);
    for raw in [
        "NOTICE hello",
        "001",
        ":server 433 * hermes-bot :nickname already in use",
        ":alice!u@h PRIVMSG hermes-bot",
        ":mallory!u@h PRIVMSG hermes-bot :ignored",
        ":alice!u@h PRIVMSG hermes-bot :no receiver",
    ] {
        IrcAdapter::handle_server_message(
            &parse_irc_message(raw),
            &cfg,
            &allowed,
            &nick,
            &out,
            &inbound,
            &mut reg,
        )
        .await;
    }
    let (tx, mut incoming) = mpsc::channel(1);
    *inbound.write().await = Some(tx);
    for raw in [
        ":alice!u@h PRIVMSG hermes-bot :first",
        ":alice!u@h PRIVMSG hermes-bot :full",
    ] {
        IrcAdapter::handle_server_message(
            &parse_irc_message(raw),
            &cfg,
            &allowed,
            &nick,
            &out,
            &inbound,
            &mut reg,
        )
        .await;
    }
    assert_eq!(incoming.try_recv().expect("first message").text, "first");
    assert!(incoming.try_recv().is_err());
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
fn ping_bypasses_both_busy_queues_between_outbound_lines() {
    struct Wire {
        input: &'static [u8],
        output: Vec<u8>,
    }
    impl Read for Wire {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }
    impl Write for Wire {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut wire = Wire {
        input: b"NOTICE :first\r\n:srv pInG :al\0ive\r\n",
        output: Vec::new(),
    };
    let (tx, rx) = mpsc::channel(2);
    tx.try_send("PRIVMSG #test :one".to_owned()).expect("one");
    tx.try_send("PRIVMSG #test :two".to_owned()).expect("two");
    let (lines, _full) = mpsc::channel(1);
    drive_irc_io(&mut wire, rx, lines, Arc::new(AtomicBool::new(false)));
    assert_eq!(
        wire.output,
        b"PRIVMSG #test :one\r\nPONG :alive\r\nPRIVMSG #test :two\r\n"
    );
}

#[test]
fn shutdown_flushes_queued_messages_before_quit() {
    let (tx, rx) = mpsc::channel(2);
    tx.try_send("first".to_owned()).expect("first");
    tx.try_send("second".to_owned()).expect("second");
    let (lines, _input) = mpsc::channel(1);
    let mut stream = Cursor::new(Vec::new());
    drive_irc_io(&mut stream, rx, lines, Arc::new(AtomicBool::new(true)));
    assert_eq!(
        stream.into_inner(),
        b"first\r\nsecond\r\nQUIT :Hermes Agent disconnecting\r\n"
    );
}

#[test]
fn invalid_pong_ends_the_connection_before_dispatching_more_messages() {
    let (_tx, rx) = mpsc::channel(1);
    let (lines, mut input) = mpsc::channel(1);
    let bytes = format!("PING :{}\r\nNOTICE :later\r\n", "a".repeat(505));
    let mut stream = Cursor::new(bytes.into_bytes());
    drive_irc_io(&mut stream, rx, lines, Arc::new(AtomicBool::new(false)));
    assert!(input.try_recv().is_err());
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
    assert_eq!(input.try_recv().expect("first line").command, "ONE");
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

#[test]
fn markdown_is_stripped_around_code_but_never_inside_it() {
    use super::protocol::strip_markdown;

    for (markdown, plain) in [
        ("**run** `rm *.log *.tmp` now", "run rm *.log *.tmp now"),
        ("`2*3*4` is *24*", "2*3*4 is 24"),
        ("see `__init__`", "see __init__"),
        ("**use `a*b*c` here**", "use a*b*c here"),
        (
            "```sh\nrm *.log *.tmp\n[x](y)\n```\n**done**",
            "rm *.log *.tmp\n[x](y)\n\ndone",
        ),
        ("```rm *.log *.tmp```", "rm *.log *.tmp"),
        ("```py\n__init__ = 2*3*4", "__init__ = 2*3*4"),
        ("\0**a** `b*c*d` 0\0", "a b*c*d 0"),
    ] {
        assert_eq!(strip_markdown(markdown), plain, "{markdown:?}");
    }
}

#[test]
fn channels_need_a_channel_prefix() {
    for (channel, valid) in [
        ("#a, &b", true),
        ("nick", false),
        ("#a,b", false),
        ("NickServ", false),
    ] {
        let config = serde_json::json!({"server": "irc.example.test", "channel": channel});
        let config = serde_json::from_value(config).expect("IRC config");
        assert_eq!(IrcAdapter::new(config).is_ok(), valid, "{channel}");
    }
}
