// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Gateway adapter conformance suite for the Meta WhatsApp Cloud API adapter.
//!
//! Verified on recorded fixtures only (not live-tested against Meta's Graph API).

use serde_json::{json, Value};
use wiremock::{Request, ResponseTemplate};

use hermes_core::traits::PlatformAdapter;

use crate::conformance::{self, Capabilities, Inbound, Subject};
use crate::gateway::IncomingMessage;

use super::webhook::parse_webhook_messages;
use super::{WhatsAppCloudAdapter, WhatsAppCloudConfig, MAX_WHATSAPP_CLOUD_CHARS};

struct WhatsAppCloudSubject;

impl Subject for WhatsAppCloudSubject {
    const PLATFORM: &'static str = "whatsapp_cloud";
    const CHAT: &'static str = "+23";
    const SECRET: &'static str = "wa-cloud-conformance-secret";

    fn capabilities() -> Capabilities {
        Capabilities {
            max_text_chars: Some(MAX_WHATSAPP_CLOUD_CHARS),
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
            WhatsAppCloudAdapter::new(WhatsAppCloudConfig {
                access_token: Self::SECRET.to_owned(),
                phone_number_id: "100200300".to_owned(),
                api_base_url: base_url.to_owned(),
                api_version: "v20.0".to_owned(),
                app_secret: None,
                verify_token: None,
                waba_id: None,
                allowed_users: Vec::new(),
                allow_all_users: true,
                proxy: Default::default(),
            })
            .expect("conformance WhatsApp Cloud adapter"),
        )
    }

    fn ok_response(_request: &Request) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "messaging_product": "whatsapp",
            "messages": [{"id": "wamid.ok"}]
        }))
    }

    fn delivered_text(request: &Request) -> Option<String> {
        let body: Value = serde_json::from_slice(&request.body).ok()?;
        if body.get("type").and_then(Value::as_str) != Some("text") {
            return None;
        }
        body.get("text")
            .and_then(|t| t.get("body"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    }

    fn delivered_chat(request: &Request) -> Option<String> {
        let body: Value = serde_json::from_slice(&request.body).ok()?;
        body.get("to")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    }
}

fn inbound_text(user: &str, message_id: &str, text: &str) -> Option<IncomingMessage> {
    parse_webhook_messages(
        &json!({
            "entry": [{
                "id": "waba-conformance",
                "changes": [{"value": {"messages": [{
                    "id": message_id,
                    "from": user,
                    "type": "text",
                    "text": {"body": text}
                }]}}]
            }]
        }),
        None,
        None,
    )
    .pop()
}

fn inbound_empty() -> Option<IncomingMessage> {
    parse_webhook_messages(
        &json!({
            "entry": [{
                "id": "waba-conformance",
                "changes": [{"value": {"messages": [{
                    "id": "wamid.empty",
                    "from": "23",
                    "type": "text",
                    "text": {"body": "   "}
                }]}}]
            }]
        }),
        None,
        None,
    )
    .pop()
}

#[tokio::test]
async fn whatsapp_cloud_conformance() {
    conformance::run::<WhatsAppCloudSubject>(&[]).await;
}
