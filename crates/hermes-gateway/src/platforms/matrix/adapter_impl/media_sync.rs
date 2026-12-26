// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

impl MatrixAdapter {
    /// Upload a file to the Matrix media store and return its `mxc://` URI.
    pub async fn upload_media(
        &self,
        file_bytes: Vec<u8>,
        file_name: &str,
        content_type: &str,
    ) -> Result<String, GatewayError> {
        let upload_url = format!(
            "{}/_matrix/media/v3/upload?filename={}",
            self.config.homeserver_url,
            urlencoding::encode(file_name)
        );

        let resp = self
            .client
            .post(&upload_url)
            .header("Authorization", self.auth_header())
            .header("Content-Type", content_type)
            .body(file_bytes)
            .send()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Matrix upload failed: {e}")))?;

        let result = read_matrix_json_response(
            resp,
            "Matrix upload error",
            "Matrix upload parse",
            GatewayError::SendFailed,
        )
        .await?;

        result
            .get("content_uri")
            .and_then(|v| v.as_str())
            .map(String::from)
            .ok_or_else(|| GatewayError::SendFailed("No content_uri in upload response".into()))
    }

    fn build_media_message_payload(
        mxc_uri: &str,
        file_name: &str,
        mime: &str,
        size: usize,
        caption: Option<&str>,
    ) -> serde_json::Value {
        let ext = std::path::Path::new(file_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        let msgtype = match media_category(ext) {
            "image" => "m.image",
            "video" => "m.video",
            "audio" => "m.audio",
            _ => "m.file",
        };
        serde_json::json!({
            "msgtype": msgtype,
            "body": caption.unwrap_or(file_name),
            "url": mxc_uri,
            "info": {
                "mimetype": mime,
                "size": size,
            }
        })
    }

    /// Send a media message (image/audio/video/file) to a room.
    async fn send_media_message(
        &self,
        room_id: &str,
        mxc_uri: &str,
        file_name: &str,
        mime: &str,
        size: usize,
        caption: Option<&str>,
    ) -> Result<String, GatewayError> {
        let txn_id = self.next_txn_id();
        let url = format!(
            "{}/_matrix/client/v3/rooms/{}/send/m.room.message/{}",
            self.config.homeserver_url, room_id, txn_id
        );
        let payload = Self::build_media_message_payload(mxc_uri, file_name, mime, size, caption);

        let resp = self
            .client
            .put(&url)
            .header("Authorization", self.auth_header())
            .json(&payload)
            .send()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Matrix media send failed: {e}")))?;

        read_matrix_event_id(resp, "Matrix media send error", "Matrix media parse").await
    }

    // -----------------------------------------------------------------------
    // Sync
    // -----------------------------------------------------------------------

    async fn fetch_sync_body(
        &self,
        since: Option<&str>,
    ) -> Result<serde_json::Value, GatewayError> {
        let mut url = format!(
            "{}/_matrix/client/v3/sync?timeout={}&filter={{\"room\":{{\"timeline\":{{\"limit\":{}}}}}}}",
            self.config.homeserver_url, SYNC_TIMEOUT_MS, SYNC_TIMELINE_LIMIT
        );
        if let Some(token) = since {
            url.push_str("&since=");
            url.push_str(&urlencoding::encode(token));
        }

        let resp = self
            .client
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| GatewayError::ConnectionFailed(format!("Matrix sync failed: {e}")))?;

        let status = resp.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            let text = read_bounded_text(resp, MATRIX_ERROR_BODY_MAX_BYTES).await;
            return Err(GatewayError::Auth(format!(
                "Matrix auth error ({status}): {text}"
            )));
        }
        if !status.is_success() {
            let text = read_bounded_text(resp, MATRIX_ERROR_BODY_MAX_BYTES).await;
            return Err(GatewayError::ConnectionFailed(format!(
                "Matrix sync error ({status}): {text}"
            )));
        }

        read_bounded_json(resp, MATRIX_SYNC_BODY_MAX_BYTES)
            .await
            .map_err(|e| GatewayError::ConnectionFailed(format!("Matrix sync parse failed: {e}")))
    }

    async fn run_native_sync_hooks(&self, body: &serde_json::Value) -> Result<(), GatewayError> {
        let Some(runtime) = self.ensure_native_runtime().await? else {
            return Ok(());
        };
        if let Err(err) = self.process_native_sync_changes(&runtime, body).await {
            warn!(error = %err, "Matrix native decrypt sync-change ingestion failed");
        }
        if let Err(err) = self.process_native_outgoing_requests(&runtime).await {
            warn!(error = %err, "Matrix native decrypt outgoing post-sync request handling failed");
        }
        Ok(())
    }

    /// Perform a single `/sync` call and return new messages plus the next batch token.
    pub async fn sync_once(
        &self,
        since: Option<&str>,
    ) -> Result<(Vec<IncomingMatrixMessage>, Option<String>), GatewayError> {
        if let Some(runtime) = self.ensure_native_runtime().await? {
            if let Err(err) = self.process_native_outgoing_requests(&runtime).await {
                warn!(error = %err, "Matrix native decrypt outgoing pre-sync request handling failed");
            }
        }

        let body = self.fetch_sync_body(since).await?;
        let next_batch = body
            .get("next_batch")
            .and_then(|v| v.as_str())
            .map(String::from);

        self.run_native_sync_hooks(&body).await?;

        let messages = self.parse_sync_events(&body).await;

        // Auto-join invites without blocking sync readiness on stale rooms.
        for invite in self.parse_invite_join_requests(&body) {
            self.schedule_invite_join(invite);
        }

        Ok((messages, next_batch))
    }

    /// Long-running sync loop with exponential backoff on errors.
    ///
    /// Calls `sync_once` repeatedly, passing the `since` token from each
    /// response. On transient errors the loop sleeps with exponential backoff
    /// (2s → 5s → 10s → 30s → 60s). Auth errors (401/403) cause an
    /// immediate stop.
    ///
    /// The `callback` receives each batch of messages. The loop runs until
    /// `stop()` is called.
    pub async fn sync_loop<F>(&self, mut callback: F) -> Result<(), GatewayError>
    where
        F: FnMut(Vec<IncomingMatrixMessage>) + Send,
    {
        self.sync_running.store(true, Ordering::SeqCst);
        let mut since: Option<String> = None;
        let mut backoff_idx: usize = 0;

        info!("Matrix sync loop starting");

        loop {
            if !self.base.is_running() {
                info!("Matrix sync loop: adapter stopped, exiting");
                break;
            }

            match self.sync_once(since.as_deref()).await {
                Ok((messages, next_batch)) => {
                    backoff_idx = 0;
                    since = next_batch;
                    if !messages.is_empty() {
                        debug!(count = messages.len(), "Sync delivered messages");
                        callback(messages);
                    }
                }
                Err(GatewayError::Auth(ref msg)) => {
                    error!(error = %msg, "Auth error in sync loop — stopping");
                    self.base.mark_stopped();
                    self.sync_running.store(false, Ordering::SeqCst);
                    return Err(GatewayError::Auth(msg.clone()));
                }
                Err(e) => {
                    let delay_secs = BACKOFF_STEPS[backoff_idx.min(BACKOFF_STEPS.len() - 1)];
                    warn!(
                        error = %e,
                        retry_in_secs = delay_secs,
                        "Sync error, backing off"
                    );
                    backoff_idx = (backoff_idx + 1).min(BACKOFF_STEPS.len() - 1);

                    tokio::select! {
                        _ = tokio::time::sleep(std::time::Duration::from_secs(delay_secs)) => {}
                        _ = self.stop_signal.notified() => {
                            info!("Matrix sync loop: stop signal received during backoff");
                            break;
                        }
                    }
                }
            }
        }

        self.sync_running.store(false, Ordering::SeqCst);
        info!("Matrix sync loop exited");
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Sync event parsing
    // -----------------------------------------------------------------------
}

const MATRIX_ERROR_BODY_MAX_BYTES: usize = 64 * 1024;
const MATRIX_JSON_BODY_MAX_BYTES: usize = 16 * 1024 * 1024;
const MATRIX_RPC_BODY_MAX_BYTES: usize = 32 * 1024 * 1024;
/// The first sync holds the state of every joined room, and the adapter cannot start without it.
const MATRIX_SYNC_BODY_MAX_BYTES: usize = 256 * 1024 * 1024;
const MATRIX_INITIAL_CAPACITY_MAX_BYTES: usize = 64 * 1024;

async fn read_bounded_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length().filter(|&len| len > max_bytes as u64) {
        return Err(format!(
            "response Content-Length {len} exceeds {max_bytes} byte limit"
        ));
    }
    let capacity = resp
        .content_length()
        .and_then(|n| usize::try_from(n).ok())
        .map_or(0, |n| {
            n.min(max_bytes).min(MATRIX_INITIAL_CAPACITY_MAX_BYTES)
        });
    let mut buf = Vec::with_capacity(capacity);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| e.without_url().to_string())?
    {
        if chunk.len() > max_bytes.saturating_sub(buf.len()) {
            return Err(format!("response body exceeds {max_bytes} byte limit"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn read_bounded_text(mut resp: reqwest::Response, max_bytes: usize) -> String {
    let mut buf = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        let remaining = max_bytes.saturating_sub(buf.len());
        let take = chunk.len().min(remaining);
        buf.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            return format!("{}...[truncated]", String::from_utf8_lossy(&buf));
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn read_bounded_json<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<T, String> {
    let bytes = read_bounded_bytes(resp, max_bytes).await?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

async fn check_matrix_status(
    resp: reqwest::Response,
    err_prefix: &str,
    make_err: fn(String) -> GatewayError,
) -> Result<reqwest::Response, GatewayError> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let text = read_bounded_text(resp, MATRIX_ERROR_BODY_MAX_BYTES).await;
    Err(make_err(format!("{err_prefix}: {text}")))
}

async fn read_matrix_json_response(
    resp: reqwest::Response,
    err_prefix: &str,
    parse_prefix: &str,
    make_err: fn(String) -> GatewayError,
) -> Result<serde_json::Value, GatewayError> {
    let resp = check_matrix_status(resp, err_prefix, make_err).await?;
    read_bounded_json(resp, MATRIX_JSON_BODY_MAX_BYTES)
        .await
        .map_err(|e| make_err(format!("{parse_prefix}: {e}")))
}

async fn read_matrix_event_id(
    resp: reqwest::Response,
    err_prefix: &str,
    parse_prefix: &str,
) -> Result<String, GatewayError> {
    let result =
        read_matrix_json_response(resp, err_prefix, parse_prefix, GatewayError::SendFailed).await?;
    Ok(result
        .get("event_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string())
}

#[cfg(test)]
#[path = "bounded_http_tests.rs"]
mod bounded_http_tests;
