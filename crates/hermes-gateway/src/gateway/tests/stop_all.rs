// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use crate::test_support::{capture_logs, test_adapter};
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

test_adapter!(StoppingAdapter {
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

    fn is_running(&self) -> bool {
        true
    }

    fn platform_name(&self) -> &str {
        self.name
    }
});

fn sorted<T: Clone + Ord>(items: &Mutex<Vec<T>>) -> Vec<T> {
    let mut items = items.lock().unwrap().clone();
    items.sort();
    items
}

#[tokio::test(start_paused = true)]
async fn adapters_that_never_stop_are_named_and_do_not_hold_up_the_rest() {
    let (logged, _guard) = capture_logs();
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
    let mut failures = sorted(&logged);
    failures.retain(|message| message.starts_with("Error stopping adapter"));
    assert_eq!(
        failures,
        ["hung-a", "hung-b"].map(|name| format!(
            "Error stopping adapter '{name}': Platform error: gave no answer within 5s"
        ))
    );
}
