// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! One-shot tool calls to a provider's public MCP server.
//!
//! The search providers' servers answer a bare `tools/call` POST, so there is no handshake and no
//! transport session to keep. `hermes-mcp` is the full client for servers a user configures.

use hermes_core::ToolError;
use reqwest::{redirect::Policy, Client};
use serde_json::{json, Value};
use std::time::Duration;

use super::search_rows::{read_bounded_body, MAX_RESPONSE_BYTES};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Cloudflare, in front of some providers, refuses a request that does not name its client.
const USER_AGENT: &str = "reformed-agent-web-search";
/// How Exa marks an answer that only says its free quota is spent.
const EXA_RATE_LIMITED: &str = "/_meta/ai.exa~1rateLimited";

pub(super) struct HostedMcp {
    client: Client,
    provider: &'static str,
    url: String,
}

fn setup_error(provider: &str, err: impl std::fmt::Display) -> ToolError {
    ToolError::ExecutionFailed(format!("{provider} client setup failed: {err}"))
}

impl HostedMcp {
    pub(super) fn new(provider: &'static str, url: &str) -> Result<Self, ToolError> {
        let client = Client::builder()
            .redirect(Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .user_agent(USER_AGENT)
            .build()
            .map_err(|err| setup_error(provider, err))?;
        Ok(Self {
            client,
            provider,
            url: url.to_owned(),
        })
    }

    pub(super) fn error(&self, problem: impl std::fmt::Display) -> ToolError {
        ToolError::ExecutionFailed(format!("{} search {problem}", self.provider))
    }

    /// The text that `tool` answers.
    pub(super) async fn call(&self, tool: &str, arguments: Value) -> Result<String, ToolError> {
        let response = self
            .client
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": tool, "arguments": arguments},
            }))
            .send()
            .await
            .map_err(|err| self.error(format_args!("request failed: {err}")))?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.error(format_args!("API returned HTTP {status}")));
        }
        let body = read_bounded_body(response, self.provider, MAX_RESPONSE_BYTES).await?;
        let reply = rpc_reply(&String::from_utf8_lossy(&body))
            .ok_or_else(|| self.error("returned an unreadable answer"))?;
        self.tool_text(&reply)
    }

    /// The provider's own words for a failure are untrusted and can repeat the query, so they are
    /// only logged.
    fn tool_text(&self, reply: &Value) -> Result<String, ToolError> {
        let result = &reply["result"];
        let text = result["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let flagged = result.pointer(EXA_RATE_LIMITED) == Some(&Value::Bool(true));
        // Some servers send `"error": null` beside a result.
        let failed = !reply["error"].is_null() || result["isError"] == true;
        if !flagged && !failed {
            return Ok(text);
        }
        let reason = reply["error"]["message"].as_str().unwrap_or(&text);
        tracing::debug!(
            provider = self.provider,
            reason,
            "hosted search tool failed"
        );
        if flagged || reason.to_ascii_lowercase().contains("rate limit") {
            return Err(self.error("reached its free rate limit"));
        }
        Err(self.error("returned an error"))
    }
}

/// The JSON-RPC response in `body`: the body itself, or one event of a server-sent stream.
fn rpc_reply(body: &str) -> Option<Value> {
    // Not `str::lines`, which would leave the lone CR that a stream may also end a line with.
    let stream = body.replace("\r\n", "\n").replace('\r', "\n");
    let events = stream.split("\n\n").map(|event| {
        event
            .split('\n')
            .filter_map(|line| line.strip_prefix("data:"))
            .collect::<Vec<_>>()
            .join("\n")
    });
    std::iter::once(body.to_owned())
        .chain(events)
        .filter_map(|message| serde_json::from_str::<Value>(&message).ok())
        .find(|reply| reply.get("result").is_some() || reply.get("error").is_some())
}

#[cfg(test)]
#[path = "hosted_mcp_tests.rs"]
mod tests;
