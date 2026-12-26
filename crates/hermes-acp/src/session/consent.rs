//! One client decision per tool invocation. Never persist a grant across turns.
use super::SessionManager;
use crate::protocol::AcpResponse;
use hermes_core::file_edit::{CALL_PARAM, SESSION_PARAM};
use hermes_core::sync::MutexExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Default)]
pub(super) struct Client {
    send: Option<UnboundedSender<String>>,
    draining: bool,
    // Keep the entry after the first reply until its waiter checks the same connection.
    pending: HashMap<String, Option<mpsc::Sender<bool>>>,
}

pub(crate) struct Connection<'a>(&'a Mutex<Client>);

impl Connection<'_> {
    // Refuse new permission requests and keep the profile reserved until the
    // server finishes the prompts already running on this transport.
    pub(crate) fn stop_reading(&self) {
        *self.0.lock_or_recover() = Client {
            draining: true,
            ..Client::default()
        };
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        *self.0.lock_or_recover() = Client::default();
    }
}

impl SessionManager {
    /// Recovery profiles use the editor as the sole source of tool consent.
    pub fn editor_permissions(&self) -> bool {
        self.checkpoints.is_some()
    }

    pub(crate) fn connect_editor(
        &self,
        send: UnboundedSender<String>,
    ) -> std::io::Result<Option<Connection<'_>>> {
        if !self.editor_permissions() {
            return Ok(None);
        }
        let mut client = self.client.lock_or_recover();
        if client.draining || client.send.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "An editor is already connected to this recovery profile",
            ));
        }
        client.send = Some(send);
        Ok(Some(Connection(&self.client)))
    }

    pub(crate) fn permission_reply(&self, line: &str) -> bool {
        let Ok(reply) = serde_json::from_str::<AcpResponse>(line) else {
            return false;
        };
        let Some(Value::String(id)) = reply.id else {
            return false;
        };
        if !id.starts_with("permission-") {
            return false;
        }
        let mut client = self.client.lock_or_recover();
        if let Some(decision) = client.pending.get_mut(&id).and_then(Option::take) {
            let approved = reply.jsonrpc == "2.0"
                && reply.error.is_none()
                && reply
                    .result
                    .as_ref()
                    .and_then(|r| r.get("outcome"))
                    .is_some_and(|o| o["outcome"] == "selected" && o["optionId"] == "allow-once");
            let _ = decision.send(approved);
        }
        true
    }

    fn current_turn(&self, session: &str, seq: u64) -> bool {
        self.sessions
            .lock_or_recover()
            .get(session)
            .is_some_and(|s| s.turn_seq == Some(seq) && seq > s.cancel_through)
    }

    /// Called from a synchronous tool handler on the CLI's multithreaded runtime.
    pub fn approve_tool(&self, session: &str, seq: u64, name: &str, args: &Value) -> bool {
        if !self.current_turn(session, seq)
            || self.checkpoint_failed()
            || tokio::runtime::Handle::try_current()
                .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::CurrentThread)
        {
            return false;
        }
        // Some clients only display the title. Include the operation to be approved.
        let mut input = args.clone();
        if let Some(map) = input.as_object_mut() {
            map.remove(SESSION_PARAM);
            map.remove(CALL_PARAM);
        }
        let id = format!("permission-{}", uuid::Uuid::new_v4());
        let request = json!({
            "jsonrpc":"2.0", "id":id, "method":"session/request_permission",
            "params":{"sessionId":session,
                "toolCall":{
                    "toolCallId":id,
                    "title":format!("{name} {input}"),
                    "rawInput":input,
                    "status":"pending"
                },
                "options":[
                    {"optionId":"allow-once","kind":"allow_once","name":"Allow once"},
                    {"optionId":"reject-once","kind":"reject_once","name":"Reject once"}
                ]
            }
        });
        let (tx, rx) = mpsc::channel();
        {
            let mut client = self.client.lock_or_recover();
            let Some(send) = &client.send else {
                return false;
            };
            if send.send(request.to_string()).is_err() {
                return false;
            }
            client.pending.insert(id.clone(), Some(tx));
        }
        let start = Instant::now();
        self.await_decision(session, seq, &id, rx, || {
            Duration::from_secs(120).saturating_sub(start.elapsed())
        })
    }

    fn await_decision(
        &self,
        session: &str,
        seq: u64,
        id: &str,
        rx: mpsc::Receiver<bool>,
        time_left: impl Fn() -> Duration,
    ) -> bool {
        let approved = tokio::task::block_in_place(|| {
            while self.current_turn(session, seq) {
                let remaining = time_left();
                if remaining.is_zero() {
                    break;
                }
                match rx.recv_timeout(remaining.min(Duration::from_millis(100))) {
                    Ok(allow) => return allow,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
            false
        });
        let connected = {
            let mut client = self.client.lock_or_recover();
            matches!(client.pending.remove(id), Some(None))
                && client.send.as_ref().is_some_and(|s| !s.is_closed())
        };
        approved
            && connected
            && self.current_turn(session, seq)
            && !self.checkpoint_failed()
            && !time_left().is_zero()
    }
}

#[cfg(test)]
mod tests;
