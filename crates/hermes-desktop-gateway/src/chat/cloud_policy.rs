// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The profile's cloud rule, `[safety].cloud_escalation`, applied to each model call that a chat
//! or a one-shot request makes. `HERMES_CLOUD_ESCALATION` stays an upper bound.

use hermes_config::GatewayConfig;
use hermes_provider_runtime::{
    provider_runtime_diagnostic, validate_cloud_escalation, CloudEscalationPolicy,
};

const BLOCKED: &str =
    "This profile does not allow cloud providers, and this model is not known to \
    run on this computer, so nothing was sent. Choose a local model (a server of your own goes \
    under the provider name `custom`), or change safety.cloud_escalation in config.yaml, or in the \
    settings file that sets it.";

/// A call the rule refuses: the reason word of `setup.status`, and the text to show.
pub(super) type Refusal = (&'static str, String);

/// The refusal whilst a settings file cannot be read, which `error` says.
pub(super) fn unreadable(error: impl std::fmt::Display) -> Refusal {
    let text = format!("{error}, so nothing was sent. Correct the file, then try again.");
    ("policy_unreadable", text)
}

/// The rule for a call to `model`, or why the call must not be made. `config` is the turn's
/// ([`Chat::turn_config`](super::Chat::turn_config)), which holds what the settings files say now,
/// so 1 reading decides the check, the call and each route the agent loop builds. A settings file
/// that cannot be read refuses the call.
pub(super) fn for_call(
    config: &GatewayConfig,
    model: &str,
) -> Result<CloudEscalationPolicy, Refusal> {
    let allowed = config.safety.allows_cloud().map_err(unreadable)?;
    let policy = if allowed {
        CloudEscalationPolicy::from_env()
    } else {
        CloudEscalationPolicy::Never
    };
    let route = provider_runtime_diagnostic(config, model);
    validate_cloud_escalation(
        policy,
        &route.requested_provider,
        &route.runtime_provider,
        route.base_url.as_deref(),
    )
    .map_err(|_| ("cloud_blocked", BLOCKED.to_owned()))?;
    Ok(policy)
}
