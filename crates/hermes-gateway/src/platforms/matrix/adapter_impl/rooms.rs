// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use hermes_core::sync::MutexExt;
impl MatrixAdapter {
    // -----------------------------------------------------------------------
    // Room management
    // -----------------------------------------------------------------------

    /// Join a room by room ID or alias.
    pub async fn join_room(&self, room_id: &str) -> Result<String, GatewayError> {
        Self::join_room_with_client(&self.client, &self.config, room_id).await
    }

    async fn join_room_with_client(
        client: &Client,
        config: &MatrixConfig,
        room_id: &str,
    ) -> Result<String, GatewayError> {
        let url = format!(
            "{}/_matrix/client/v3/join/{}",
            config.homeserver_url, room_id
        );

        let resp = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", config.access_token))
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(|e| GatewayError::ConnectionFailed(format!("Matrix join room failed: {e}")))?;

        let result = read_matrix_json_response(
            resp,
            "Matrix join room error",
            "Matrix join parse failed",
            GatewayError::ConnectionFailed,
        )
        .await?;

        let joined_room = result
            .get("room_id")
            .and_then(|v| v.as_str())
            .unwrap_or(room_id)
            .to_string();

        info!(room_id = %joined_room, "Joined room");
        Ok(joined_room)
    }

    fn schedule_invite_join(&self, invite: MatrixInviteJoinRequest) {
        self.schedule_invite_join_with_timeout(invite, Duration::from_secs(45));
    }

    async fn run_invite_join_task(
        client: Client,
        config: MatrixConfig,
        room_id: String,
        invite: MatrixInviteJoinRequest,
        timeout: Duration,
        pending: Arc<Mutex<HashSet<String>>>,
    ) {
        info!(room_id = %room_id, "Scheduling Matrix invite auto-join");
        let join_result = tokio::time::timeout(
            timeout,
            Self::join_room_with_client(&client, &config, &room_id),
        )
        .await;

        match join_result {
            Ok(Ok(_joined_room)) if invite.is_direct => {
                if let Some(inviter) = invite
                    .inviter
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if let Err(err) =
                        Self::record_dm_room_with_client(&client, &config, &room_id, inviter).await
                    {
                        warn!(room_id = %room_id, inviter = %inviter, error = %err, "Matrix failed to record direct invite in m.direct");
                    }
                }
            }
            Ok(Ok(_joined_room)) => {}
            Ok(Err(err)) => {
                warn!(room_id = %room_id, error = %err, "Failed to auto-join Matrix invite");
            }
            Err(_) => {
                warn!(room_id = %room_id, "Timed out auto-joining Matrix invite");
            }
        }

        pending.lock_or_recover().remove(&room_id);
    }

    fn schedule_invite_join_with_timeout(
        &self,
        invite: MatrixInviteJoinRequest,
        timeout: Duration,
    ) {
        let room_id = invite.room_id.trim().to_string();
        if room_id.is_empty() {
            return;
        }

        {
            let mut pending = self.pending_invite_joins.lock_or_recover();
            if !pending.insert(room_id.clone()) {
                debug!(room_id = %room_id, "Matrix invite join already pending");
                return;
            }
        }

        let pending = Arc::clone(&self.pending_invite_joins);
        let client = self.client.clone();
        let config = self.config.clone();
        tokio::spawn(Self::run_invite_join_task(
            client, config, room_id, invite, timeout, pending,
        ));
    }

    async fn fetch_direct_account_data(
        client: &Client,
        config: &MatrixConfig,
        url: &str,
    ) -> Result<serde_json::Map<String, serde_json::Value>, GatewayError> {
        let resp = client
            .get(url)
            .header("Authorization", format!("Bearer {}", config.access_token))
            .send()
            .await
            .map_err(|err| {
                GatewayError::ConnectionFailed(format!("Matrix m.direct read failed: {err}"))
            })?;
        if resp.status().is_success() {
            return read_bounded_json(resp, MATRIX_JSON_BODY_MAX_BYTES)
                .await
                .map_err(|err| {
                    GatewayError::ConnectionFailed(format!("Matrix m.direct parse failed: {err}"))
                });
        }
        if resp.status().as_u16() == 404 {
            return Ok(serde_json::Map::new());
        }
        let status = resp.status();
        let text = read_bounded_text(resp, MATRIX_ERROR_BODY_MAX_BYTES).await;
        Err(GatewayError::ConnectionFailed(format!(
            "Matrix m.direct read error ({status}): {text}"
        )))
    }

    async fn record_dm_room_with_client(
        client: &Client,
        config: &MatrixConfig,
        room_id: &str,
        inviter: &str,
    ) -> Result<(), GatewayError> {
        let url = format!(
            "{}/_matrix/client/v3/user/{}/account_data/m.direct",
            config.homeserver_url,
            urlencoding::encode(&config.user_id)
        );

        let mut account_data = Self::fetch_direct_account_data(client, config, &url).await?;
        let mut rooms = match account_data.remove(inviter) {
            Some(serde_json::Value::Array(arr)) => arr,
            _ => Vec::new(),
        };
        if !rooms.iter().any(|room| room.as_str() == Some(room_id)) {
            rooms.push(serde_json::Value::String(room_id.to_string()));
        }
        account_data.insert(inviter.to_string(), serde_json::Value::Array(rooms));

        let resp = client
            .put(&url)
            .header("Authorization", format!("Bearer {}", config.access_token))
            .json(&account_data)
            .send()
            .await
            .map_err(|err| {
                GatewayError::ConnectionFailed(format!("Matrix m.direct write failed: {err}"))
            })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_bounded_text(resp, MATRIX_ERROR_BODY_MAX_BYTES).await;
            return Err(GatewayError::ConnectionFailed(format!(
                "Matrix m.direct write error ({status}): {text}"
            )));
        }

        info!(room_id = %room_id, inviter = %inviter, "Recorded Matrix direct invite in m.direct");
        Ok(())
    }

    #[cfg(test)]
    fn pending_invite_join_count(&self) -> usize {
        self.pending_invite_joins
            .lock()
            .expect("matrix invite joins")
            .len()
    }

    /// Leave a room.
    pub async fn leave_room(&self, room_id: &str) -> Result<(), GatewayError> {
        let url = format!(
            "{}/_matrix/client/v3/rooms/{}/leave",
            self.config.homeserver_url, room_id
        );

        let resp = self
            .client
            .post(&url)
            .header("Authorization", self.auth_header())
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(|e| {
                GatewayError::ConnectionFailed(format!("Matrix leave room failed: {e}"))
            })?;

        check_matrix_status(
            resp,
            "Matrix leave room error",
            GatewayError::ConnectionFailed,
        )
        .await?;

        info!(room_id, "Left room");
        Ok(())
    }

    fn parse_room_members(body: &serde_json::Value) -> Vec<RoomMember> {
        let mut members = Vec::new();
        if let Some(chunks) = body.get("chunk").and_then(|v| v.as_array()) {
            for event in chunks {
                let user_id = event
                    .get("state_key")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let content = event.get("content");
                let membership = content
                    .and_then(|c| c.get("membership"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("leave")
                    .to_string();
                let display_name = content
                    .and_then(|c| c.get("displayname"))
                    .and_then(|v| v.as_str())
                    .map(String::from);

                members.push(RoomMember {
                    user_id,
                    display_name,
                    membership,
                });
            }
        }
        members
    }

    async fn get_matrix_endpoint(
        &self,
        url: &str,
        err_prefix: &str,
    ) -> Result<reqwest::Response, GatewayError> {
        self.client
            .get(url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| GatewayError::ConnectionFailed(format!("{err_prefix}: {e}")))
    }

    /// Get the list of members in a room.
    pub async fn get_room_members(&self, room_id: &str) -> Result<Vec<RoomMember>, GatewayError> {
        let url = format!(
            "{}/_matrix/client/v3/rooms/{}/members",
            self.config.homeserver_url, room_id
        );

        let resp = self
            .get_matrix_endpoint(&url, "Matrix get members failed")
            .await?;

        let body = read_matrix_json_response(
            resp,
            "Matrix get members error",
            "Matrix members parse",
            GatewayError::ConnectionFailed,
        )
        .await?;

        let members = Self::parse_room_members(&body);
        debug!(room_id, count = members.len(), "Fetched room members");
        Ok(members)
    }

    fn room_server_name(room_id: &str) -> Option<String> {
        room_id
            .rsplit_once(':')
            .map(|(_, server)| server.trim())
            .filter(|server| !server.is_empty())
            .map(str::to_string)
    }

    pub fn classify_room_identity(
        room_id: &str,
        room_name: Option<String>,
        canonical_alias: Option<String>,
        joined_member_count: Option<usize>,
        is_direct_account_data: bool,
    ) -> MatrixRoomIdentity {
        let has_explicit_name = room_name
            .as_deref()
            .map(str::trim)
            .is_some_and(|name| !name.is_empty());
        let is_likely_dm = joined_member_count.is_some_and(|count| count <= 2)
            || (joined_member_count.is_none() && is_direct_account_data && !has_explicit_name);
        let direct_conflict = is_direct_account_data
            && has_explicit_name
            && joined_member_count.is_none_or(|n| n > 2);
        let display_name = room_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .or_else(|| {
                canonical_alias
                    .as_deref()
                    .map(str::trim)
                    .filter(|alias| !alias.is_empty())
            })
            .unwrap_or(room_id)
            .to_string();

        MatrixRoomIdentity {
            room_id: room_id.to_string(),
            room_name,
            canonical_alias,
            server_name: Self::room_server_name(room_id),
            joined_member_count,
            is_direct_account_data,
            direct_conflict,
            chat_type: if is_likely_dm { "dm" } else { "room" }.to_string(),
            display_name,
        }
    }

    pub async fn resolve_room_identity(
        &self,
        room_id: &str,
        is_direct_account_data: bool,
    ) -> MatrixRoomIdentity {
        let room_name = match self.get_room_name(room_id).await {
            Ok(name) => name,
            Err(err) => {
                debug!(room_id, error = %err, "Matrix room name lookup unavailable");
                None
            }
        };
        let joined_member_count = match self.get_room_members(room_id).await {
            Ok(members) => Some(
                members
                    .iter()
                    .filter(|member| member.membership == "join")
                    .count(),
            ),
            Err(err) => {
                debug!(room_id, error = %err, "Matrix room member count lookup unavailable");
                None
            }
        };

        Self::classify_room_identity(
            room_id,
            room_name,
            None,
            joined_member_count,
            is_direct_account_data,
        )
    }

    /// Get the power levels for a room.
    pub async fn get_room_power_levels(
        &self,
        room_id: &str,
    ) -> Result<serde_json::Value, GatewayError> {
        let url = format!(
            "{}/_matrix/client/v3/rooms/{}/state/m.room.power_levels/",
            self.config.homeserver_url, room_id
        );

        let resp = self
            .get_matrix_endpoint(&url, "Matrix power levels failed")
            .await?;

        read_matrix_json_response(
            resp,
            "Matrix power levels error",
            "Matrix power levels parse",
            GatewayError::ConnectionFailed,
        )
        .await
    }

    /// Get the display name of a room.
    pub async fn get_room_name(&self, room_id: &str) -> Result<Option<String>, GatewayError> {
        let url = format!(
            "{}/_matrix/client/v3/rooms/{}/state/m.room.name/",
            self.config.homeserver_url, room_id
        );

        let resp = self
            .get_matrix_endpoint(&url, "Matrix room name failed")
            .await?;

        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        let body = read_matrix_json_response(
            resp,
            "Matrix room name error",
            "Matrix room name parse",
            GatewayError::ConnectionFailed,
        )
        .await?;

        Ok(body.get("name").and_then(|v| v.as_str()).map(String::from))
    }

    // -----------------------------------------------------------------------
    // Media upload
    // -----------------------------------------------------------------------
}
