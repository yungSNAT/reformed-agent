// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Ephemeral requests go only to the local connection that submitted the turn.
//! They are never saved, replayed, or answered through a replacement connection.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_agent::InterruptController;
use hermes_core::sync::MutexExt;
use hermes_core::{TerminalBackend, ToolError, ToolHandler, ToolSchema};
use hermes_environments::local::resolve_path;
use hermes_tools::approval::{detect_dangerous_command, redact_approval_command};
use hermes_tools::gateway_approval::{SessionGeneration, PENDING_TTL};
use hermes_tools::waiting_command::{execute_waiting, Answer};
use hermes_tools::TerminalHandler;
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::{
    Conn, Handler, Origin, Outbox, Request, RpcError, Turn, INVALID_PARAMS, SESSION_NOT_FOUND,
};
use crate::approval::{ApprovalChoice, ApprovalPendingParams, ApprovalRespondParams};

pub(super) const METHODS: &[(&str, Handler)] = &[
    ("approval.pending", |r| Box::pin(pending(r))),
    ("approval.respond", |r| Box::pin(respond(r))),
];

// Leave time to report a lost confirmation before the desktop request times out.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(test)]
#[path = "cards_tests.rs"]
mod tests;

#[derive(Default)]
pub(super) struct Cards(Mutex<HashMap<u64, Client>>);

struct Client {
    outbox: Outbox,
    pending: HashMap<String, Pending>,
}

struct Pending {
    session: String,
    folder: String,
    stop: InterruptController,
    expires: Instant,
    generation: SessionGeneration,
    answer: oneshot::Sender<Answer>,
    payload: Value,
}

impl Cards {
    pub(super) fn listen(&self, conn: &Conn) {
        // A shared token can be presented through a tunnel. Only native clients and
        // private launches have the host capability issued during the handshake.
        if conn.canonical && conn.origin == Origin::Local && conn.host_read {
            self.0
                .lock_or_recover()
                .entry(conn.id)
                .or_insert_with(|| Client {
                    outbox: conn.outbox.clone(),
                    pending: HashMap::new(),
                });
        }
    }

    pub(super) fn disconnect(&self, id: u64) {
        self.0.lock_or_recover().remove(&id);
    }

    pub(super) fn interrupt(&self, session: &str) {
        for client in self.0.lock_or_recover().values_mut() {
            client
                .pending
                .retain(|_, pending| pending.session != session);
        }
    }

    fn take_pending(&self, owner: u64, session: &str, id: &str) -> Option<Pending> {
        let mut clients = self.0.lock_or_recover();
        let client = clients.get_mut(&owner)?;
        if client.pending.get(id)?.session != session {
            return None;
        }
        let pending = client.pending.remove(id)?;
        if pending.generation.is_retired()
            || pending.stop.is_interrupted()
            || client.outbox.is_closed()
            || Instant::now() >= pending.expires
        {
            return None;
        }
        Some(pending)
    }

    async fn answer(&self, owner: u64, session: &str, id: &str, allow: bool) -> &'static str {
        let Some(pending) = self.take_pending(owner, session, id) else {
            return "ended";
        };
        if !allow {
            return if pending.answer.send(Answer::Deny).is_ok() {
                "refused"
            } else {
                "ended"
            };
        }
        let (confirm, acknowledged) = oneshot::channel();
        let deadline = pending.expires.min(Instant::now() + CONFIRM_TIMEOUT);
        let choice = Answer::Once(Some((confirm, pending.folder)));
        if pending.answer.send(choice).is_ok()
            && matches!(
                tokio::time::timeout_at(deadline, acknowledged).await,
                Ok(Ok(()))
            )
        {
            "allowed"
        } else {
            "ended"
        }
    }

    /// The live cards this connection is waiting to answer for `session`, oldest expiry first.
    fn pending(&self, owner: u64, session: &str) -> Vec<Value> {
        let clients = self.0.lock_or_recover();
        let Some(client) = clients.get(&owner) else {
            return Vec::new();
        };
        if client.outbox.is_closed() {
            return Vec::new();
        }
        let now = Instant::now();
        let mut live: Vec<(&Instant, &Value)> = client
            .pending
            .values()
            .filter(|pending| {
                pending.session == session
                    && !pending.generation.is_retired()
                    && !pending.stop.is_interrupted()
                    && now < pending.expires
            })
            .map(|pending| (&pending.expires, &pending.payload))
            .collect();
        live.sort_by_key(|(expires, _)| **expires);
        live.into_iter()
            .map(|(_, payload)| payload.clone())
            .collect()
    }
}

async fn pending(r: Request) -> Result<Value, RpcError> {
    let invalid = || {
        (
            INVALID_PARAMS,
            "Expected a session and optional profile.".to_owned(),
        )
    };
    let params: ApprovalPendingParams =
        serde_json::from_value(Value::Object(r.params)).map_err(|_| invalid())?;
    if !r.chat.lock_sessions().contains_key(&params.session_id) {
        return Err((SESSION_NOT_FOUND, "session not found".to_owned()));
    }
    let approvals = r.chat.cards.pending(r.conn.id, &params.session_id);
    Ok(json!({"approvals": approvals}))
}

async fn respond(r: Request) -> Result<Value, RpcError> {
    let invalid = || {
        (
            INVALID_PARAMS,
            "Expected an approval request and once or deny.".to_owned(),
        )
    };
    let params: ApprovalRespondParams =
        serde_json::from_value(Value::Object(r.params)).map_err(|_| invalid())?;
    let allow = match params.choice {
        Some(ApprovalChoice::Once) => true,
        Some(ApprovalChoice::Deny) => false,
        _ => return Err(invalid()),
    };
    if params.all.is_some() || params.reason.is_some() {
        return Err(invalid());
    }
    let id = params.request_id.ok_or_else(invalid)?;
    let status = r
        .chat
        .cards
        .answer(r.conn.id, &params.session_id, &id, allow)
        .await;
    Ok(json!({"status": status}))
}

#[derive(Clone)]
pub(super) struct AskingTerminal {
    cards: Arc<Cards>,
    owner: u64,
    session: String,
    generation: SessionGeneration,
    stop: InterruptController,
    backend: Arc<dyn TerminalBackend>,
}

impl AskingTerminal {
    pub(super) fn for_turn(
        turn: &Turn,
        generation: &SessionGeneration,
        stop: &InterruptController,
        backend: &Arc<dyn TerminalBackend>,
    ) -> Option<Self> {
        let cards = &turn.chat.cards;
        if !backend.is_local_backend() || !cards.0.lock_or_recover().contains_key(&turn.owner) {
            return None;
        }
        Some(Self {
            cards: Arc::clone(cards),
            owner: turn.owner,
            session: turn.id.clone(),
            generation: generation.clone(),
            stop: stop.clone(),
            backend: Arc::clone(backend),
        })
    }

    async fn ask(&self, params: &Value) -> Option<Answer> {
        let (folder, mut payload) = card(params)?;
        let id = uuid::Uuid::new_v4().to_string();
        payload["request_id"] = json!(id);
        payload["choices"] = json!([ApprovalChoice::Once, ApprovalChoice::Deny]);
        let (answer, response) = oneshot::channel();
        let expires = Instant::now() + PENDING_TTL;
        let outbox = {
            let mut clients = self.cards.0.lock_or_recover();
            let client = clients.get_mut(&self.owner)?;
            if self.stop.is_interrupted()
                || self.generation.is_retired()
                || !send(
                    &client.outbox,
                    &self.session,
                    "approval.request",
                    payload.clone(),
                )
            {
                return None;
            }
            client.pending.insert(
                id.clone(),
                Pending {
                    session: self.session.clone(),
                    folder,
                    stop: self.stop.clone(),
                    expires,
                    generation: self.generation.clone(),
                    answer,
                    payload: payload.clone(),
                },
            );
            client.outbox.clone()
        };
        let _waiting = Waiting { terminal: self, id };
        let reply = tokio::select! {
            biased;
            () = outbox.closed() => Answer::Ended,
            () = tokio::time::sleep_until(expires) => Answer::Ended,
            reply = response => reply.unwrap_or(Answer::Ended),
        };
        if let Answer::Once(Some((_, folder))) = &reply {
            if working_folder(params).as_ref() != Some(folder)
                || !self.cards.0.lock_or_recover().contains_key(&self.owner)
                || outbox.is_closed()
                || self.stop.is_interrupted()
                || self.generation.is_retired()
                || Instant::now() >= expires
            {
                return Some(Answer::Ended);
            }
        }
        Some(reply)
    }
}

fn send(outbox: &Outbox, session: &str, kind: &str, payload: Value) -> bool {
    let frame = json!({"jsonrpc":"2.0", "method":"event",
        "params":{"type":kind, "session_id":session, "payload":payload}});
    outbox.send(frame.into()).is_ok()
}

// Removing the waiting future on interruption also removes its unanswered card.
struct Waiting<'a> {
    terminal: &'a AskingTerminal,
    id: String,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let terminal = self.terminal;
        let mut clients = terminal.cards.0.lock_or_recover();
        if let Some(client) = clients.get_mut(&terminal.owner) {
            client.pending.remove(&self.id);
            send(
                &client.outbox,
                &terminal.session,
                "approval.closed",
                json!({"request_id":self.id}),
            );
        }
    }
}

fn working_folder(params: &Value) -> Option<String> {
    let here = std::env::current_dir().ok()?;
    let path = match params.get("workdir") {
        Some(value) => here.join(resolve_path(value.as_str()?).ok()?),
        None => here,
    };
    ordinary_name(real_path(&path)?, |name| real_path(name.as_ref()))
}

fn real_path(path: &Path) -> Option<String> {
    path.canonicalize()
        .ok()?
        .into_os_string()
        .into_string()
        .ok()
}

/// `cmd.exe` cannot start in a `\\?\` path or on a network share. It moves to the Windows folder
/// and runs the command there, so only a folder on a drive gets a card. Without the prefix some
/// names, such as one that ends in a dot, mean another folder, so `resolve` must lead back here.
/// Only Windows has the prefix: elsewhere the real path is already the folder's name.
fn ordinary_name(folder: String, resolve: impl Fn(&str) -> Option<String>) -> Option<String> {
    let Some(name) = folder.strip_prefix(r"\\?\") else {
        return Some(folder);
    };
    let on_a_drive = matches!(
        name.as_bytes(),
        [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', ..]
    );
    (on_a_drive && resolve(name)? == folder).then(|| name.to_owned())
}

fn card(params: &Value) -> Option<(String, Value)> {
    let mut settings = params.as_object()?.clone();
    let command = settings.remove("command")?;
    let command = command.as_str()?;
    let folder = working_folder(params)?;
    let settings = (!settings.is_empty()).then(|| Value::Object(settings).to_string());
    // The terminal can rewrite sudo and route input into a password prompt.
    if command.contains("sudo")
        || params.get("stdin_data").is_some()
        || !folder.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
        || redact_approval_command(&folder) != folder
    {
        return None;
    }
    let reason = detect_dangerous_command(command).map_or_else(
        || "This command needs confirmation.".to_owned(),
        |f| f.description,
    );
    let payload =
        json!({"command": command, "folder": folder, "settings": settings, "reasons": [reason]});
    Some((folder, payload))
}

#[async_trait::async_trait]
impl ToolHandler for AskingTerminal {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let (terminal, asked) = (self.clone(), params.clone());
        execute_waiting(
            TerminalHandler::new(Arc::clone(&self.backend)),
            format!("desktop:{}", uuid::Uuid::new_v4()),
            "desktop",
            self.generation.clone(),
            params,
            move || {
                let (terminal, params) = (terminal.clone(), asked.clone());
                async move { terminal.ask(&params).await }
            },
        )
        .await
    }

    fn schema(&self) -> ToolSchema {
        TerminalHandler::new(Arc::clone(&self.backend)).schema()
    }
}
