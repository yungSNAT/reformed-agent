const DISCORD_REST_JSON_BODY_LIMIT_BYTES: usize = 1024 * 1024;
const DISCORD_REST_ERROR_BODY_LIMIT_BYTES: usize = 8 * 1024;

impl DiscordAdapter {
    /// Create a new Discord adapter with the given configuration.
    pub fn new(config: DiscordConfig) -> Result<Self, GatewayError> {
        let base = BasePlatformAdapter::new(&config.token).with_proxy(config.proxy.clone());

        base.validate_token()?;

        let client = base.build_client()?;
        let api_base_url = config
            .api_base_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(DISCORD_API_BASE)
            .trim_end_matches('/')
            .to_string();

        Ok(Self {
            base,
            config,
            api_base_url,
            client,
            stop_signal: Arc::new(Notify::new()),
            liveness_failed: Arc::new(AtomicBool::new(false)),
            liveness_task: Mutex::new(None),
            thread_participation: Mutex::new(DiscordThreadParticipationTracker::new("discord")),
            non_conversational_messages: Mutex::new(DiscordNonConversationalMessageTracker::new(
                "discord",
            )),
            approval_prompts: Mutex::new(DiscordApprovalPromptStore::new()),
        })
    }

    /// Get a reference to the configuration.
    pub fn config(&self) -> &DiscordConfig {
        &self.config
    }

    pub fn channel_controls(&self) -> &DiscordChannelControls {
        &self.config.channel_controls
    }

    pub fn should_ignore_channel(&self, context: &DiscordChannelContext) -> bool {
        self.config.channel_controls.is_ignored(context)
    }

    pub fn should_auto_thread(&self, context: &DiscordChannelContext) -> bool {
        self.config.channel_controls.should_auto_thread(context)
    }

    pub fn resolve_channel_skills(
        &self,
        channel_id: &str,
        parent_id: Option<&str>,
    ) -> Option<Vec<String>> {
        resolve_channel_skills_from_bindings(
            &self.config.channel_skill_bindings,
            channel_id,
            parent_id,
        )
    }

    pub fn thread_participation_contains(&self, thread_id: &str) -> bool {
        self.thread_participation
            .lock()
            .map(|tracker| tracker.contains(thread_id))
            .unwrap_or(false)
    }

    pub fn mark_thread_participation(&self, thread_id: &str) -> std::io::Result<bool> {
        self.thread_participation
            .lock()
            .map_err(|_| std::io::Error::other("discord thread tracker lock poisoned"))?
            .mark(thread_id)
    }

    pub fn non_conversational_message_contains(&self, message_id: &str) -> bool {
        self.non_conversational_messages
            .lock()
            .map(|tracker| tracker.contains(message_id))
            .unwrap_or(false)
    }

    fn mark_non_conversational_messages(
        &self,
        message_ids: impl IntoIterator<Item = impl AsRef<str>>,
    ) {
        match self.non_conversational_messages.lock() {
            Ok(mut tracker) => {
                if let Err(err) = tracker.mark_many(message_ids) {
                    debug!(
                        error = %err,
                        "failed to persist Discord non-conversational message IDs"
                    );
                }
            }
            Err(_) => debug!("discord non-conversational tracker lock poisoned"),
        }
    }

    /// Return the authorization header value.
    fn auth_header(&self) -> String {
        format!("Bot {}", self.config.token)
    }

    fn api_url(&self, path: &str) -> String {
        format!("{}/{}", self.api_base_url, path.trim_start_matches('/'))
    }

    fn liveness_interval(&self) -> Option<std::time::Duration> {
        let seconds = self.config.liveness_interval_seconds;
        (seconds.is_finite() && seconds > 0.0).then(|| std::time::Duration::from_secs_f64(seconds))
    }

    fn liveness_threshold(&self) -> Option<u32> {
        (self.config.liveness_failure_threshold > 0)
            .then_some(self.config.liveness_failure_threshold)
    }

    fn ensure_liveness_healthy(&self) -> Result<(), GatewayError> {
        if self.liveness_failed.load(Ordering::SeqCst) {
            return Err(GatewayError::ConnectionFailed(
                "Discord REST liveness probe marked adapter unhealthy; gateway reconnect watcher should restart it"
                    .into(),
            ));
        }
        Ok(())
    }

    fn start_liveness_probe(&self) {
        let Some(interval) = self.liveness_interval() else {
            return;
        };
        let Some(threshold) = self.liveness_threshold() else {
            return;
        };
        let Ok(mut slot) = self.liveness_task.lock() else {
            debug!("discord liveness task lock poisoned");
            return;
        };
        if slot.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        self.liveness_failed.store(false, Ordering::SeqCst);
        let client = self.client.clone();
        let token = self.config.token.clone();
        let api_base_url = self.api_base_url.clone();
        let failed = Arc::clone(&self.liveness_failed);
        *slot = Some(tokio::spawn(async move {
            run_discord_liveness_probe_loop(
                client,
                token,
                api_base_url,
                interval,
                threshold,
                failed,
            )
            .await;
        }));
    }

    fn stop_liveness_probe(&self) {
        self.liveness_failed.store(false, Ordering::SeqCst);
        let Ok(mut slot) = self.liveness_task.lock() else {
            debug!("discord liveness task lock poisoned");
            return;
        };
        if let Some(task) = slot.take() {
            task.abort();
        }
    }

    // -----------------------------------------------------------------------
    // REST API: Sending messages
    // -----------------------------------------------------------------------

    /// Send a message to a Discord channel, splitting if it exceeds 2000 chars.
    pub async fn send_text(
        &self,
        channel_id: &str,
        content: &str,
    ) -> Result<Vec<String>, GatewayError> {
        self.send_text_with_metadata(channel_id, content, None)
            .await
    }

    /// Send a message, honoring Discord thread routing metadata when present.
    pub async fn send_text_with_metadata(
        &self,
        channel_id: &str,
        content: &str,
        metadata: Option<&DiscordSendMetadata>,
    ) -> Result<Vec<String>, GatewayError> {
        self.ensure_liveness_healthy()?;
        let target_channel_id = target_channel_id_for_metadata(channel_id, metadata);
        let formatted_content = format_discord_outgoing_content(content);
        let chunks = split_message(&formatted_content, MAX_MESSAGE_LENGTH);
        let mut message_ids = Vec::new();
        let reply_to_message_id = reply_to_message_id_for_metadata(metadata);
        let reply_to_mode = DiscordReplyToMode::parse(Some(&self.config.reply_to_mode));
        let mut suppress_reply_references = false;
        let url = self.api_url(&format!("channels/{target_channel_id}/messages"));

        for (index, chunk) in chunks.iter().enumerate() {
            let reply_ref = reply_to_message_id
                .filter(|_| !suppress_reply_references && reply_to_mode.references_chunk(index));
            let (msg_id, suppressed) = self.send_text_chunk(&url, chunk, reply_ref).await?;
            suppress_reply_references |= suppressed;
            message_ids.push(msg_id);
        }

        if metadata_marks_non_conversational(metadata) {
            self.mark_non_conversational_messages(message_ids.iter().map(String::as_str));
        }

        Ok(message_ids)
    }

    async fn send_text_chunk(
        &self,
        url: &str,
        chunk: &str,
        reply_to_message_id: Option<&str>,
    ) -> Result<(String, bool), GatewayError> {
        let body = discord_message_body(
            chunk,
            reply_to_message_id,
            default_discord_allowed_mentions(),
        );
        let resp = self.post_channel_message_json(url, &body).await?;
        if resp.status().is_success() {
            let msg: DiscordMessage = discord_response_json_limited(resp).await?;
            return Ok((msg.id, false));
        }

        let text = discord_response_text_limited(resp).await;
        if reply_to_message_id.is_some() && discord_reply_reference_error_allows_retry(&text) {
            return self.retry_text_chunk_without_reply(url, chunk).await;
        }

        Err(GatewayError::SendFailed(format!(
            "Discord API error: {text}"
        )))
    }

    async fn retry_text_chunk_without_reply(
        &self,
        url: &str,
        chunk: &str,
    ) -> Result<(String, bool), GatewayError> {
        let retry_body = discord_message_body(chunk, None, default_discord_allowed_mentions());
        let retry_resp = self.post_channel_message_json(url, &retry_body).await?;
        if !retry_resp.status().is_success() {
            let retry_text = discord_response_text_limited(retry_resp).await;
            return Err(GatewayError::SendFailed(format!(
                "Discord API error: {retry_text}"
            )));
        }
        let msg: DiscordMessage = discord_response_json_limited(retry_resp).await?;
        Ok((msg.id, true))
    }

    async fn post_channel_message_json(
        &self,
        url: &str,
        body: &serde_json::Value,
    ) -> Result<reqwest::Response, GatewayError> {
        self.client
            .post(url)
            .header("Authorization", self.auth_header())
            .header("Content-Type", "application/json")
            .json(body)
            .send()
            .await
            .map_err(|e| {
                GatewayError::SendFailed(format!("Discord send failed: {}", e.without_url()))
            })
    }

    /// Create a Discord forum post thread from message content.
    ///
    /// Follow-up chunks are sent to the created thread. If the starter post is
    /// created but a follow-up chunk fails, the successful starter message is
    /// returned together with warnings, matching the upstream partial-send
    /// behavior.
    pub async fn send_forum_post(
        &self,
        forum_channel_id: &str,
        content: &str,
        auto_archive_duration: Option<u32>,
    ) -> Result<DiscordForumSendOutcome, GatewayError> {
        let chunks = split_message(content, MAX_MESSAGE_LENGTH);
        let Some(first_chunk) = chunks.first().filter(|_| !content.trim().is_empty()) else {
            return Err(GatewayError::SendFailed(
                "Discord forum post requires content".into(),
            ));
        };
        self.ensure_liveness_healthy()?;
        let path = format!("channels/{forum_channel_id}/threads");
        let body = forum_thread_payload(first_chunk, None, auto_archive_duration);
        let resp = self
            .send_json_request(
                reqwest::Method::POST,
                &path,
                &body,
                "forum post",
                "forum post",
            )
            .await?;

        let thread: DiscordForumThread = discord_response_json_limited(resp).await?;
        let message_id = thread
            .message
            .as_ref()
            .map(|message| message.id.clone())
            .unwrap_or_else(|| thread.id.clone());
        let warnings = self
            .send_forum_followup_chunks(forum_channel_id, &thread.id, &chunks[1..])
            .await;

        Ok(DiscordForumSendOutcome {
            thread_id: thread.id,
            message_id,
            warnings,
        })
    }

    async fn send_forum_followup_chunks(
        &self,
        forum_channel_id: &str,
        thread_id: &str,
        chunks: &[String],
    ) -> Vec<String> {
        let mut warnings = Vec::new();
        for chunk in chunks {
            let metadata = DiscordSendMetadata::with_thread_id(thread_id);
            if let Err(err) = self
                .send_text_with_metadata(forum_channel_id, chunk, Some(&metadata))
                .await
            {
                warnings.push(err.to_string());
            }
        }
        warnings
    }

    /// Edit an existing message in a Discord channel.
    pub async fn edit_text(
        &self,
        channel_id: &str,
        message_id: &str,
        content: &str,
    ) -> Result<(), GatewayError> {
        self.ensure_liveness_healthy()?;
        let path = format!("channels/{channel_id}/messages/{message_id}");

        let formatted_content = format_discord_outgoing_content(content);
        let body = with_default_allowed_mentions(serde_json::json!({
            "content": truncate_discord_content(&formatted_content, MAX_MESSAGE_LENGTH),
        }));

        self.send_json_request(reqwest::Method::PATCH, &path, &body, "edit", "edit")
            .await?;

        Ok(())
    }

    // -----------------------------------------------------------------------
    // REST API: Embeds
    // -----------------------------------------------------------------------

    /// Send a message with one or more embeds to a Discord channel.
    pub async fn send_embed(
        &self,
        channel_id: &str,
        content: Option<&str>,
        embeds: &[DiscordEmbed],
    ) -> Result<String, GatewayError> {
        self.send_embed_with_metadata(channel_id, content, embeds, None)
            .await
    }

    /// Send embeds, honoring Discord thread routing metadata when present.
    pub async fn send_embed_with_metadata(
        &self,
        channel_id: &str,
        content: Option<&str>,
        embeds: &[DiscordEmbed],
        metadata: Option<&DiscordSendMetadata>,
    ) -> Result<String, GatewayError> {
        let target_channel_id = target_channel_id_for_metadata(channel_id, metadata);
        self.ensure_liveness_healthy()?;
        let path = format!("channels/{target_channel_id}/messages");

        let mut body = with_default_allowed_mentions(serde_json::json!({ "embeds": embeds }));
        if let Some(text) = content {
            body["content"] = serde_json::Value::String(text.to_string());
        }

        let resp = self
            .send_json_request(reqwest::Method::POST, &path, &body, "embed send", "embed")
            .await?;

        self.finalize_sent_message_response(resp, metadata).await
    }

    // -----------------------------------------------------------------------
    // REST API: File uploads
    // -----------------------------------------------------------------------

    /// Upload a file to a Discord channel using multipart form data.
    pub async fn upload_file(
        &self,
        channel_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<String, GatewayError> {
        self.upload_file_with_metadata(channel_id, file_path, caption, None)
            .await
    }

    /// Upload a file, honoring Discord thread routing metadata when present.
    pub async fn upload_file_with_metadata(
        &self,
        channel_id: &str,
        file_path: &str,
        caption: Option<&str>,
        metadata: Option<&DiscordSendMetadata>,
    ) -> Result<String, GatewayError> {
        let target_channel_id = target_channel_id_for_metadata(channel_id, metadata);
        self.ensure_liveness_healthy()?;
        let url = self.api_url(&format!("channels/{target_channel_id}/messages"));
        let form = build_upload_multipart_form(file_path, caption).await?;

        let request = self
            .client
            .post(url)
            .header("Authorization", self.auth_header())
            .multipart(form);
        let resp = send_discord_rest_request(request, "file upload", "file upload").await?;

        self.finalize_sent_message_response(resp, metadata).await
    }

    async fn finalize_sent_message_response(
        &self,
        resp: reqwest::Response,
        metadata: Option<&DiscordSendMetadata>,
    ) -> Result<String, GatewayError> {
        let msg: DiscordMessage = discord_response_json_limited(resp).await?;

        if metadata_marks_non_conversational(metadata) {
            self.mark_non_conversational_messages([msg.id.as_str()]);
        }

        Ok(msg.id)
    }

    /// Send a local image file as a Discord attachment.
    pub async fn send_image_file(
        &self,
        channel_id: &str,
        image_path: &str,
        caption: Option<&str>,
        metadata: Option<&DiscordSendMetadata>,
    ) -> Result<String, GatewayError> {
        self.upload_file_with_metadata(channel_id, image_path, caption, metadata)
            .await
    }

    /// Send an image URL as a Discord embed.
    pub async fn send_image(
        &self,
        channel_id: &str,
        image_url: &str,
        caption: Option<&str>,
        metadata: Option<&DiscordSendMetadata>,
    ) -> Result<String, GatewayError> {
        self.send_image_url_with_metadata(channel_id, image_url, caption, metadata)
            .await
    }

    /// Send a voice/audio file as a Discord attachment.
    pub async fn send_voice(
        &self,
        channel_id: &str,
        audio_path: &str,
        caption: Option<&str>,
        metadata: Option<&DiscordSendMetadata>,
    ) -> Result<String, GatewayError> {
        self.upload_file_with_metadata(channel_id, audio_path, caption, metadata)
            .await
    }

    /// Send an image URL as an embed, honoring thread routing metadata.
    pub async fn send_image_url_with_metadata(
        &self,
        channel_id: &str,
        image_url: &str,
        caption: Option<&str>,
        metadata: Option<&DiscordSendMetadata>,
    ) -> Result<String, GatewayError> {
        let mut embed = DiscordEmbed::new();
        embed.image = Some(EmbedMedia {
            url: image_url.to_string(),
        });
        self.send_embed_with_metadata(channel_id, caption, &[embed], metadata)
            .await
    }
}

async fn build_upload_multipart_form(
    file_path: &str,
    caption: Option<&str>,
) -> Result<reqwest::multipart::Form, GatewayError> {
    let file_bytes = tokio::fs::read(file_path)
        .await
        .map_err(|e| GatewayError::SendFailed(format!("Failed to read file {file_path}: {e}")))?;
    let file_name = std::path::Path::new(file_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();
    let part = reqwest::multipart::Part::bytes(file_bytes).file_name(file_name);
    let payload = with_default_allowed_mentions(match caption {
        Some(cap) => serde_json::json!({ "content": cap }),
        None => serde_json::json!({}),
    });
    Ok(reqwest::multipart::Form::new()
        .part("files[0]", part)
        .text("payload_json", payload.to_string()))
}
