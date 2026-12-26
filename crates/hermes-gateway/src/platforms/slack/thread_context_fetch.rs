// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Paginated Slack `conversations.replies` fetching for thread context.

use hermes_core::errors::GatewayError;

use super::session_title::parse_slack_api_json;
use super::session_title::require_non_empty_field;
use super::thread_context::build_slack_thread_context;
use super::thread_context::is_valid_slack_ts;
use super::thread_context::validate_optional_slack_ts;
use super::thread_context::SlackSenderAllowlist;
use super::thread_context::SlackThreadContext;
use super::thread_context::SlackThreadContextOptions;
use super::thread_context::MAX_SLACK_REPLY_PAGES;
use super::SlackAdapter;

fn build_replies_query(
    channel: &str,
    thread_ts: &str,
    before_ts: &str,
    oldest: Option<&str>,
    cursor: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut query = vec![
        ("channel", channel.to_owned()),
        ("ts", thread_ts.to_owned()),
        ("latest", before_ts.to_owned()),
        ("inclusive", "false".to_owned()),
        ("limit", "200".to_owned()),
    ];
    if let Some(after) = oldest {
        query.push(("oldest", after.to_owned()));
    }
    if let Some(next) = cursor {
        query.push(("cursor", next.to_owned()));
    }
    query
}

impl SlackAdapter {
    async fn fetch_replies_page(
        &self,
        endpoint: &str,
        query: &[(&str, String)],
    ) -> Result<(Vec<serde_json::Value>, Option<String>), GatewayError> {
        let resp = self
            .client
            .get(endpoint)
            .bearer_auth(&self.config.token)
            .query(query)
            .send()
            .await
            .map_err(|err| {
                GatewayError::ConnectionFailed(format!("Slack conversations.replies failed: {err}"))
            })?;
        let page = parse_slack_api_json("conversations.replies", resp).await?;
        let messages = page
            .get("messages")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| {
                GatewayError::SendFailed(
                    "Slack conversations.replies returned no messages array".into(),
                )
            })?
            .clone();
        let next_cursor = match page.pointer("/response_metadata/next_cursor") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(value)) => Some(value.trim())
                .filter(|cursor| !cursor.is_empty())
                .map(str::to_owned),
            _ => {
                return Err(GatewayError::SendFailed(
                    "Slack conversations.replies returned an invalid cursor".into(),
                ))
            }
        };
        if next_cursor.is_none() && page["has_more"] == true {
            return Err(GatewayError::SendFailed(
                "Slack conversations.replies returned more replies without a cursor".into(),
            ));
        }
        Ok((messages, next_cursor))
    }

    /// Fetches bounded Slack thread history via `conversations.replies` and
    /// classifies every message against `allowlist`. An unfinished lookup
    /// cannot identify the latest replies and returns an error.
    pub async fn fetch_thread_context(
        &self,
        channel: &str,
        thread_ts: &str,
        before_ts: &str,
        allowlist: &SlackSenderAllowlist,
        options: &SlackThreadContextOptions,
    ) -> Result<SlackThreadContext, GatewayError> {
        let channel = require_non_empty_field("channel", channel)?;
        if !is_valid_slack_ts(thread_ts) || !is_valid_slack_ts(before_ts) {
            return Err(GatewayError::Platform(
                "Slack fetch_thread_context requires valid thread_ts and before_ts".into(),
            ));
        }
        let oldest = validate_optional_slack_ts(options.after_ts.as_deref())?;
        let endpoint = format!(
            "{}/conversations.replies",
            self.api_base.trim_end_matches('/')
        );
        let max_pages = options.max_pages.clamp(1, MAX_SLACK_REPLY_PAGES);
        let mut cursor: Option<String> = None;
        let mut raw_messages = Vec::new();

        for _ in 0..max_pages {
            let query =
                build_replies_query(channel, thread_ts, before_ts, oldest, cursor.as_deref());
            let (messages, next_cursor) = self.fetch_replies_page(&endpoint, &query).await?;
            raw_messages.extend(messages);
            cursor = next_cursor;
            if cursor.is_none() {
                break;
            }
        }

        if cursor.is_some() {
            return Err(GatewayError::SendFailed(
                "Slack conversations.replies exceeded the page limit".into(),
            ));
        }
        build_slack_thread_context(&raw_messages, thread_ts, before_ts, allowlist, options)
    }
}
