/// RAII guard that clears active turn state and releases the fence permit if a
/// caller cancels `route_message` mid-turn.
struct ActiveTurnGuard {
    busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
    session_key: String,
    permit: Option<SessionFencePermit>,
    active: bool,
}

impl ActiveTurnGuard {
    fn new(
        busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
        session_key: String,
        permit: SessionFencePermit,
    ) -> Self {
        Self {
            busy_sessions,
            session_key,
            permit: Some(permit),
            active: true,
        }
    }

    async fn complete(mut self, outcome: ProcessingOutcome) -> SessionFencePermit {
        self.active = false;
        let mut busy = self.busy_sessions.write().await;
        busy.complete_active(&self.session_key, outcome);
        self.permit
            .take()
            .expect("active turn guard holds permit until completion")
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let permit = self.permit.take();
        if let Ok(mut busy) = self.busy_sessions.try_write() {
            busy.complete_active(&self.session_key, ProcessingOutcome::Cancelled);
            drop(permit);
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let busy_sessions = Arc::clone(&self.busy_sessions);
            let session_key = self.session_key.clone();
            handle.spawn(async move {
                let mut busy = busy_sessions.write().await;
                busy.complete_active(&session_key, ProcessingOutcome::Cancelled);
                drop(permit);
            });
        }
    }
}

enum RouteStep {
    Done,
    SwapReplay(IncomingMessage),
    CompletedTurn { error: Option<GatewayError> },
}

enum ClaimedTurn {
    Handled,
    SwapReplay(IncomingMessage),
    Active(ActiveTurnGuard),
}

#[derive(Clone, Copy)]
struct TurnClaimRequest<'a> {
    incoming: &'a IncomingMessage,
    session_key: &'a str,
    turn_text: &'a str,
}

impl Gateway {
    /// DM check → session lookup → agent loop → response.
    pub async fn route_message(&self, incoming: &IncomingMessage) -> Result<(), GatewayError> {
        self.route_message_from_sender(incoming, IncomingSender::human())
            .await
    }

    async fn pop_next_drain_event(
        &self,
        owned_permit: &Option<SessionFencePermit>,
        drained_turns: usize,
    ) -> Option<IncomingMessage> {
        let permit_key = owned_permit.as_ref()?.session_key().to_string();
        let next = {
            let mut busy = self.busy_sessions.write().await;
            busy.pop_next_pending(&permit_key)
        }?;
        if drained_turns > 0 && drained_turns.is_multiple_of(DRAIN_YIELD_INTERVAL) {
            tokio::task::yield_now().await;
        }
        Some(Self::busy_event_to_incoming(next))
    }

    /// Route an incoming message with platform-provided sender metadata.
    ///
    /// Runs the per-session drain in the caller's task because `Gateway` has no
    /// owned handle behind `&self`; caller cancellation drops [`ActiveTurnGuard`]
    /// to clear `active`, preserve leftover steer ahead of queued messages, and
    /// release the session permit without leaking it.
    pub async fn route_message_from_sender(
        &self,
        incoming: &IncomingMessage,
        sender: IncomingSender,
    ) -> Result<(), GatewayError> {
        let mut current = incoming.clone();
        let mut owned_permit: Option<SessionFencePermit> = None;
        let mut replayed = false;
        let mut drained_turns: usize = 0;
        let mut first_error: Option<GatewayError> = None;

        loop {
            match self
                .route_message_once_from_sender(&current, sender, replayed, &mut owned_permit)
                .await
            {
                Ok(RouteStep::SwapReplay(next)) => {
                    current = next;
                    replayed = true;
                    continue;
                }
                Ok(RouteStep::CompletedTurn { error }) => {
                    if let Some(err) = error {
                        first_error.get_or_insert(err);
                    }
                    drained_turns += 1;
                }
                Ok(RouteStep::Done) => {}
                Err(err) => {
                    first_error.get_or_insert(err);
                }
            }
            let Some(next) = self.pop_next_drain_event(&owned_permit, drained_turns).await else {
                break;
            };
            current = next;
            replayed = true;
        }
        drop(owned_permit);
        first_error.map_or(Ok(()), Err)
    }

    async fn admit_session_with_lifecycle(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
    ) -> Result<SessionAdmission, GatewayError> {
        let registry = self.hook_registry.read().await.clone();
        let mut admission = self
            .session_manager
            .admit_session(
                &incoming.platform,
                &incoming.chat_id,
                &incoming.user_id,
                self.browser_retirer.as_ref(),
            )
            .await
            .map_err(|error| GatewayError::Platform(error.to_owned()))?;
        if let Some(registry) = registry {
            let transition =
                std::mem::replace(&mut admission.transition, SessionTransition::Existing);
            if !matches!(transition, SessionTransition::Existing) {
                let incoming = incoming.clone();
                let session_key = session_key.to_string();
                // Once admission commits, the full hook sequence survives a cancelled route.
                let _ = tokio::spawn(async move {
                    Self::run_admission_lifecycle(&registry, &incoming, &session_key, transition)
                        .await;
                })
                .await;
            }
        }
        Ok(admission)
    }

    async fn send_busy_ack_if_enabled(
        &self,
        incoming: &IncomingMessage,
        ack: Option<String>,
    ) -> Result<(), GatewayError> {
        if self.config.display.busy_ack_enabled() {
            if let Some(ack) = ack {
                self.send_message_threaded(
                    &incoming.platform,
                    &incoming.chat_id,
                    &ack,
                    None,
                    Self::reply_thread_id(incoming),
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn step_turn_admission(
        &self,
        req: TurnClaimRequest<'_>,
        permit: Option<SessionFencePermit>,
        from_owned: bool,
    ) -> TurnAdmission {
        let event = Self::incoming_to_busy_event(req.incoming, req.turn_text);
        let mode = self.busy_input_mode();
        let mut busy = self.busy_sessions.write().await;
        match permit {
            Some(permit) if from_owned => busy.enter_owned_turn_with_permit(permit, event, mode),
            Some(permit) => busy.enter_turn_with_permit(permit, event, mode),
            None => busy.try_enter_turn(req.session_key, event, mode),
        }
    }

    fn take_matching_owned_permit(
        owned_permit: &mut Option<SessionFencePermit>,
        session_key: &str,
    ) -> Option<SessionFencePermit> {
        if owned_permit
            .as_ref()
            .is_some_and(|p| p.session_key() == session_key)
        {
            owned_permit.take()
        } else {
            None
        }
    }

    async fn claim_turn_for_session(
        &self,
        req: TurnClaimRequest<'_>,
        owned_permit: &mut Option<SessionFencePermit>,
        admission: &mut SessionAdmission,
    ) -> Result<ClaimedTurn, GatewayError> {
        let mut waited_permit = Self::take_matching_owned_permit(owned_permit, req.session_key);
        let mut from_owned = waited_permit.is_some();
        loop {
            let step = self
                .step_turn_admission(req, waited_permit.take(), from_owned)
                .await;
            from_owned = false;
            match step {
                TurnAdmission::Handled(decision) => {
                    self.send_busy_ack_if_enabled(req.incoming, decision.ack)
                        .await?;
                    return Ok(ClaimedTurn::Handled);
                }
                TurnAdmission::Acquired {
                    permit,
                    swapped_event,
                } => {
                    if let Some(front) = swapped_event {
                        let _ = owned_permit.get_or_insert(permit);
                        return Ok(ClaimedTurn::SwapReplay(Self::busy_event_to_incoming(*front)));
                    }
                    let guard = ActiveTurnGuard::new(
                        Arc::clone(&self.busy_sessions),
                        req.session_key.to_string(),
                        permit,
                    );
                    return Ok(ClaimedTurn::Active(guard));
                }
                TurnAdmission::Contended(waiter) => {
                    waited_permit = Some(waiter.wait().await);
                    *admission = self
                        .admit_session_with_lifecycle(req.incoming, req.session_key)
                        .await?;
                }
            }
        }
    }
}
