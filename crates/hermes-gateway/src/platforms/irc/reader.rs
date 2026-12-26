// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Server message handling: registration, channel membership and inbound chat.

use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::{mpsc, watch, RwLock};
use tracing::warn;

use crate::gateway::IncomingMessage;

use super::access::SenderFilter;
use super::config::IrcConfig;
use super::protocol::{
    extract_nick, is_valid_irc_token, next_collision_nick, parse_inbound_privmsg, IrcMessage,
};
use super::transport::OutboundLine;

/// What the server has confirmed so far on this connection.
#[derive(Default)]
pub(super) struct SessionStatus {
    pub(super) registered: bool,
    pub(super) identify_answered: bool,
    /// Numeric or `ERROR` that refused registration. Only registration reads it.
    pub(super) registration_refusal: Option<String>,
    joined: HashSet<String>,
    refused: HashSet<String>,
}

impl SessionStatus {
    pub(super) fn is_joined(&self, channel: &str) -> bool {
        self.joined.contains(&channel.to_ascii_lowercase())
    }

    /// Whether the server has accepted or refused the join.
    pub(super) fn is_settled(&self, channel: &str) -> bool {
        self.is_joined(channel) || self.refused.contains(&channel.to_ascii_lowercase())
    }

    pub(super) fn record_join(&mut self, channel: &str) {
        let channel = channel.to_ascii_lowercase();
        self.refused.remove(&channel);
        self.joined.insert(channel);
    }

    fn record_departure(&mut self, channel: &str) {
        self.joined.remove(&channel.to_ascii_lowercase());
    }

    fn record_refusal(&mut self, channel: &str) {
        self.record_departure(channel);
        self.refused.insert(channel.to_ascii_lowercase());
    }
}

/// Applies each server message to the session.
pub(super) struct ServerReader {
    pub(super) config: IrcConfig,
    pub(super) filter: Arc<SenderFilter>,
    pub(super) nick: Arc<RwLock<String>>,
    pub(super) outbound: mpsc::Sender<OutboundLine>,
    pub(super) inbound: Arc<RwLock<Option<mpsc::Sender<IncomingMessage>>>>,
    pub(super) status: watch::Sender<SessionStatus>,
}

impl ServerReader {
    pub(super) async fn run(self, mut lines: mpsc::Receiver<IrcMessage>) {
        while let Some(msg) = lines.recv().await {
            self.handle(&msg).await;
        }
    }

    pub(super) async fn handle(&self, msg: &IrcMessage) {
        match (msg.command.as_str(), msg.params.as_slice()) {
            ("001", _) => self.handle_welcome(msg).await,
            ("433", _) if !self.status.borrow().registered => self.try_next_nick().await,
            ("432" | "436" | "464" | "465" | "ERROR", _) => {
                let code = msg.command.clone();
                self.status
                    .send_modify(|s| s.registration_refusal = Some(code));
            }
            ("900", _) => self.record_identify_answer(),
            ("NICK", [new_nick, ..]) if is_valid_irc_token(new_nick) => {
                if self.is_own_nick(extract_nick(&msg.prefix)).await {
                    *self.nick.write().await = new_nick.clone();
                }
            }
            ("JOIN", [channel, ..]) if self.is_own_nick(extract_nick(&msg.prefix)).await => {
                self.status.send_modify(|s| s.record_join(channel));
            }
            ("PART", [channel, ..]) if self.is_own_nick(extract_nick(&msg.prefix)).await => {
                self.leave(channel);
            }
            ("KICK", [channel, nick, ..]) if self.is_own_nick(nick).await => self.leave(channel),
            ("401" | "403" | "404" | "471" | "473" | "474" | "475" | "477", [_, target, ..]) => {
                self.handle_refusal(&msg.command, target);
            }
            ("NOTICE", [_, text, ..]) => self.handle_notice(extract_nick(&msg.prefix), text),
            ("PRIVMSG", [target, text, ..]) => self.dispatch_privmsg(msg, target, text).await,
            _ => {}
        }
    }

    async fn is_own_nick(&self, nick: &str) -> bool {
        nick.eq_ignore_ascii_case(&self.nick.read().await)
    }

    async fn handle_welcome(&self, msg: &IrcMessage) {
        if let Some(confirmed) = msg.params.first().filter(|n| is_valid_irc_token(n)) {
            *self.nick.write().await = confirmed.clone();
        }
        self.status.send_modify(|s| s.registered = true);
    }

    async fn try_next_nick(&self) {
        let mut nick = self.nick.write().await;
        *nick = next_collision_nick(&self.config.nickname, &nick);
        let _ = self.outbound.try_send(format!("NICK {nick}").into());
    }

    fn leave(&self, channel: &str) {
        warn!(channel, "IRC channel left; sends to it will fail");
        self.status.send_modify(|s| s.record_departure(channel));
    }

    /// Record a refused join, message or lookup. The server's free text is not logged.
    fn handle_refusal(&self, code: &str, target: &str) {
        warn!(code, target, "IRC server refused a request");
        match code {
            "401" if target.eq_ignore_ascii_case("NickServ") => self.record_identify_answer(),
            // 404 refuses one message without ending membership.
            "401" | "404" => {}
            _ => self.status.send_modify(|s| s.record_refusal(target)),
        }
    }

    fn handle_notice(&self, sender: &str, text: &str) {
        if !sender.eq_ignore_ascii_case("NickServ") {
            return;
        }
        let text = text.to_ascii_lowercase();
        let has = |phrases: &[&str]| phrases.iter().any(|phrase| text.contains(phrase));
        if has(&[
            "invalid",
            "incorrect",
            "denied",
            "not registered",
            "isn't registered",
        ]) {
            warn!("NickServ refused the IRC identification");
            self.record_identify_answer();
        } else if has(&[
            "identified",
            "recognized",
            "recognised",
            "accepted",
            "logged in",
        ]) {
            self.record_identify_answer();
        }
    }

    fn record_identify_answer(&self) {
        self.status.send_modify(|s| s.identify_answered = true);
    }

    async fn dispatch_privmsg(&self, msg: &IrcMessage, target: &str, text: &str) {
        if !self.filter.admits(&msg.prefix) {
            return;
        }
        let nick = self.nick.read().await.clone();
        let sender = extract_nick(&msg.prefix);
        let Some(incoming) = parse_inbound_privmsg(sender, target, text, &nick) else {
            return;
        };
        let is_configured = |chat: &str| {
            let mut channels = self.config.parsed_channels();
            channels.any(|channel| channel.eq_ignore_ascii_case(chat))
        };
        if !incoming.is_dm && !is_configured(&incoming.chat_id) {
            return;
        }
        if let Some(tx) = self.inbound.read().await.clone() {
            if let Err(err) = tx.try_send(incoming) {
                warn!("IRC inbound message not queued: {err}");
            }
        }
    }
}
