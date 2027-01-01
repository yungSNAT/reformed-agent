// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Web search for a setup with no search provider: public services that need no API key.

use async_trait::async_trait;
use hermes_core::ToolError;
use serde_json::Value;
use std::time::Duration;

use super::hosted_search::{HostedExaSearch, HostedParallelSearch};
use super::keenable::KeenableSearchBackend;
use crate::tools::web::WebSearchBackend;

/// The most one provider may take before the next is asked.
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(20);

/// Asks Keenable, then Exa, then Parallel, until one has results.
///
/// Their free quotas are separate, and a refusal, an outage or an answer that cannot be read says
/// nothing about the next provider, so any failure moves on.
pub(super) struct KeylessSearchBackend {
    providers: Vec<(&'static str, Box<dyn WebSearchBackend>)>,
    timeout: Duration,
}

impl KeylessSearchBackend {
    pub(super) fn from_env() -> Result<Self, ToolError> {
        Ok(Self {
            providers: vec![
                ("keenable", Box::new(KeenableSearchBackend::from_env()?)),
                ("exa", Box::new(HostedExaSearch::new()?)),
                ("parallel", Box::new(HostedParallelSearch::new()?)),
            ],
            timeout: PROVIDER_TIMEOUT,
        })
    }
}

#[async_trait]
impl WebSearchBackend for KeylessSearchBackend {
    async fn search(
        &self,
        query: &str,
        num_results: usize,
        category: Option<&str>,
    ) -> Result<String, ToolError> {
        if query.trim().is_empty() {
            return Err(ToolError::InvalidParams("'query' is empty".into()));
        }
        let mut nothing_found: Option<Value> = None;
        let mut failures = Vec::new();
        for (name, provider) in &self.providers {
            let search = provider.search(query, num_results, category);
            let outcome = tokio::time::timeout(self.timeout, search)
                .await
                .unwrap_or_else(|_| {
                    Err(ToolError::Timeout(format!(
                        "no answer in {:?}",
                        self.timeout
                    )))
                });
            let reason = match outcome {
                Ok(output) => {
                    let answer: Value = serde_json::from_str(&output).unwrap_or_default();
                    if answer["results"].get(0).is_some() {
                        return Ok(output);
                    }
                    nothing_found.get_or_insert(answer);
                    continue;
                }
                Err(ToolError::ExecutionFailed(reason)) => reason,
                Err(err) => err.to_string(),
            };
            tracing::info!(provider = name, %reason, "keyless web search moves on");
            failures.push(format!("{name}: {reason}"));
        }
        let Some(mut answer) = nothing_found else {
            return Err(ToolError::ExecutionFailed(format!(
                "No keyless search provider answered. {}. Retry later, or set the API key of a search \
                 provider, such as EXA_API_KEY",
                failures.join("; ")
            )));
        };
        // Nothing found is a weaker claim when part of the providers could not be asked.
        if !failures.is_empty() {
            answer["unavailable"] = failures.into();
        }
        Ok(answer.to_string())
    }
}

#[cfg(test)]
#[path = "keyless_tests.rs"]
mod tests;
