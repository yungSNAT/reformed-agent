// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::super::*;
use super::retry::{
    compute_retry_delay, exponential_backoff, is_retryable_graph_status,
    is_retryable_transport_error, sleep_if_nonzero,
};
use super::{friendly_graph_error, MicrosoftGraphClient};

pub(super) struct GraphAttempt<'a> {
    pub(super) method: Method,
    pub(super) url: reqwest::Url,
    pub(super) body: Option<&'a Value>,
    pub(super) transport_label: &'a str,
}

#[derive(Default)]
struct AttemptState {
    attempt: usize,
    refreshed_after_401: bool,
}

enum SendAttemptError {
    Token(TeamsPipelineError),
    Transport(reqwest::Error),
}

enum StatusAction {
    Success(reqwest::Response),
    RefreshToken(String),
    RetryDelay(Duration),
    Fail(TeamsPipelineError),
}

pub(super) enum AttemptBodyError {
    Read(reqwest::Error),
    Fatal(TeamsPipelineError),
}

fn graph_transport_error(label: &str, err: reqwest::Error) -> TeamsPipelineError {
    TeamsPipelineError::Graph {
        status: 0,
        message: format!("{label}: {err}"),
    }
}

impl MicrosoftGraphClient {
    pub(super) async fn run_with_retries<T, F, Fut>(
        &self,
        request: GraphAttempt<'_>,
        mut consume_success: F,
    ) -> TeamsPipelineResult<T>
    where
        F: FnMut(reqwest::Response) -> Fut,
        Fut: std::future::Future<Output = Result<T, AttemptBodyError>>,
    {
        let mut state = AttemptState::default();
        loop {
            let attempt = state.attempt;
            debug_assert!(
                attempt <= self.max_retries,
                "Graph retry loop exceeded max_retries"
            );
            let action = self.send_and_evaluate_attempt(&request, &state).await;
            state.attempt = attempt.saturating_add(1);
            let exhausted = attempt >= self.max_retries;
            match action {
                StatusAction::Success(response) => match consume_success(response).await {
                    Ok(value) => return Ok(value),
                    Err(AttemptBodyError::Fatal(err)) => return Err(err),
                    Err(AttemptBodyError::Read(err)) if exhausted => {
                        return Err(graph_transport_error("Graph download read failed", err));
                    }
                    Err(AttemptBodyError::Read(_)) => {
                        sleep_if_nonzero(exponential_backoff(self.retry_base_delay, attempt)).await;
                    }
                },
                StatusAction::RefreshToken(stale_token) => {
                    state.refreshed_after_401 = true;
                    self.token_provider
                        .clear_cache_if_matches(&stale_token)
                        .await;
                }
                StatusAction::RetryDelay(delay) => sleep_if_nonzero(delay).await,
                StatusAction::Fail(err) => return Err(err),
            }
        }
    }

    async fn send_and_evaluate_attempt(
        &self,
        request: &GraphAttempt<'_>,
        state: &AttemptState,
    ) -> StatusAction {
        let exhausted = state.attempt >= self.max_retries;
        let (response, token) = match self.send_graph_attempt(request).await {
            Ok(pair) => pair,
            Err(SendAttemptError::Token(err)) => return StatusAction::Fail(err),
            Err(SendAttemptError::Transport(err))
                if exhausted || !is_retryable_transport_error(&err) =>
            {
                return StatusAction::Fail(graph_transport_error(request.transport_label, err));
            }
            Err(SendAttemptError::Transport(_)) => {
                return StatusAction::RetryDelay(exponential_backoff(
                    self.retry_base_delay,
                    state.attempt,
                ));
            }
        };
        self.evaluate_response_status(response, token, exhausted, state)
            .await
    }

    async fn send_graph_attempt(
        &self,
        request_spec: &GraphAttempt<'_>,
    ) -> Result<(reqwest::Response, String), SendAttemptError> {
        let token = self
            .token_provider
            .get_access_token(false)
            .await
            .map_err(SendAttemptError::Token)?;
        let mut request = self
            .client
            .request(request_spec.method.clone(), request_spec.url.clone())
            .bearer_auth(&token);
        if let Some(payload) = request_spec.body {
            request = request.json(payload);
        }
        let response = request.send().await.map_err(SendAttemptError::Transport)?;
        Ok((response, token))
    }

    async fn evaluate_response_status(
        &self,
        response: reqwest::Response,
        token: String,
        exhausted: bool,
        state: &AttemptState,
    ) -> StatusAction {
        let status = response.status();
        if status.is_success() {
            return StatusAction::Success(response);
        }
        if status == StatusCode::UNAUTHORIZED
            && !exhausted
            && !state.refreshed_after_401
            && self.token_provider.can_refresh()
        {
            return StatusAction::RefreshToken(token);
        }
        if !exhausted && is_retryable_graph_status(status) {
            return StatusAction::RetryDelay(compute_retry_delay(
                Some(response.headers()),
                state.attempt,
                self.retry_base_delay,
                Timestamp::now(),
            ));
        }
        let text = response.text().await.unwrap_or_default();
        StatusAction::Fail(friendly_graph_error(status, &text))
    }
}
