// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Gateway adapter conformance suite for the pure-Rust Google Chat adapter.
//!
//! Verified on recorded fixtures only (not live-tested against live Google Chat APIs).

use serde_json::{json, Value};
use wiremock::{Request, ResponseTemplate};

use hermes_core::traits::PlatformAdapter;

use crate::conformance::{self, Capabilities, Inbound, Subject};
use crate::gateway::IncomingMessage;

use super::events::parse_chat_event;
use super::{GoogleChatAdapter, GoogleChatConfig, MAX_GOOGLE_CHAT_CHARS};

struct GoogleChatSubject;

impl Subject for GoogleChatSubject {
    const PLATFORM: &'static str = "google_chat";
    const CHAT: &'static str = "spaces/CONFORMANCE1";
    const SECRET: &'static str = "gchat-conformance-secret-token";

    fn capabilities() -> Capabilities {
        Capabilities {
            max_text_chars: Some(MAX_GOOGLE_CHAT_CHARS),
            native_image_url: false,
            edits: true,
            deletes: true,
            reactions: false,
            inbound: Some(Inbound {
                text: inbound_text,
                empty: inbound_empty,
            }),
        }
    }

    fn adapter(base_url: &str) -> Box<dyn PlatformAdapter> {
        let mut adapter = GoogleChatAdapter::new(GoogleChatConfig {
            access_token: Self::SECRET.to_owned(),
            api_base_url: format!("{base_url}/v1"),
            home_space: Some(Self::CHAT.to_owned()),
            allowed_users: Vec::new(),
            allow_all_users: true,
            inbound_audience: None,
            inbound_service_account: None,
            proxy: Default::default(),
        })
        .expect("conformance Google Chat adapter");
        adapter.write_interval = std::time::Duration::from_millis(1);
        Box::new(adapter)
    }

    fn ok_response(_request: &Request) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "name": "spaces/CONFORMANCE1/messages/7"
        }))
    }

    fn delivered_text(request: &Request) -> Option<String> {
        let body: Value = serde_json::from_slice(&request.body).ok()?;
        body.get("text")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    }

    fn delivered_chat(request: &Request) -> Option<String> {
        let path = request.url.path();
        let trimmed = path.strip_prefix("/v1/")?;
        trimmed.strip_suffix("/messages").map(ToOwned::to_owned)
    }
}

fn inbound_text(user: &str, message_id: &str, text: &str) -> Option<IncomingMessage> {
    parse_chat_event(&json!({
        "type": "MESSAGE",
        "space": {"name": GoogleChatSubject::CHAT, "spaceType": "DIRECT_MESSAGE"},
        "message": {
            "name": message_id,
            "sender": {"email": user},
            "text": text
        }
    }))
}

fn inbound_empty() -> Option<IncomingMessage> {
    parse_chat_event(&json!({
        "type": "MESSAGE",
        "space": {"name": GoogleChatSubject::CHAT, "spaceType": "DIRECT_MESSAGE"},
        "message": {
            "name": "empty-1",
            "sender": {"email": "u@example.test"},
            "text": "   "
        }
    }))
}

#[tokio::test]
async fn google_chat_conformance() {
    conformance::run::<GoogleChatSubject>(&[]).await;
}
