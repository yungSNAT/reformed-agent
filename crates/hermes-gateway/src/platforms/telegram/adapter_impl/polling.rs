// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::platforms::telegram::gateway_polling::poll_checkpoint;
use crate::platforms::telegram::gateway_polling::poll_checkpoint::TelegramPollCheckpointTracker;
use crate::platforms::telegram::gateway_polling::poll_checkpoint::TelegramPollLoadOutcome;

fn last_update_id(updates: &[Update]) -> Option<i64> {
    updates
        .iter()
        .map(|update| update.update_id)
        .filter(|id| poll_checkpoint::is_valid_update_id(*id))
        .max()
}

impl TelegramAdapter {
    /// Fetch updates from Telegram using long polling.
    pub async fn get_updates(&self) -> Result<Vec<Update>, GatewayError> {
        let offset = self.poll_offset();
        let updates = self.fetch_updates(offset).await?;
        self.acknowledge_poll(offset, last_update_id(&updates));
        Ok(updates)
    }

    // After a week without updates Telegram can start a lower ID sequence.
    // Only the response for the current request offset can replace it.
    fn acknowledge_poll(&self, offset: i64, observed: Option<i64>) -> bool {
        let next = observed.map_or(offset, |id| id + 1);
        self.poll_offset
            .compare_exchange(offset, next, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Learns the bot's own name once, for the checks that look for a mention of it.
    async fn learn_bot_username(&self) -> Result<(), GatewayError> {
        if self.usable_bot_username().is_some() {
            return Ok(());
        }
        let url = format!("{}/getMe", self.api_base);
        let resp: TelegramResponse<User> = self
            .post_json_with_request_timeout(
                &url,
                &serde_json::json!({}),
                Some(self.poll_request_timeout()),
            )
            .await?;
        let error = Self::telegram_response_error("getMe", &resp);
        let username = resp
            .result
            .and_then(|me| me.username)
            .and_then(|name| Self::clean_bot_username(&name).map(str::to_owned))
            .ok_or(error)?;
        let _ = self.learned_bot_username.set(username);
        Ok(())
    }

    async fn fetch_updates(&self, offset: i64) -> Result<Vec<Update>, GatewayError> {
        // Without its name the bot would take messages that mention it for ordinary
        // chatter, and a fetched message is not delivered again.
        self.learn_bot_username().await?;

        let url = format!("{}/getUpdates", self.api_base);

        let body = serde_json::json!({
            "offset": offset,
            "timeout": self.config.poll_timeout,
            "allowed_updates": ["message", "callback_query"],
        });

        let resp: TelegramResponse<Vec<Update>> = self
            .post_json_with_request_timeout(&url, &body, Some(self.poll_request_timeout()))
            .await?;

        if !resp.ok {
            return Err(Self::telegram_response_error("getUpdates", &resp));
        }
        Ok(resp.result.unwrap_or_default())
    }

    /// Returns the current Telegram long-polling offset.
    #[must_use]
    pub fn poll_offset(&self) -> i64 {
        self.poll_offset.load(Ordering::SeqCst)
    }

    /// Restores the polling offset from a persisted `last_update_id` without
    /// ever resetting or moving an already higher offset backwards.
    pub fn restore_poll_offset_from_last_update_id(&self, last_update_id: i64) -> Option<i64> {
        if !poll_checkpoint::is_valid_update_id(last_update_id) {
            return None;
        }
        let next_offset = last_update_id.checked_add(1)?;
        let previous = self.poll_offset.fetch_max(next_offset, Ordering::SeqCst);
        Some(previous.max(next_offset))
    }

    /// Loads the persisted polling checkpoint, restores `last_update_id`
    /// continuity into `poll_offset`, and warns when resuming after a >24h gap.
    pub(in crate::platforms::telegram) async fn initialize_poll_checkpoint(
        &self,
        tracker: &mut TelegramPollCheckpointTracker,
        now_ms: i64,
    ) -> std::io::Result<TelegramPollLoadOutcome> {
        let outcome = tracker.load_at(now_ms).await?;
        if let Some(next_offset) = outcome.checkpoint.next_poll_offset() {
            self.poll_offset.fetch_max(next_offset, Ordering::SeqCst);
        }
        if let Some(ref gap) = outcome.gap {
            poll_checkpoint::log_poll_gap(gap);
        }
        Ok(outcome)
    }

    /// Sample the poll time on receipt, but acknowledge the batch only after
    /// dispatch. A cancelled handler must leave the previous cursor usable.
    pub(in crate::platforms::telegram) async fn poll_and_dispatch(
        &self,
        tracker: &mut TelegramPollCheckpointTracker,
        now_ms: impl FnOnce() -> i64,
        dispatch: impl AsyncFnOnce(Vec<Update>),
    ) -> Result<(), (GatewayError, u64)> {
        let offset = self.poll_offset();
        let updates = match self.poll_result(self.fetch_updates(offset).await) {
            PollResult::Updates(updates) => updates,
            PollResult::Backoff { error, delay_ms } => return Err((error, delay_ms)),
        };
        let received_at = now_ms();
        let last_id = last_update_id(&updates);
        dispatch(updates).await;
        if !self.acknowledge_poll(offset, last_id) {
            // A newer poll owns the checkpoint, including its timestamp.
            return Ok(());
        }
        // An empty response confirms the requested cursor, even if a different
        // tracker advanced it during an earlier dispatch. Offset zero has no
        // preceding non-negative update ID.
        let checkpoint_id = last_id.or_else(|| (0..offset).next_back());
        let record = tracker
            .record_successful_poll_at(checkpoint_id, received_at)
            .await;
        if let Some(ref gap) = record.gap {
            poll_checkpoint::log_poll_gap(gap);
        }
        if let Some(ref err) = record.persist_error {
            let checkpoint_path = tracker.path().display();
            warn!(
                path = %checkpoint_path,
                error = %err,
                "Failed to persist Telegram poll checkpoint"
            );
        }
        Ok(())
    }

    pub async fn delete_webhook(&self, drop_pending_updates: bool) -> Result<(), GatewayError> {
        let url = format!("{}/deleteWebhook", self.api_base);
        let body = serde_json::json!({ "drop_pending_updates": drop_pending_updates });
        let resp: TelegramResponse<bool> = self.post_json(&url, &body).await?;
        if resp.ok {
            Ok(())
        } else {
            Err(GatewayError::SendFailed(
                resp.description
                    .unwrap_or_else(|| "deleteWebhook failed".to_string()),
            ))
        }
    }

    /// Fetch updates with exponential backoff on failures.
    ///
    /// On success the backoff resets to zero. On failure the delay doubles
    /// each time (1 s → 2 s → 4 s … capped at 60 s). The caller can inspect
    /// `PollResult::Backoff` and decide whether to sleep or abort.
    pub async fn poll_with_backoff(&self) -> PollResult {
        self.poll_result(self.get_updates().await)
    }

    fn poll_result(&self, result: Result<Vec<Update>, GatewayError>) -> PollResult {
        match result {
            Ok(updates) => {
                self.backoff_ms.store(0, Ordering::SeqCst);
                self.consecutive_errors.store(0, Ordering::SeqCst);
                PollResult::Updates(updates)
            }
            Err(e) => {
                let prev = self.backoff_ms.load(Ordering::SeqCst);
                let next = if prev == 0 {
                    INITIAL_BACKOFF_MS
                } else {
                    (prev * 2).min(MAX_BACKOFF_MS)
                };
                self.backoff_ms.store(next, Ordering::SeqCst);

                let err_count = self.consecutive_errors.fetch_add(1, Ordering::SeqCst) + 1;
                let conflict = Self::is_polling_conflict_error(&e);
                if conflict {
                    self.mark_polling_unhealthy();
                }
                warn!(
                    consecutive_errors = err_count,
                    backoff_ms = next,
                    polling_conflict = conflict,
                    "Telegram poll failed: {}",
                    e
                );

                PollResult::Backoff {
                    error: e,
                    delay_ms: next,
                }
            }
        }
    }

    /// Convenience: sleep for the backoff delay. Should be called after
    /// receiving `PollResult::Backoff`.
    pub async fn sleep_backoff(&self) {
        let ms = self.backoff_ms.load(Ordering::SeqCst);
        if ms > 0 {
            tokio::time::sleep(tokio::time::Duration::from_millis(ms)).await;
        }
    }

    /// Return the current consecutive error count.
    pub fn consecutive_error_count(&self) -> u64 {
        self.consecutive_errors.load(Ordering::SeqCst)
    }

    pub fn polling_reconnect_threshold_reached(&self, threshold: u64) -> bool {
        threshold > 0 && self.consecutive_error_count() >= threshold
    }

    pub fn mark_polling_unhealthy(&self) {
        self.base.mark_stopped();
    }

    pub fn poll_request_timeout(&self) -> Duration {
        Duration::from_secs(
            self.config
                .poll_timeout
                .saturating_add(poll_stall_grace_seconds())
                .max(1),
        )
    }

    pub fn is_polling_conflict_error(err: &GatewayError) -> bool {
        let message = err.to_string().to_ascii_lowercase();
        message.contains("409")
            || message.contains("conflict")
            || message.contains("terminated by other getupdates request")
    }

    // -----------------------------------------------------------------------
    // Update parsing
    // -----------------------------------------------------------------------
}
