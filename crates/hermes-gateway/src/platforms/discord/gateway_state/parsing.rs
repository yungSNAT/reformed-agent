impl DiscordAdapter {
    // -----------------------------------------------------------------------
    // Event parsing
    // -----------------------------------------------------------------------

    /// Parse a MESSAGE_CREATE dispatch event into an IncomingDiscordMessage.
    pub fn parse_message_create(data: &serde_json::Value) -> Option<IncomingDiscordMessage> {
        let channel_id = data.get("channel_id")?.as_str()?.to_string();
        let message_id = data.get("id")?.as_str()?.to_string();
        let content = data
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let author = data.get("author");
        let user_id = author
            .and_then(|a| a.get("id"))
            .and_then(|v| v.as_str())
            .map(String::from);
        let username = author
            .and_then(|a| a.get("username"))
            .and_then(|v| v.as_str())
            .map(String::from);
        let is_bot = author
            .and_then(|a| a.get("bot"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let message_type = data.get("type").and_then(|v| v.as_u64()).unwrap_or(0) as u8;
        let mention_user_ids = parse_mention_user_ids(data.get("mentions"));
        let (reply_to_message_id, reply_to_text) = parse_reply_fields(data);
        let mut attachments = parse_discord_incoming_attachments(data.get("attachments"));
        attachments.extend(parse_discord_incoming_attachments(
            data.get("referenced_message")
                .and_then(|message| message.get("attachments")),
        ));

        Some(IncomingDiscordMessage {
            channel_id,
            message_id,
            user_id,
            username,
            content,
            is_bot,
            message_type,
            mention_user_ids,
            reply_to_message_id,
            reply_to_text,
            attachments,
        })
    }

    /// Apply Discord inbound self/system/bot filtering to a parsed message.
    pub fn should_accept_message(
        message: &IncomingDiscordMessage,
        client_user_id: Option<&str>,
        bot_policy: DiscordBotMessagePolicy,
    ) -> bool {
        if let (Some(author_id), Some(client_id)) = (message.user_id.as_deref(), client_user_id) {
            if author_id.trim() == client_id.trim() {
                return false;
            }
        }

        if !discord_message_type_is_user_visible(message.message_type) {
            return false;
        }

        if !message.is_bot {
            return true;
        }

        match bot_policy {
            DiscordBotMessagePolicy::None => false,
            DiscordBotMessagePolicy::All => true,
            DiscordBotMessagePolicy::Mentions => client_user_id
                .map(|id| message.mentions_user(id))
                .unwrap_or(false),
        }
    }

    /// Parse a MESSAGE_UPDATE dispatch event.
    pub fn parse_message_update(data: &serde_json::Value) -> Option<MessageUpdateEvent> {
        let channel_id = data.get("channel_id")?.as_str()?.to_string();
        let message_id = data.get("id")?.as_str()?.to_string();

        let content = data
            .get("content")
            .and_then(|v| v.as_str())
            .map(String::from);
        let author_id = data
            .get("author")
            .and_then(|a| a.get("id"))
            .and_then(|v| v.as_str())
            .map(String::from);
        let guild_id = data
            .get("guild_id")
            .and_then(|v| v.as_str())
            .map(String::from);

        Some(MessageUpdateEvent {
            channel_id,
            message_id,
            content,
            author_id,
            guild_id,
        })
    }

    /// Parse an INTERACTION_CREATE dispatch event.
    pub fn parse_interaction_create(data: &serde_json::Value) -> Option<InteractionData> {
        let id = required_json_str(data, "id")?;
        let application_id = required_json_str(data, "application_id")?;
        let interaction_type = data.get("type").and_then(serde_json::Value::as_u64)? as u8;
        let token = required_json_str(data, "token")?;
        let channel_id = optional_json_str(data, "channel_id");
        let guild_id = optional_json_str(data, "guild_id");
        let (user_id, user_is_bot, member_role_ids) = parse_interaction_actor(data);
        let cmd_data = data.get("data");
        let (command_name, custom_id, component_type) = parse_interaction_command_fields(cmd_data);
        let command_options = parse_interaction_options(cmd_data);
        let (message_id, message_channel_id, message_author_id) =
            parse_interaction_message_binding(data.get("message"));

        Some(InteractionData {
            id,
            application_id,
            interaction_type,
            token,
            channel_id,
            guild_id,
            user_id,
            user_is_bot,
            member_role_ids,
            command_name,
            command_options,
            custom_id,
            component_type,
            message_id,
            message_channel_id,
            message_author_id,
        })
    }

    /// Parse a MESSAGE_REACTION_ADD or MESSAGE_REACTION_REMOVE event.
    pub fn parse_reaction_event(data: &serde_json::Value) -> Option<ReactionEvent> {
        let user_id = data.get("user_id")?.as_str()?.to_string();
        let channel_id = data.get("channel_id")?.as_str()?.to_string();
        let message_id = data.get("message_id")?.as_str()?.to_string();

        let guild_id = data
            .get("guild_id")
            .and_then(|v| v.as_str())
            .map(String::from);

        let emoji = data.get("emoji");
        let emoji_name = emoji
            .and_then(|e| e.get("name"))
            .and_then(|v| v.as_str())
            .map(String::from);
        let emoji_id = emoji
            .and_then(|e| e.get("id"))
            .and_then(|v| v.as_str())
            .map(String::from);

        Some(ReactionEvent {
            user_id,
            channel_id,
            message_id,
            guild_id,
            emoji_name,
            emoji_id,
        })
    }

    /// Parse a VOICE_STATE_UPDATE event.
    pub fn parse_voice_state_update(data: &serde_json::Value) -> Option<VoiceState> {
        let user_id = data.get("user_id")?.as_str()?.to_string();
        let session_id = data.get("session_id")?.as_str()?.to_string();

        let guild_id = data
            .get("guild_id")
            .and_then(|v| v.as_str())
            .map(String::from);
        let channel_id = data
            .get("channel_id")
            .and_then(|v| v.as_str())
            .map(String::from);

        let deaf = data.get("deaf").and_then(|v| v.as_bool()).unwrap_or(false);
        let mute = data.get("mute").and_then(|v| v.as_bool()).unwrap_or(false);
        let self_deaf = data
            .get("self_deaf")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let self_mute = data
            .get("self_mute")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let suppress = data
            .get("suppress")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        Some(VoiceState {
            guild_id,
            channel_id,
            user_id,
            session_id,
            deaf,
            mute,
            self_deaf,
            self_mute,
            suppress,
        })
    }

    /// Route a dispatch event by name to the appropriate parser.
    ///
    /// Returns a [`DispatchEvent`] for known event types, or `None`.
    pub fn parse_dispatch(event_name: &str, data: &serde_json::Value) -> Option<DispatchEvent> {
        match event_name {
            "MESSAGE_CREATE" => Self::parse_message_create(data).map(DispatchEvent::MessageCreate),
            "MESSAGE_UPDATE" => Self::parse_message_update(data).map(DispatchEvent::MessageUpdate),
            "INTERACTION_CREATE" => {
                Self::parse_interaction_create(data).map(DispatchEvent::InteractionCreate)
            }
            "MESSAGE_REACTION_ADD" => {
                Self::parse_reaction_event(data).map(DispatchEvent::ReactionAdd)
            }
            "MESSAGE_REACTION_REMOVE" => {
                Self::parse_reaction_event(data).map(DispatchEvent::ReactionRemove)
            }
            "VOICE_STATE_UPDATE" => {
                Self::parse_voice_state_update(data).map(DispatchEvent::VoiceStateUpdate)
            }
            _ => None,
        }
    }
}

fn required_json_str(data: &serde_json::Value, key: &str) -> Option<String> {
    data.get(key)
        .and_then(serde_json::Value::as_str)
        .map(String::from)
}

fn optional_json_str(data: &serde_json::Value, key: &str) -> Option<String> {
    required_json_str(data, key)
}

fn parse_mention_user_ids(mentions: Option<&serde_json::Value>) -> Vec<String> {
    mentions
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|mention| mention.get("id").and_then(|id| id.as_str()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_reply_fields(data: &serde_json::Value) -> (Option<String>, Option<String>) {
    let reply_to_message_id = data
        .get("message_reference")
        .and_then(|reference| reference.get("message_id"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let reply_to_text = data
        .get("referenced_message")
        .and_then(|message| message.get("content"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(String::from);
    (reply_to_message_id, reply_to_text)
}

fn parse_interaction_actor(data: &serde_json::Value) -> (Option<String>, bool, Vec<String>) {
    let member = data.get("member");
    let user_obj = member
        .and_then(|m| m.get("user"))
        .or_else(|| data.get("user"));
    let user_id = user_obj
        .and_then(|u| u.get("id"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let user_is_bot = user_obj
        .and_then(|u| u.get("bot"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let member_role_ids = member
        .and_then(|m| m.get("roles"))
        .and_then(|v| v.as_array())
        .map(|roles| {
            roles
                .iter()
                .filter_map(|role| role.as_str())
                .map(str::trim)
                .filter(|role| !role.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    (user_id, user_is_bot, member_role_ids)
}

fn parse_interaction_command_fields(
    cmd_data: Option<&serde_json::Value>,
) -> (Option<String>, Option<String>, Option<u8>) {
    let command_name = cmd_data
        .and_then(|d| d.get("name"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let custom_id = cmd_data
        .and_then(|d| d.get("custom_id"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let component_type = cmd_data
        .and_then(|d| d.get("component_type"))
        .and_then(|v| v.as_u64())
        .and_then(|value| u8::try_from(value).ok());
    (command_name, custom_id, component_type)
}

fn parse_interaction_options(cmd_data: Option<&serde_json::Value>) -> Vec<InteractionOption> {
    cmd_data
        .and_then(|d| d.get("options"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|opt| {
                    let name = opt.get("name")?.as_str()?.to_string();
                    let value = opt.get("value").cloned().unwrap_or(serde_json::Value::Null);
                    Some(InteractionOption { name, value })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_interaction_message_binding(
    message: Option<&serde_json::Value>,
) -> (Option<String>, Option<String>, Option<String>) {
    let message_id = message
        .and_then(|m| m.get("id"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let message_channel_id = message
        .and_then(|m| m.get("channel_id"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let message_author_id = message
        .and_then(|m| m.get("author"))
        .and_then(|a| a.get("id"))
        .and_then(|v| v.as_str())
        .map(String::from);
    (message_id, message_channel_id, message_author_id)
}
