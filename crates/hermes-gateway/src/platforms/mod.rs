// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Platform adapter modules.
//!
//! Each platform is feature-gated so that only the adapters you need
//! are compiled into the binary.

#[cfg(feature = "telegram")]
pub mod telegram;

#[cfg(feature = "discord")]
pub mod discord;

#[cfg(feature = "slack")]
pub mod slack;

#[cfg(feature = "whatsapp")]
pub mod whatsapp;

#[cfg(feature = "whatsapp-cloud")]
pub mod whatsapp_cloud;

#[cfg(feature = "signal")]
pub mod signal;
#[cfg(feature = "signal")]
pub mod signal_rate_limit;

#[cfg(feature = "matrix")]
pub mod matrix;

#[cfg(feature = "irc")]
pub mod irc;

#[cfg(feature = "mattermost")]
pub mod mattermost;

#[cfg(feature = "dingtalk")]
pub mod dingtalk;

#[cfg(feature = "feishu")]
pub mod feishu;

#[cfg(feature = "line")]
pub mod line;

#[cfg(feature = "wecom")]
pub mod wecom;

#[cfg(feature = "wecom-callback")]
pub mod wecom_callback;

#[cfg(feature = "weixin")]
pub mod weixin;

#[cfg(feature = "qqbot")]
pub mod qqbot;

#[cfg(feature = "bluebubbles")]
pub mod bluebubbles;

#[cfg(feature = "email")]
pub mod email;

#[cfg(feature = "sms")]
pub mod sms;

#[cfg(feature = "homeassistant")]
pub mod homeassistant;

#[cfg(feature = "ntfy")]
pub mod ntfy;

#[cfg(feature = "google-chat")]
pub mod google_chat;

#[cfg(feature = "api-server")]
pub mod api_server;

#[cfg(feature = "webhook")]
pub mod webhook;
#[cfg(any(feature = "webhook", feature = "api-server"))]
pub mod webhook_auth;
#[cfg(feature = "webhook")]
pub mod webhook_replay;

pub mod helpers;
pub(crate) mod send_limit;
pub(crate) mod unconfirmed;

#[cfg(any(
    feature = "bluebubbles",
    feature = "feishu",
    feature = "matrix",
    feature = "mattermost",
    feature = "wecom",
    feature = "wecom-callback",
    feature = "weixin",
))]
mod remote_image;

#[cfg(any(feature = "webhook", feature = "wecom-callback"))]
mod listener;

#[cfg(test)]
#[cfg(any(feature = "email", feature = "irc"))]
mod tls_fixture;
