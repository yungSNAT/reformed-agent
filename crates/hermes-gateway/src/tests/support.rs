// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Helpers that several test modules share.

use std::sync::{Arc, Mutex};

use tracing::subscriber::DefaultGuard;
use tracing::Dispatch;

/// Implement `PlatformAdapter` for a test adapter that ignores edits and files.
macro_rules! test_adapter {
    ($adapter:ty { $($own:tt)* }) => {
        #[async_trait::async_trait]
        impl hermes_core::traits::PlatformAdapter for $adapter {
            $($own)*

            async fn edit_message(
                &self,
                _chat_id: &str,
                _message_id: &str,
                _text: &str,
            ) -> Result<(), hermes_core::errors::GatewayError> {
                Ok(())
            }

            async fn send_file(
                &self,
                _chat_id: &str,
                _file_path: &str,
                _caption: Option<&str>,
            ) -> Result<(), hermes_core::errors::GatewayError> {
                Ok(())
            }
        }
    };
}
pub(crate) use test_adapter;

/// The messages logged so far.
pub(crate) type Messages = Arc<Mutex<Vec<String>>>;

struct LogMessages(Messages);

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

/// Collect the message of every event logged on the current thread until the guard is dropped.
pub(crate) fn capture_logs() -> (Messages, (DefaultGuard, Dispatch)) {
    let messages = Messages::default();
    let guard = tracing::subscriber::set_default(LogMessages(Arc::clone(&messages)));
    // With only 1 subscriber, tracing asks whichever thread logs first whether to keep a
    // message. That can be another test with no subscriber, so register a second one.
    let second = Dispatch::new(LogMessages(Messages::default()));
    (messages, (guard, second))
}
