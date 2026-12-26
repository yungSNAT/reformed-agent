// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Destinations that blueprints, suggestions and imported Hermes jobs can name.

use super::{blueprint_deliver_config, DeliverTarget};

#[test]
fn blueprint_destinations_accept_each_platform_name_and_alias() {
    for (raw, target, destination) in [
        (
            "google_chat:spaces/AAAA/threads/T1",
            DeliverTarget::GoogleChat,
            Some("spaces/AAAA/threads/T1"),
        ),
        ("Google-Chat", DeliverTarget::GoogleChat, None),
        ("line:C1", DeliverTarget::Line, Some("C1")),
        (
            "whatsapp_cloud:+61400000000",
            DeliverTarget::WhatsAppCloud,
            Some("+61400000000"),
        ),
        ("whatsapp:1", DeliverTarget::WhatsApp, Some("1")),
        ("irc:#agents:ops", DeliverTarget::Irc, Some("#agents:ops")),
        ("mattermost:room", DeliverTarget::Mattermost, Some("room")),
        ("wechat", DeliverTarget::Weixin, None),
        ("wx", DeliverTarget::Weixin, None),
        ("imessage", DeliverTarget::BlueBubbles, None),
        ("ha", DeliverTarget::HomeAssistant, None),
    ] {
        let config = blueprint_deliver_config(raw).unwrap_or_else(|| panic!("{raw} is refused"));
        assert_eq!(config.target, target, "{raw}");
        assert_eq!(config.platform.as_deref(), destination, "{raw}");
    }
    // A blueprint cannot write to the Inbox.
    assert!(blueprint_deliver_config("inbox").is_none());
    assert!(blueprint_deliver_config("google_chats").is_none());
}
