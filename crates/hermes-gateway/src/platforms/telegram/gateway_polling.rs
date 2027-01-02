// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::time::Duration;

use hermes_core::errors::GatewayError;
use hermes_core::traits::PlatformAdapter;

use super::CallbackQuery;
use super::IncomingMessage;
use super::TelegramAdapter;
use super::TelegramTextBatcher;
use super::Update;
use crate::gateway::IncomingMessage as GatewayIncomingMessage;
use crate::gateway::IncomingSender;
use crate::Gateway;

#[path = "attachments.rs"]
mod attachments;

#[path = "poll_checkpoint.rs"]
pub(super) mod poll_checkpoint;

#[path = "quote_trust.rs"]
pub(super) mod quote_trust;

use poll_checkpoint::TelegramPollCheckpointTracker;

fn telegram_should_batch_text(msg: &IncomingMessage) -> bool {
    msg.text
        .as_deref()
        .map(|text| !text.trim().is_empty())
        .unwrap_or(false)
        && !msg.is_voice
        && !msg.is_photo
        && !msg.is_sticker
        && !msg.is_document
        && !msg.is_video
        && msg.callback_query_id.is_none()
        && msg.callback_data.is_none()
        && (msg.user_id.is_some() || msg.sender_chat_id.is_some())
}

fn telegram_is_command(msg: &IncomingMessage) -> bool {
    !msg.is_forwarded
        && msg
            .text
            .as_deref()
            .is_some_and(|text| text.trim_start().starts_with('/'))
}

fn telegram_routable_topic_thread(thread_id: Option<i64>) -> Option<i64> {
    match thread_id {
        Some(id) if id > 1 => Some(id),
        _ => None,
    }
}

const TELEGRAM_POLLING_RECONNECT_ERROR_THRESHOLD: u64 = 3;

const TELEGRAM_POLLING_STOPPED_RECHECK_MS: u64 = 500;

fn telegram_polling_should_pause_for_reconnect(consecutive_errors: u64) -> bool {
    consecutive_errors >= TELEGRAM_POLLING_RECONNECT_ERROR_THRESHOLD
}

fn telegram_gateway_message(msg: IncomingMessage) -> GatewayIncomingMessage {
    let text = msg.text.unwrap_or_else(|| {
        if msg.is_voice {
            "[voice message]".to_string()
        } else if msg.is_photo {
            "[photo message]".to_string()
        } else if msg.is_video {
            "[video message]".to_string()
        } else {
            "[unsupported message]".to_string()
        }
    });
    let user_id = msg
        .user_id
        .map(|id| id.to_string())
        .or(msg.username)
        .unwrap_or_else(|| "unknown".to_string());

    let thread_id = telegram_routable_topic_thread(msg.message_thread_id);
    let chat_id = match thread_id {
        Some(thread_id) => format!("{}:{}", msg.chat_id, thread_id),
        _ => msg.chat_id.to_string(),
    };

    GatewayIncomingMessage {
        platform: "telegram".to_string(),
        chat_id,
        user_id,
        text,
        message_id: Some(msg.message_id.to_string()),
        thread_id: thread_id.map(|id| id.to_string()),
        is_dm: msg.chat_id > 0,
    }
}

fn telegram_sender(msg: &IncomingMessage) -> IncomingSender {
    IncomingSender {
        is_forwarded: msg.is_forwarded,
        ..IncomingSender::human()
    }
}

async fn route_telegram_message(gateway: &Gateway, msg: IncomingMessage) {
    let sender = telegram_sender(&msg);
    let incoming = telegram_gateway_message(msg);
    if let Err(err) = gateway.route_message_from_sender(&incoming, sender).await {
        tracing::warn!("Failed to route telegram message: {}", err);
    }
}

async fn route_ready_telegram_messages(gateway: &Gateway, batcher: &mut TelegramTextBatcher) {
    for msg in batcher.drain_ready() {
        route_telegram_message(gateway, msg).await;
    }
}

fn approval_callback_query(update: &Update) -> Option<&CallbackQuery> {
    update.callback_query.as_ref().filter(|query| {
        query
            .data
            .as_deref()
            .is_some_and(|data| data.starts_with("approval:"))
    })
}

impl TelegramAdapter {
    async fn prepare_poll_cycle(
        &self,
        webhook_cleared: &mut bool,
        checkpoint_ready: &mut bool,
        checkpoint: &mut TelegramPollCheckpointTracker,
    ) -> std::io::Result<()> {
        if !*checkpoint_ready {
            self.initialize_poll_checkpoint(checkpoint, poll_checkpoint::unix_time_ms())
                .await?;
            *checkpoint_ready = true;
        }
        if !*webhook_cleared {
            if let Err(err) = self.delete_webhook(false).await {
                tracing::warn!("Telegram deleteWebhook before polling failed: {}", err);
            }
            *webhook_cleared = true;
        }
        Ok(())
    }

    async fn handle_polled_update(
        &self,
        gateway: &Gateway,
        update: Update,
        batch_delay: Duration,
        text_batcher: &mut TelegramTextBatcher,
    ) {
        if !self.should_process_update(&update) {
            return;
        }
        if let Some(query) = approval_callback_query(&update) {
            if let Err(err) = self.handle_approval_callback(query).await {
                tracing::warn!("Failed to handle telegram approval callback: {}", err);
            }
            return;
        }
        let Some(mut msg) = self.parse_update_with_quote_trust(&update) else {
            return;
        };
        // Telegram sends the batch of a cut-off turn again. Joined texts go by the id of the
        // last one, so text that waits here belongs to that turn. A photo or file overtakes
        // waiting text, which then never ran. A button has no id of its own.
        if msg.callback_query_id.is_none()
            && gateway.was_cut_off(&telegram_gateway_message(msg.clone()))
        {
            if telegram_should_batch_text(&msg) {
                text_batcher.take_from_sender_of(&msg);
            }
            return;
        }
        // Joined to earlier text, a command such as `/stop` would reach the agent as words.
        let is_command = telegram_is_command(&msg);
        if is_command {
            if let Some(earlier) = text_batcher.take_from_sender_of(&msg) {
                route_telegram_message(gateway, earlier).await;
            }
        } else {
            self.attach_sent_file(gateway, &update, &mut msg).await;
        }
        if is_command || batch_delay.is_zero() || !telegram_should_batch_text(&msg) {
            route_telegram_message(gateway, msg).await;
        } else {
            text_batcher.enqueue(msg);
        }
    }

    async fn dispatch_polled_batch(
        &self,
        gateway: &Gateway,
        updates: Vec<Update>,
        batch_delay: Duration,
        text_batcher: &mut TelegramTextBatcher,
    ) {
        for update in updates {
            self.handle_polled_update(gateway, update, batch_delay, text_batcher)
                .await;
        }
        while text_batcher.pending_len() > 0 {
            tokio::time::sleep(batch_delay).await;
            route_ready_telegram_messages(gateway, text_batcher).await;
        }
    }

    async fn handle_poll_backoff(&self, error: GatewayError, delay_ms: u64) {
        let consecutive_errors = self.consecutive_error_count();
        if telegram_polling_should_pause_for_reconnect(consecutive_errors) {
            tracing::warn!(
                consecutive_errors,
                error = %error,
                "Telegram polling exceeded reconnect threshold; pausing poll loop until gateway watcher restarts adapter"
            );
            self.mark_polling_unhealthy();
            return;
        }
        tracing::warn!(
            consecutive_errors,
            delay_ms,
            error = %error,
            "Telegram polling error; backing off"
        );
        self.sleep_backoff().await;
    }

    /// Routes updates while the Telegram gateway sidecar is running.
    pub async fn poll_gateway(&self, gateway: &Gateway) {
        let mut checkpoint = TelegramPollCheckpointTracker::for_token(&self.config().token);
        let batch_delay = Duration::from_millis(self.config().text_batch_delay_ms);
        let mut text_batcher = TelegramTextBatcher::new(batch_delay);
        let mut webhook_cleared = false;
        let mut checkpoint_ready = false;
        loop {
            if !self.is_running() {
                webhook_cleared = false;
                tokio::time::sleep(Duration::from_millis(TELEGRAM_POLLING_STOPPED_RECHECK_MS))
                    .await;
                continue;
            }
            if !self.config().polling {
                tokio::time::sleep(Duration::from_millis(TELEGRAM_POLLING_STOPPED_RECHECK_MS))
                    .await;
                continue;
            }
            if let Err(error) = self
                .prepare_poll_cycle(&mut webhook_cleared, &mut checkpoint_ready, &mut checkpoint)
                .await
            {
                tracing::warn!(%error, "Cannot read Telegram poll checkpoint, retrying before polling");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
            route_ready_telegram_messages(gateway, &mut text_batcher).await;
            let result = self
                .poll_and_dispatch(
                    &mut checkpoint,
                    poll_checkpoint::unix_time_ms,
                    async |updates| {
                        self.dispatch_polled_batch(
                            gateway,
                            updates,
                            batch_delay,
                            &mut text_batcher,
                        )
                        .await;
                    },
                )
                .await;
            if let Err((error, delay_ms)) = result {
                self.handle_poll_backoff(error, delay_ms).await;
            }
        }
    }
}

#[cfg(test)]
#[path = "gateway_polling_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "batch_isolation_tests.rs"]
mod batch_isolation_tests;

#[cfg(test)]
#[path = "forwarded_tests.rs"]
mod forwarded_tests;

#[cfg(test)]
#[path = "bot_username_tests.rs"]
mod bot_username_tests;

#[cfg(test)]
#[path = "conformance_tests.rs"]
mod conformance_tests;

#[cfg(test)]
#[path = "gateway_polling_trust_tests.rs"]
mod trust_tests;
