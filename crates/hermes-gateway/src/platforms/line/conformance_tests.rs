// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Gateway adapter conformance suite for the pure-Rust LINE Messaging API adapter.
//!
//! Verified on recorded fixtures only (not live-tested against LINE's production API).

use serde_json::{json, Value};
use wiremock::{Request, ResponseTemplate};

use hermes_core::traits::PlatformAdapter;

use crate::conformance::{self, Capabilities, Inbound, Subject};
use crate::gateway::IncomingMessage;

use super::webhook::parse_line_events;
use super::{LineAdapter, LineConfig, MAX_LINE_BUBBLE_CHARS};

struct LineSubject;

impl Subject for LineSubject {
    const PLATFORM: &'static str = "line";
    const CHAT: &'static str = "23";
    const SECRET: &'static str = "line-conformance-secret-token";

    fn capabilities() -> Capabilities {
        Capabilities {
            max_text_chars: Some(MAX_LINE_BUBBLE_CHARS),
            native_image_url: true,
            edits: false,
            deletes: false,
            reactions: false,
            inbound: Some(Inbound {
                text: inbound_text,
                empty: inbound_empty,
            }),
        }
    }

    fn adapter(base_url: &str) -> Box<dyn PlatformAdapter> {
        Box::new(
            LineAdapter::new(LineConfig {
                channel_access_token: Self::SECRET.to_owned(),
                channel_secret: "line-conformance-hmac-secret".to_owned(),
                api_base_url: base_url.to_owned(),
                home_channel: Some(Self::CHAT.to_owned()),
                allowed_users: Vec::new(),
                allowed_groups: Vec::new(),
                allowed_rooms: Vec::new(),
                allow_all_users: true,
                proxy: Default::default(),
            })
            .expect("conformance LINE adapter"),
        )
    }

    fn ok_response(_request: &Request) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({ "sentMessages": [] }))
    }

    fn delivered_text(request: &Request) -> Option<String> {
        Self::delivered_texts(request).into_iter().next()
    }

    fn delivered_texts(request: &Request) -> Vec<String> {
        let body: Value = serde_json::from_slice(&request.body).expect("LINE request JSON");
        body["messages"]
            .as_array()
            .expect("LINE message batch")
            .iter()
            .filter(|m| m.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|m| m.get("text").and_then(Value::as_str))
            .map(ToOwned::to_owned)
            .collect()
    }

    fn delivered_chat(request: &Request) -> Option<String> {
        let body: Value = serde_json::from_slice(&request.body).ok()?;
        body.get("to")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    }
}

fn inbound_text(user: &str, message_id: &str, text: &str) -> Option<IncomingMessage> {
    parse_line_events(&json!({
        "events": [{
            "type": "message",
            "source": {"type": "user", "userId": user},
            "message": {"id": message_id, "type": "text", "text": text}
        }]
    }))
    .pop()
    .map(|ev| ev.incoming)
}

fn inbound_empty() -> Option<IncomingMessage> {
    parse_line_events(&json!({
        "events": [{
            "type": "message",
            "source": {"type": "user", "userId": "23"},
            "message": {"id": "empty-1", "type": "text", "text": "   "}
        }]
    }))
    .pop()
    .map(|ev| ev.incoming)
}

#[tokio::test]
async fn line_conformance() {
    conformance::run::<LineSubject>(&[]).await;
}
