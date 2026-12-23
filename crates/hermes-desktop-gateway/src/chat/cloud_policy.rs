//! The profile's cloud rule, `[safety].cloud_escalation`, applied to each model call that a chat
//! or a one-shot request makes. `HERMES_CLOUD_ESCALATION` stays an upper bound.

use std::env::VarError;

use hermes_config::GatewayConfig;
use hermes_provider_runtime::{
    provider_runtime_diagnostic, validate_cloud_escalation, CloudEscalationPolicy,
};

use super::verify_key::{load_config_value, resolve_effective_policy};
use super::Chat;

const BLOCKED: &str = "This profile does not allow cloud providers, and this model needs one, \
    so nothing was sent. Choose a model on this computer, or change safety.cloud_escalation in \
    config.yaml.";

/// A call the rule refuses: the reason word of `setup.status`, and the text to show.
pub(super) type Refusal = (&'static str, String);

impl Chat {
    /// The rule for a call to `model`, or why the call must not be made. It is read for each
    /// call, so a rule added whilst the gateway runs counts at once. A `config.yaml` that cannot
    /// be read refuses the call.
    pub(super) fn cloud_policy(
        &self,
        config: &GatewayConfig,
        model: &str,
    ) -> Result<CloudEscalationPolicy, Refusal> {
        let configured = load_config_value(self.home())
            .and_then(|value| resolve_effective_policy(value.as_ref(), Err(VarError::NotPresent)))
            .map_err(|(_, error)| {
                let text =
                    format!("{error}, so nothing was sent. Correct the file, then try again.");
                ("policy_unreadable", text)
            })?;
        let policy = CloudEscalationPolicy::effective(configured);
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
}
