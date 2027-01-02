// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The HTTP client of a public search service.

use hermes_core::ToolError;
use reqwest::{redirect::Policy, Client};
use std::{sync::OnceLock, time::Duration};

/// Cloudflare, in front of some providers, refuses a request that does not name its client.
pub(super) const USER_AGENT: &str = "reformed-agent-web-search";

/// A client built at the first search. Building one loads the trusted certificates, and keyless
/// search is set up in every session that has no provider, whether or not it ever searches.
pub(super) struct SearchClient {
    provider: &'static str,
    timeout: Duration,
    client: OnceLock<Client>,
}

fn setup_error(provider: &str, err: impl std::fmt::Display) -> ToolError {
    ToolError::ExecutionFailed(format!("{provider} client setup failed: {err}"))
}

impl SearchClient {
    pub(super) fn new(provider: &'static str, timeout: Duration) -> Self {
        Self {
            provider,
            timeout,
            client: OnceLock::new(),
        }
    }

    pub(super) fn get(&self) -> Result<&Client, ToolError> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        let client = Client::builder()
            .redirect(Policy::none())
            .timeout(self.timeout)
            .user_agent(USER_AGENT)
            .build()
            .map_err(|err| setup_error(self.provider, err))?;
        Ok(self.client.get_or_init(|| client))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_client_is_built_once_and_only_when_asked_for() {
        let client = SearchClient::new("Exa", Duration::from_secs(1));
        assert!(client.client.get().is_none());
        let first: *const Client = client.get().unwrap();
        assert!(std::ptr::eq(first, client.get().unwrap()));
        assert!(setup_error("Exa", "tls")
            .to_string()
            .ends_with("Exa client setup failed: tls"));
    }
}
