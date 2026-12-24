impl DiscordAdapter {
    // -----------------------------------------------------------------------
    // REST API: Reactions
    // -----------------------------------------------------------------------

    /// Add a reaction to a message.
    ///
    /// `emoji` should be a URL-encoded unicode emoji (e.g. `%F0%9F%91%8D`)
    /// or a custom emoji in the form `name:id`.
    pub async fn add_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), GatewayError> {
        self.send_reaction_request(
            reqwest::Method::PUT,
            channel_id,
            message_id,
            emoji,
            "add_reaction",
        )
        .await
    }

    /// Remove the bot's own reaction from a message.
    pub async fn remove_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), GatewayError> {
        self.send_reaction_request(
            reqwest::Method::DELETE,
            channel_id,
            message_id,
            emoji,
            "remove_reaction",
        )
        .await
    }

    async fn send_reaction_request(
        &self,
        method: reqwest::Method,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
        op: &str,
    ) -> Result<(), GatewayError> {
        self.ensure_liveness_healthy()?;
        let url = self.api_url(&format!(
            "channels/{channel_id}/messages/{message_id}/reactions/{emoji}/@me"
        ));
        let needs_empty_content_length = method == reqwest::Method::PUT;
        let mut request = self
            .client
            .request(method, url)
            .header("Authorization", self.auth_header());
        if needs_empty_content_length {
            request = request.header("Content-Length", "0");
        }
        send_discord_rest_request(request, op, op).await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // REST API: Threads
    // -----------------------------------------------------------------------

    /// Create a public thread from an existing message.
    pub async fn create_thread(
        &self,
        channel_id: &str,
        message_id: &str,
        name: &str,
        auto_archive_duration: Option<u32>,
    ) -> Result<DiscordThread, GatewayError> {
        self.ensure_liveness_healthy()?;
        let path = format!("channels/{channel_id}/messages/{message_id}/threads");

        let mut body = serde_json::json!({ "name": name });
        if let Some(dur) = auto_archive_duration {
            body["auto_archive_duration"] = serde_json::Value::Number(dur.into());
        }

        let resp = self
            .send_json_request(
                reqwest::Method::POST,
                &path,
                &body,
                "create_thread",
                "create_thread",
            )
            .await?;

        discord_response_json_limited(resp).await
    }

    /// Rename an existing Discord thread/channel.
    pub async fn rename_thread_channel(
        &self,
        thread_id: &str,
        title: &str,
    ) -> Result<(), GatewayError> {
        self.ensure_liveness_healthy()?;
        let thread_id = thread_id.trim();
        if thread_id.is_empty() {
            return Err(GatewayError::SendFailed(
                "Discord thread rename requires a thread id".into(),
            ));
        }
        let title = title.trim();
        let title = if title.is_empty() { "Hermes" } else { title };
        let name = truncate_discord_utf16_with_suffix(title, 100, "...");
        let path = format!("channels/{thread_id}");
        let body = serde_json::json!({ "name": name });

        self.send_json_request(
            reqwest::Method::PATCH,
            &path,
            &body,
            "rename_thread",
            "rename_thread",
        )
        .await?;

        Ok(())
    }

    // -----------------------------------------------------------------------
    // REST API: Slash command registration
    // -----------------------------------------------------------------------

    /// Register (overwrite) global application commands.
    ///
    /// This uses the bulk-overwrite endpoint which replaces all existing
    /// global commands with the ones provided.
    pub async fn register_slash_commands(
        &self,
        commands: &[SlashCommand],
    ) -> Result<(), GatewayError> {
        self.register_commands_at(None, commands, "register_commands")
            .await?;
        let count = commands.len();
        info!("registered {count} global slash commands");
        Ok(())
    }

    /// Register application commands scoped to a specific guild (faster
    /// propagation, useful during development).
    pub async fn register_guild_slash_commands(
        &self,
        guild_id: &str,
        commands: &[SlashCommand],
    ) -> Result<(), GatewayError> {
        self.register_commands_at(Some(guild_id), commands, "register_guild_commands")
            .await?;
        let count = commands.len();
        info!("registered {count} guild slash commands for {guild_id}");
        Ok(())
    }

    async fn register_commands_at(
        &self,
        guild_id: Option<&str>,
        commands: &[SlashCommand],
        op: &str,
    ) -> Result<(), GatewayError> {
        let app_id = self.config.application_id.as_deref().ok_or_else(|| {
            GatewayError::Platform("application_id required for slash commands".into())
        })?;

        self.ensure_liveness_healthy()?;
        let path = match guild_id {
            Some(guild_id) => format!("applications/{app_id}/guilds/{guild_id}/commands"),
            None => format!("applications/{app_id}/commands"),
        };

        self.send_json_request(reqwest::Method::PUT, &path, commands, op, op)
            .await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // REST API: Interaction responses
    // -----------------------------------------------------------------------

    /// Send an initial response to an interaction (slash command, button, etc.).
    pub async fn respond_to_interaction(
        &self,
        interaction_id: &str,
        interaction_token: &str,
        content: &str,
    ) -> Result<(), GatewayError> {
        let body = serde_json::json!({
            "type": 4, // CHANNEL_MESSAGE_WITH_SOURCE
            "data": { "content": content }
        });
        self.post_interaction_callback(
            interaction_id,
            interaction_token,
            &body,
            "interaction response",
        )
        .await
    }

    /// Send a deferred response (shows "thinking..." indicator).
    pub async fn defer_interaction(
        &self,
        interaction_id: &str,
        interaction_token: &str,
    ) -> Result<(), GatewayError> {
        let body = serde_json::json!({
            "type": 5, // DEFERRED_CHANNEL_MESSAGE_WITH_SOURCE
        });
        self.post_interaction_callback(
            interaction_id,
            interaction_token,
            &body,
            "defer interaction",
        )
        .await
    }

    async fn post_interaction_callback(
        &self,
        interaction_id: &str,
        interaction_token: &str,
        body: &serde_json::Value,
        op: &str,
    ) -> Result<(), GatewayError> {
        self.ensure_liveness_healthy()?;
        let id = validate_discord_path_segment(interaction_id, "interaction id")?;
        let token = validate_discord_path_segment(interaction_token, "interaction token")?;
        let path = format!("interactions/{id}/{token}/callback");
        self.send_json_request(reqwest::Method::POST, &path, body, op, op)
            .await?;
        Ok(())
    }

    async fn send_json_request<T: Serialize + ?Sized>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: &T,
        transport_op: &str,
        api_op: &str,
    ) -> Result<reqwest::Response, GatewayError> {
        let url = self.api_url(path);
        let request = self
            .client
            .request(method, url)
            .header("Authorization", self.auth_header())
            .header("Content-Type", "application/json")
            .json(body);
        send_discord_rest_request(request, transport_op, api_op).await
    }

    // -----------------------------------------------------------------------
    // Gateway WebSocket helpers
    // -----------------------------------------------------------------------

    /// Build an IDENTIFY payload for the Discord Gateway.
    pub fn build_identify_payload(&self) -> GatewayPayload {
        GatewayPayload {
            op: opcodes::IDENTIFY,
            d: serde_json::to_value(IdentifyData {
                token: self.config.token.clone(),
                intents: self.config.intents,
                properties: IdentifyProperties {
                    os: "linux".into(),
                    browser: "hermes-agent".into(),
                    device: "hermes-agent".into(),
                },
            })
            .ok(),
            s: None,
            t: None,
        }
    }

    /// Build a HEARTBEAT payload.
    pub fn build_heartbeat_payload(sequence: Option<u64>) -> GatewayPayload {
        GatewayPayload {
            op: opcodes::HEARTBEAT,
            d: sequence.map(|s| serde_json::Value::Number(s.into())),
            s: None,
            t: None,
        }
    }

    /// Build a RESUME payload.
    pub fn build_resume_payload(&self, session_id: &str, seq: u64) -> GatewayPayload {
        GatewayPayload {
            op: opcodes::RESUME,
            d: serde_json::to_value(ResumeData {
                token: self.config.token.clone(),
                session_id: session_id.to_string(),
                seq,
            })
            .ok(),
            s: None,
            t: None,
        }
    }
}

fn validate_discord_path_segment<'a>(value: &'a str, label: &str) -> Result<&'a str, GatewayError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.bytes().any(|b| {
            b.is_ascii_control()
                || b.is_ascii_whitespace()
                || matches!(b, b'/' | b'\\' | b'?' | b'#' | b'%')
        })
    {
        return Err(GatewayError::SendFailed(format!(
            "Discord {label} contains invalid path characters"
        )));
    }
    Ok(trimmed)
}

async fn send_discord_rest_request(
    request: reqwest::RequestBuilder,
    transport_op: &str,
    api_op: &str,
) -> Result<reqwest::Response, GatewayError> {
    let resp = request.send().await.map_err(|e| {
        GatewayError::SendFailed(format!(
            "Discord {transport_op} failed: {}",
            e.without_url()
        ))
    })?;

    if !resp.status().is_success() {
        let text = discord_response_text_limited(resp).await;
        return Err(GatewayError::SendFailed(format!(
            "Discord {api_op} API error: {text}"
        )));
    }

    Ok(resp)
}

async fn run_discord_liveness_probe_loop(
    client: Client,
    token: String,
    api_base_url: String,
    interval: std::time::Duration,
    threshold: u32,
    failed: Arc<AtomicBool>,
) {
    let mut failures = 0u32;
    loop {
        tokio::time::sleep(interval).await;
        match probe_discord_rest_liveness(&client, &token, &api_base_url).await {
            Ok(()) => {
                failures = 0;
            }
            Err(err) => {
                failures = failures.saturating_add(1);
                warn!(failures, threshold, error = %err, "Discord REST liveness probe failed");
                if failures >= threshold {
                    failed.store(true, Ordering::SeqCst);
                    error!(failures, "Discord REST liveness threshold reached; adapter marked unhealthy for reconnect");
                    return;
                }
            }
        }
    }
}

async fn discord_response_bytes_limited(
    mut resp: reqwest::Response,
    limit_bytes: usize,
) -> Result<(Vec<u8>, bool), GatewayError> {
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        GatewayError::SendFailed(format!(
            "Discord response read failed: {}",
            err.without_url()
        ))
    })? {
        if body.len() + chunk.len() > limit_bytes {
            let remaining = limit_bytes.saturating_sub(body.len());
            body.extend_from_slice(&chunk[..remaining]);
            return Ok((body, true));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((body, false))
}

async fn discord_response_text_limited(resp: reqwest::Response) -> String {
    let Ok((body, truncated)) =
        discord_response_bytes_limited(resp, DISCORD_REST_ERROR_BODY_LIMIT_BYTES).await
    else {
        return String::new();
    };
    let mut text = String::from_utf8_lossy(&body).to_string();
    if truncated {
        text.push_str("... [truncated]");
    }
    text
}

async fn discord_response_json_limited<T>(resp: reqwest::Response) -> Result<T, GatewayError>
where
    T: serde::de::DeserializeOwned,
{
    let (body, truncated) =
        discord_response_bytes_limited(resp, DISCORD_REST_JSON_BODY_LIMIT_BYTES).await?;
    if truncated {
        return Err(GatewayError::SendFailed(format!(
            "Discord API JSON response exceeds {DISCORD_REST_JSON_BODY_LIMIT_BYTES} bytes"
        )));
    }
    serde_json::from_slice(&body)
        .map_err(|err| GatewayError::SendFailed(format!("Failed to parse Discord response: {err}")))
}

async fn probe_discord_rest_liveness(
    client: &Client,
    token: &str,
    api_base_url: &str,
) -> Result<(), GatewayError> {
    let url = format!("{}/users/@me", api_base_url.trim_end_matches('/'));
    let resp = client
        .get(url)
        .header("Authorization", format!("Bot {token}"))
        .send()
        .await
        .map_err(|err| {
            GatewayError::ConnectionFailed(format!(
                "Discord liveness REST request failed: {}",
                err.without_url()
            ))
        })?;
    if resp.status().is_success() {
        return Ok(());
    }
    let status = resp.status();
    let text = discord_response_text_limited(resp).await;
    Err(GatewayError::ConnectionFailed(format!(
        "Discord liveness REST status {status}: {text}"
    )))
}
