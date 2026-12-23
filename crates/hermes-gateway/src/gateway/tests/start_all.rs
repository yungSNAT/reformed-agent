use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Fails its first `failures` starts, then runs.
#[derive(Default)]
struct StartAdapter {
    failures: usize,
    starts: AtomicUsize,
    running: AtomicBool,
    sent: Mutex<Vec<String>>,
}

#[async_trait]
impl PlatformAdapter for StartAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        if self.starts.fetch_add(1, Ordering::SeqCst) < self.failures {
            return Err(GatewayError::ConnectionFailed("start refused".into()));
        }
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        self.running.store(false, Ordering::SeqCst);
        Ok(())
    }

    async fn send_message(
        &self,
        _chat_id: &str,
        text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.sent.lock().unwrap().push(text.to_string());
        Ok(())
    }

    async fn edit_message(
        &self,
        _chat_id: &str,
        _message_id: &str,
        _text: &str,
    ) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn send_file(
        &self,
        _chat_id: &str,
        _file_path: &str,
        _caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    fn platform_name(&self) -> &str {
        "start-test"
    }
}

/// Registers one adapter per entry, named `p0`, `p1` and so on, with that many failing starts.
async fn gateway_with(failures: &[usize]) -> (Gateway, Vec<Arc<StartAdapter>>) {
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let gw = Gateway::with_defaults(sessions, GatewayConfig::default());
    let mut adapters = Vec::new();
    for (index, &failures) in failures.iter().enumerate() {
        let adapter = Arc::new(StartAdapter {
            failures,
            ..Default::default()
        });
        gw.register_adapter(format!("p{index}"), adapter.clone())
            .await;
        adapters.push(adapter);
    }
    (gw, adapters)
}

fn running(adapters: &[Arc<StartAdapter>]) -> Vec<bool> {
    adapters.iter().map(|a| a.is_running()).collect()
}

fn starts(adapters: &[Arc<StartAdapter>]) -> Vec<usize> {
    adapters
        .iter()
        .map(|a| a.starts.load(Ordering::SeqCst))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_failed_platform_leaves_the_others_running_and_is_retried() {
    let (gw, adapters) = gateway_with(&[1, 0, 0]).await;

    gw.start_all().await.expect("healthy platforms run");
    assert_eq!(running(&adapters), [false, true, true]);

    let watcher = gw.platform_reconnect_watcher(20);
    let elapsed = tokio::time::timeout(std::time::Duration::from_secs(1), watcher).await;
    assert!(elapsed.is_err(), "the watcher never returns");
    assert_eq!(running(&adapters), [true, true, true]);
    assert_eq!(starts(&adapters), [2, 1, 1]);
}

#[tokio::test]
async fn stop_all_accepts_a_platform_that_never_started() {
    let (gw, adapters) = gateway_with(&[1, 0]).await;
    gw.start_all().await.expect("healthy platform runs");

    gw.stop_all().await.expect("stop");
    assert_eq!(running(&adapters), [false, false]);
}

#[tokio::test]
async fn start_all_fails_when_no_platform_starts() {
    let (gw, adapters) = gateway_with(&[1, 1]).await;

    let error = gw.start_all().await.expect_err("nothing started");
    assert_eq!(error.to_string(), "Connection failed: start refused");
    assert_eq!(starts(&adapters), [1, 1]);
}

#[tokio::test]
async fn start_all_accepts_a_gateway_without_platforms() {
    let (gw, _) = gateway_with(&[]).await;
    gw.start_all().await.expect("cron and webhooks still run");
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
                    self.0.lock().unwrap().push(format!("{value:?}"));
                }
            },
        );
    }
}

type Messages = Arc<Mutex<Vec<String>>>;

fn capture_logs() -> (Messages, tracing::subscriber::DefaultGuard) {
    let messages = Messages::default();
    let guard = tracing::subscriber::set_default(LogMessages(messages.clone()));
    // Another test may already have logged from the same place with no subscriber.
    tracing::callsite::rebuild_interest_cache();
    (messages, guard)
}

fn starting_with(messages: &Messages, prefix: &str) -> Vec<String> {
    let mut found = messages.lock().unwrap().clone();
    found.retain(|m| m.starts_with(prefix));
    found.sort();
    found
}

#[tokio::test]
async fn each_failed_platform_is_logged_by_name() {
    let (gw, _) = gateway_with(&[1, 0, 1]).await;
    let (messages, _guard) = capture_logs();

    gw.start_all().await.expect("healthy platform runs");

    assert_eq!(
        starting_with(&messages, "Failed to start"),
        [
            "Failed to start adapter 'p0': Connection failed: start refused",
            "Failed to start adapter 'p2': Connection failed: start refused",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn each_failed_reconnect_is_logged_by_name() {
    let (gw, adapters) = gateway_with(&[1, 0]).await;
    let (messages, _guard) = capture_logs();

    let watcher = gw.platform_reconnect_watcher(20);
    let elapsed = tokio::time::timeout(std::time::Duration::from_secs(1), watcher).await;
    assert!(elapsed.is_err(), "the watcher never returns");
    assert_eq!(running(&adapters), [false, true]);
    assert_eq!(
        starting_with(&messages, "Failed to reconnect"),
        ["Failed to reconnect adapter 'p0': Connection failed: start refused"]
    );
}

/// The send attempts counted for each saved reply still on disk.
fn attempts(home: &Path) -> Vec<u32> {
    let dir = crate::reply_recovery::records_dir(home);
    crate::reply_recovery::recovering(&dir)
        .iter()
        .map(|(_, record)| record.attempts)
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_saved_reply_waits_for_its_platform_to_start() {
    let home = tempfile::tempdir().expect("tempdir");
    left_by_an_earlier_process(home.path(), "test:down", Some("the lost answer"));
    let (gw, _) = gateway_with(&[0]).await;
    let down = Arc::new(StartAdapter {
        failures: 1,
        ..Default::default()
    });
    gw.register_adapter("test", down.clone()).await;
    gw.enable_reply_recovery(home.path(), |_| false);
    gw.start_all().await.expect("healthy platform runs");

    let secs = std::time::Duration::from_secs;
    // Longer than it takes to use every attempt and drop the record.
    let recovery = gw.recover_pending_replies_with_retries(secs(60));
    let waiting = tokio::time::timeout(secs(250), recovery).await;
    assert!(waiting.is_err(), "recovery keeps waiting");
    assert_eq!(attempts(home.path()), [0]);
    assert!(down.sent.lock().unwrap().is_empty());

    let (recovered, _) = tokio::join!(
        tokio::time::timeout(secs(100), gw.recover_pending_replies_with_retries(secs(60))),
        tokio::time::timeout(secs(100), gw.platform_reconnect_watcher(20)),
    );
    assert_eq!(recovered.expect("recovery finishes"), 1);
    assert!(attempts(home.path()).is_empty());
    assert_eq!(
        *down.sent.lock().unwrap(),
        [format!(
            "{}\n\nthe lost answer",
            crate::reply_recovery::RECOVERED_REPLY_HEADING
        )]
    );
}

#[tokio::test]
async fn a_saved_reply_waits_for_its_platform_to_be_registered() {
    let home = tempfile::tempdir().expect("tempdir");
    left_by_an_earlier_process(home.path(), "test:later", Some("the lost answer"));
    let (gw, _) = gateway_with(&[0]).await;
    gw.enable_reply_recovery(home.path(), |_| false);

    // One pass more than it takes to use every attempt and drop the record.
    for _ in 0..=crate::reply_recovery::MAX_SEND_ATTEMPTS {
        assert_eq!(gw.recover_pending_replies().await, 0);
        assert_eq!(attempts(home.path()), [0]);
    }
    gw.register_adapter("test", Arc::new(StartAdapter::default()))
        .await;
    gw.start_all().await.expect("both platforms run");
    assert_eq!(gw.recover_pending_replies().await, 1);
    assert!(attempts(home.path()).is_empty());
}
