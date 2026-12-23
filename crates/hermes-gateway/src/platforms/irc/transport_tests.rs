//! Offline IRC transport and lifecycle edge cases.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_config::PlatformConfig;
use hermes_core::traits::{ParseMode, PlatformAdapter};
use tokio::sync::{mpsc, watch, RwLock};

use super::access::SenderFilter;
use super::protocol::{chunk_utf8_line, parse_irc_message};
use super::reader::{ServerReader, SessionStatus};
use super::transport::{build_tls_connection, OutboundLine};
use super::{IrcAdapter, IrcConfig};

fn minimal_config() -> IrcConfig {
    serde_json::from_str(r##"{"server":"127.0.0.1","channel":"#test"}"##)
        .expect("minimal IRC config")
}

fn reader(
    config: IrcConfig,
    inbound: Option<mpsc::Sender<crate::gateway::IncomingMessage>>,
) -> (ServerReader, mpsc::Receiver<OutboundLine>) {
    let (outbound, replies) = mpsc::channel(4);
    let reader = ServerReader {
        filter: Arc::new(SenderFilter::from_config(&config)),
        nick: Arc::new(RwLock::new(config.nickname.clone())),
        config,
        outbound,
        inbound: Arc::new(RwLock::new(inbound)),
        status: watch::Sender::new(SessionStatus::default()),
    };
    (reader, replies)
}

fn idle_session(
    outbound_tx: mpsc::Sender<OutboundLine>,
    status: SessionStatus,
) -> super::IrcSession {
    super::IrcSession {
        outbound_tx,
        status: watch::Sender::new(status).subscribe(),
        io_alive: watch::Sender::new(()).subscribe(),
        stop_flag: Arc::new(AtomicBool::new(false)),
        reader_task: tokio::spawn(async {}),
        io_task: tokio::spawn(async {}),
    }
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
    let mut session = idle_session(tx, SessionStatus::default());
    session.stop_flag = Arc::clone(&flag);
    session.reader_task = reader_task;
    drop(session);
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
    let mut session = idle_session(tx, SessionStatus::default());
    session.reader_task = tokio::spawn(std::future::pending::<()>());
    session.io_task = tokio::spawn(async move {
        tokio::task::yield_now().await;
        let _ = done.send(());
    });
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
    let (tx, mut rx) = mpsc::channel(4);
    let (reader, _replies) = reader(cfg, Some(tx));
    for target in ["#test-other", "&other", "&team", "#Test", "hermes-bot"] {
        let raw = format!(":alice!u@h PRIVMSG {target} :hermes-bot: status");
        reader.handle(&parse_irc_message(&raw)).await;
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
    let (reader, mut replies) = reader(cfg, None);
    for raw in [
        "NOTICE hello",
        "001",
        ":server 433 * hermes-bot :nickname already in use",
        ":alice!u@h PRIVMSG hermes-bot",
        ":mallory!u@h PRIVMSG hermes-bot :ignored",
        ":alice!u@h PRIVMSG hermes-bot :no receiver",
        ":server 471 hermes-bot",
        ":alice!u@h KICK #test",
        ":hermes-bot!u@h JOIN",
        ":hermes-bot!u@h NICK bad,nick",
        ":bob!b@h NICK robert",
    ] {
        reader.handle(&parse_irc_message(raw)).await;
    }
    assert!(
        replies.try_recv().is_err(),
        "changed nick after registration"
    );
    let (tx, mut incoming) = mpsc::channel(1);
    *reader.inbound.write().await = Some(tx);
    for raw in [
        ":alice!u@h PRIVMSG hermes-bot :first",
        ":alice!u@h PRIVMSG hermes-bot :full",
    ] {
        reader.handle(&parse_irc_message(raw)).await;
    }
    assert_eq!(incoming.try_recv().expect("first message").text, "first");
    assert!(incoming.try_recv().is_err());
    assert_eq!(*reader.nick.read().await, "hermes-bot");
}

#[tokio::test]
async fn a_closed_writer_fails_startup_and_sends() {
    let adapter = IrcAdapter::new(minimal_config()).expect("adapter");
    let (tx, rx) = mpsc::channel(4);
    drop(rx);
    let mut status = SessionStatus::default();
    status.record_join("#test");
    let session = idle_session(tx, status);
    assert!(adapter.register(&session).await.is_err());
    assert!(adapter.join_channels(&session).await.is_err());
    *adapter.session.write().await = Some(session);
    for text in ["one line", "two\nlines"] {
        let error = adapter
            .send_message("#test", text, None)
            .await
            .expect_err("closed writer");
        assert!(error.to_string().contains("session ended"), "{error}");
    }
    adapter.stop().await.expect("close");
}

#[tokio::test]
async fn a_send_ends_when_the_io_thread_dies_without_dropping_its_line() {
    // Holding the receiver stands in for a line queued as the I/O thread exits.
    let (outbound, _never_read) = mpsc::channel(1);
    let (guard, io_alive) = watch::channel(());
    drop(guard);
    let sending = super::deliver(&outbound, io_alive, vec!["PRIVMSG #a :hi".into()]);
    tokio::time::timeout(Duration::from_secs(5), sending)
        .await
        .expect("send must not hang")
        .expect_err("line was never written");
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
        watch::Sender::new(()),
    );
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("IO deadline")
        .expect("IO task");
    assert!(input.recv().await.is_none());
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
        (
            "**see** https://docs.example/library/__main__.html",
            "see https://docs.example/library/__main__.html",
        ),
        ("**see https://a.test/x**", "see https://a.test/x"),
        ("https://example.test/a*b*c", "https://example.test/a*b*c"),
        ("https://a.test/**/x*1*/y", "https://a.test/**/x*1*/y"),
        ("*https://a.test/a*b*, **c**", "https://a.test/a*b, c"),
        ("https://a.test/x*-y*", "https://a.test/x-y"),
        ("**https://a.test/x**です", "https://a.test/xです"),
        (
            "[https://a.test](https://a.test)",
            "https://a.test (https://a.test)",
        ),
        ("2 * 3 * 4 and 2 ** 3 ** 4", "2 * 3 * 4 and 2 ** 3 ** 4"),
        ("a __ b __ c", "a __ b __ c"),
        ("*a* and *b*, **c** and **d**", "a and b, c and d"),
        ("__a__ and __b c__", "a and b c"),
    ] {
        assert_eq!(strip_markdown(markdown), plain, "{markdown:?}");
    }
}

#[test]
fn only_markdown_messages_are_stripped() {
    let config = minimal_config();
    for mode in [None, Some(ParseMode::Plain), Some(ParseMode::Html)] {
        let lines = super::render_lines(&config, "hermes", "#c", "**a** __b__", mode.as_ref());
        assert_eq!(lines, ["**a** __b__"], "{mode:?}");
    }
    let lines = super::render_lines(&config, "hermes", "#c", "**a**", Some(&ParseMode::Markdown));
    assert_eq!(lines, ["a"]);
}

#[test]
fn a_configured_message_length_below_the_wire_limit_is_respected() {
    let config = IrcConfig {
        max_message_length: 20,
        ..minimal_config()
    };
    let lines = super::render_lines(&config, "hermes", "#c", &"x".repeat(50), None);
    let lengths: Vec<usize> = lines.iter().map(String::len).collect();
    assert_eq!(lengths, [20, 20, 10]);
}

/// Collects the message of every event logged on the current thread.
struct LogMessages(Arc<Mutex<Vec<String>>>);

impl tracing::Subscriber for LogMessages {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                if field.name() == "message" {
                    let mut messages = self.0.lock().expect("log messages");
                    messages.push(format!("{value:?}"));
                }
            },
        );
    }
}

fn capture_logs() -> (Arc<Mutex<Vec<String>>>, tracing::subscriber::DefaultGuard) {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let guard = tracing::subscriber::set_default(LogMessages(Arc::clone(&messages)));
    // Another test may already have logged from the same place with no subscriber.
    tracing::callsite::rebuild_interest_cache();
    (messages, guard)
}

#[test]
fn only_entries_that_match_nobody_are_warned_about() {
    for (entry, warnings) in [("alice!*@trusted.example", 0), ("bob", 1)] {
        let adapter = IrcAdapter::new(IrcConfig {
            allowed_users: vec![entry.into()],
            ..minimal_config()
        })
        .expect("adapter");
        let (messages, _guard) = capture_logs();
        adapter.warn_about_ignored_entries();
        let messages = messages.lock().expect("log messages");
        assert_eq!(messages.len(), warnings, "{entry}: {messages:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_never_welcomes_the_client_fails_registration() {
    let adapter = IrcAdapter::new(minimal_config()).expect("adapter");
    let (tx, _queued) = mpsc::channel(4);
    let status = watch::Sender::new(SessionStatus::default());
    let mut session = idle_session(tx, SessionStatus::default());
    session.status = status.subscribe();
    let error = adapter
        .register(&session)
        .await
        .expect_err("no welcome arrived");
    assert!(error.to_string().contains("before 001"), "{error}");
}

#[tokio::test(start_paused = true)]
async fn unanswered_identify_and_join_warn_but_do_not_fail_startup() {
    let adapter = IrcAdapter::new(IrcConfig {
        nickserv_password: Some("ns-secret".into()),
        ..minimal_config()
    })
    .expect("adapter");
    let (tx, mut queued) = mpsc::channel(4);
    let status = watch::Sender::new(SessionStatus::default());
    let mut session = idle_session(tx, SessionStatus::default());
    session.status = status.subscribe();
    let (messages, _guard) = capture_logs();
    adapter.identify(&session).await.expect("identify");
    adapter.join_channels(&session).await.expect("join");
    assert_eq!(
        *messages.lock().expect("log messages"),
        [
            "NickServ did not answer; joining IRC channels anyway",
            "IRC server has not confirmed every channel yet",
        ]
    );
    for line in ["PRIVMSG NickServ :IDENTIFY ns-secret", "JOIN #test"] {
        assert_eq!(queued.try_recv().expect("queued line").text, line);
    }
    *adapter.session.write().await = Some(session);
    let error = adapter
        .send_message("#test", "hi", None)
        .await
        .expect_err("unconfirmed channel");
    assert!(error.to_string().contains("not joined"), "{error}");
}

#[tokio::test]
async fn a_send_during_a_reconnect_fails_at_once() {
    let adapter = IrcAdapter::new(minimal_config()).expect("adapter");
    let _reconnecting = adapter.session.write().await;
    let sending = adapter.send_message("#test", "hi", None);
    let error = tokio::time::timeout(Duration::from_secs(5), sending)
        .await
        .expect("send must not wait for the reconnect")
        .expect_err("no session yet");
    assert!(error.to_string().contains("not connected"), "{error}");
}
