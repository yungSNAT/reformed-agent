// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Routes messages so that a platform keeps reading whilst turns run.

use super::*;
use tokio::sync::oneshot;
use tokio::task::JoinSet;

/// Messages one platform may have in hand before its receive loop waits.
const MAX_ROUTES: usize = 512;

/// Agent turns that run at the same time. A further turn waits for a free place, and its
/// session already counts as busy, so `/stop` and follow-ups still reach it.
pub(super) const MAX_CONCURRENT_TURNS: usize = 16;

/// The messages of one session that were received and whose turn has not started.
#[derive(Debug, Default)]
pub(super) struct WaitingMessages {
    routes: usize,
    /// Platform message ID and recovery record.
    records: VecDeque<(Option<String>, PathBuf)>,
}

#[cfg(test)]
impl WaitingMessages {
    pub(super) fn record_ids(&self) -> Vec<Option<String>> {
        self.records.iter().map(|(id, _)| id.clone()).collect()
    }
}

/// Runs each message of a platform in its own task.
///
/// Messages of one session are admitted in the order they arrived: a message starts once the
/// one before it runs its turn or is done. From then on the busy input mode decides what a
/// follow-up does. Other sessions do not wait. Dropping the dispatcher cancels its tasks.
pub struct MessageDispatcher {
    gateway: Arc<Gateway>,
    routes: JoinSet<()>,
    max_routes: usize,
    /// Resolves once the newest message of a session no longer holds up the next one.
    newest: HashMap<String, oneshot::Receiver<()>>,
}

impl MessageDispatcher {
    pub fn new(gateway: Arc<Gateway>) -> Self {
        Self::with_max_routes(gateway, MAX_ROUTES)
    }

    pub(super) fn with_max_routes(gateway: Arc<Gateway>, max_routes: usize) -> Self {
        Self {
            gateway,
            routes: JoinSet::new(),
            max_routes,
            newest: HashMap::new(),
        }
    }

    /// Start to route `incoming` and return without waiting for its turn.
    ///
    /// When this returns, a restart tells the user about the message if its turn never ran,
    /// so a platform may then confirm that it was received.
    pub async fn dispatch(&mut self, incoming: IncomingMessage, sender: IncomingSender) {
        while self.routes.try_join_next().is_some() {}
        if self.routes.len() >= self.max_routes {
            let _ = self.routes.join_next().await;
        }
        self.newest.retain(|_, settled| {
            matches!(settled.try_recv(), Err(oneshot::error::TryRecvError::Empty))
        });
        let session_key = self.gateway.session_manager.compose_session_key(
            &incoming.platform,
            &incoming.chat_id,
            &incoming.user_id,
        );
        self.gateway
            .begin_waiting(&session_key, &incoming, sender)
            .await;
        let (settled, newest) = oneshot::channel();
        let earlier = self.newest.insert(session_key.clone(), newest);
        let gateway = Arc::clone(&self.gateway);
        self.routes.spawn(async move {
            if let Some(earlier) = earlier {
                let _ = earlier.await;
            }
            let routed = gateway.route_message_settling(&incoming, sender, Some(settled));
            if let Err(err) = routed.await {
                warn!("Failed to route {} message: {}", incoming.platform, err);
            }
            gateway.end_waiting(&session_key).await;
        });
    }

    /// Wait until every message is routed and its turn has ended.
    pub async fn finish(&mut self) {
        while self.routes.join_next().await.is_some() {}
    }
}

impl Gateway {
    fn waiting_messages(&self) -> std::sync::MutexGuard<'_, HashMap<String, WaitingMessages>> {
        self.waiting_messages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether a restart should tell the user that this message was not handled.
    pub(super) async fn is_kept_waiting(
        &self,
        incoming: &IncomingMessage,
        sender: IncomingSender,
    ) -> bool {
        // Other commands act at once. A record would also make `/compress` refuse to run.
        let waits = !Self::is_slash_command(incoming, sender)
            || matches!(
                handle_command(&incoming.text),
                GatewayCommandResult::QueuePrompt { .. } | GatewayCommandResult::SteerPrompt { .. }
            );
        waits && self.admits_sender(incoming, sender).await
    }

    async fn begin_waiting(
        &self,
        session_key: &str,
        incoming: &IncomingMessage,
        sender: IncomingSender,
    ) {
        let record = if self.is_kept_waiting(incoming, sender).await {
            self.reply_begin(incoming, session_key, None)
                .await
                .unwrap_or_else(|err| {
                    warn!(session = %session_key, "no recovery record for a waiting message: {err}");
                    None
                })
        } else {
            None
        };
        let mut waiting = self.waiting_messages();
        let session = waiting.entry(session_key.to_string()).or_default();
        session.routes += 1;
        session
            .records
            .extend(record.map(|path| (incoming.message_id.clone(), path)));
    }

    /// The turn for this message has its own record now.
    pub(super) async fn stop_waiting(&self, session_key: &str, message_id: Option<&str>) {
        let record = self
            .waiting_messages()
            .get_mut(session_key)
            .and_then(|session| {
                let at = session
                    .records
                    .iter()
                    .position(|(id, _)| id.as_deref() == message_id)?;
                session.records.remove(at)
            });
        self.reply_finish(record.map(|(_, path)| path), None).await;
    }

    /// A follow-up can sit in the busy queue after its own route ended, and the running
    /// route takes it from there. So the records go when the session's last route ends.
    async fn end_waiting(&self, session_key: &str) {
        let records = {
            let mut waiting = self.waiting_messages();
            let Some(session) = waiting.get_mut(session_key) else {
                return;
            };
            session.routes -= 1;
            if session.routes > 0 {
                return;
            }
            waiting.remove(session_key).unwrap_or_default().records
        };
        for (_, path) in records {
            self.reply_finish(Some(path), None).await;
        }
    }
}
