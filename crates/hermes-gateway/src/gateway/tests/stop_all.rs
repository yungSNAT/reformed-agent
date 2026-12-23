use super::*;
use async_trait::async_trait;
use hermes_config::session::SessionConfig;
use std::sync::Mutex;
use tokio::time::{sleep, timeout, Instant};

/// The names of the adapters that reached one point of their stop.
type Names = Arc<Mutex<Vec<&'static str>>>;

struct StoppingAdapter {
    name: &'static str,
    /// `None` never answers.
    stops_after: Option<Duration>,
    asked: Names,
    stopped: Names,
}

#[async_trait]
impl PlatformAdapter for StoppingAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        self.asked.lock().unwrap().push(self.name);
        match self.stops_after {
            Some(wait) => sleep(wait).await,
            None => std::future::pending().await,
        }
        self.stopped.lock().unwrap().push(self.name);
        Ok(())
    }

    async fn send_message(
        &self,
        _chat_id: &str,
        _text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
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
        true
    }

    fn platform_name(&self) -> &str {
        self.name
    }
}

/// Collects the message of every warning logged on the current thread.
struct Warnings(Arc<Mutex<Vec<String>>>);

impl tracing::Subscriber for Warnings {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() == tracing::Level::WARN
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

fn sorted<T: Clone + Ord>(items: &Mutex<Vec<T>>) -> Vec<T> {
    let mut items = items.lock().unwrap().clone();
    items.sort();
    items
}

#[tokio::test(start_paused = true)]
async fn adapters_that_never_stop_are_named_and_do_not_hold_up_the_rest() {
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let _guard = tracing::subscriber::set_default(Warnings(Arc::clone(&warnings)));
    // With only 1 subscriber, tracing asks whichever thread logs first whether to keep a
    // message. That can be another test with no subscriber, so register a second one.
    let _second = tracing::Dispatch::new(Warnings(Arc::default()));

    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let gateway = Gateway::with_defaults(sessions, GatewayConfig::default());
    let (asked, stopped) = (Names::default(), Names::default());
    for (name, stops_after) in [
        ("hung-a", None),
        ("hung-b", None),
        ("quick", Some(Duration::ZERO)),
        ("slow", Some(Duration::from_secs(4))),
    ] {
        let adapter = StoppingAdapter {
            name,
            stops_after,
            asked: asked.clone(),
            stopped: stopped.clone(),
        };
        gateway.register_adapter(name, Arc::new(adapter)).await;
    }

    let started = Instant::now();
    timeout(Duration::from_secs(60), gateway.stop_all())
        .await
        .expect("a hung adapter must not hold up shutdown")
        .expect("stop");

    // One limit in all, not 1 for each hung adapter.
    assert_eq!(started.elapsed().as_secs(), 5);
    assert_eq!(sorted(&asked), ["hung-a", "hung-b", "quick", "slow"]);
    assert_eq!(sorted(&stopped), ["quick", "slow"]);
    assert_eq!(
        sorted(&warnings),
        ["hung-a", "hung-b"].map(|name| format!(
            "Error stopping adapter '{name}': Platform error: gave no answer within 5s"
        ))
    );
}
