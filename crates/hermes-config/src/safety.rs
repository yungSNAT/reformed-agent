// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The profile's cloud rule, `safety.cloud_escalation`: whether a model call may leave this
//! computer.

use std::env::VarError;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The environment's own limit, which no settings file can lift.
pub const CLOUD_ESCALATION_ENV: &str = "HERMES_CLOUD_ESCALATION";

/// Whether a call may leave this computer now, by the environment and the settings files of this
/// process's profile. It reads them afresh, so ask right before each call.
///
/// # Errors
///
/// Fails when the rule, or a settings file that may hold it, cannot be read. The cloud is forbidden
/// then.
pub fn cloud_allowed() -> Result<bool, String> {
    if !env_rule_allows_cloud(std::env::var(CLOUD_ESCALATION_ENV)) {
        return Ok(false);
    }
    crate::files_allow_cloud(&crate::hermes_home())
}

/// Whether `rule`, a reading of [`CLOUD_ESCALATION_ENV`], allows the cloud. A missing or empty one
/// does; a word that is not known, or not Unicode, does not.
pub fn env_rule_allows_cloud(rule: Result<String, VarError>) -> bool {
    match rule {
        Ok(word) => matches!(word.trim().to_ascii_lowercase().as_str(), "" | "allow"),
        Err(err) => err == VarError::NotPresent,
    }
}

/// Whether Ollama reads `model` as one of its cloud's: the tag is `cloud` or ends in `-cloud`.
pub fn is_ollama_cloud_model(model: &str) -> bool {
    model.rsplit_once(':').is_some_and(|(_, tag)| {
        let tag = tag.trim().to_ascii_lowercase();
        tag == "cloud" || (tag.ends_with("-cloud") && !tag.contains('/'))
    })
}

/// The `safety` section as written, so that saving the settings keeps it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SafetyConfig {
    section: Value,
    /// What the settings files say together, once read ([`Self::hold`]).
    #[serde(skip)]
    files: Option<Result<bool, String>>,
}

impl SafetyConfig {
    /// Whether the profile lets a model call leave this computer. It does when it has no rule.
    ///
    /// # Errors
    ///
    /// Fails when the rule, or a settings file that may hold it, cannot be read. Make no call then.
    pub fn allows_cloud(&self) -> Result<bool, String> {
        match &self.files {
            Some(rule) => rule.clone(),
            None => section_allows_cloud((!self.is_absent()).then_some(&self.section)),
        }
    }

    pub(crate) fn is_absent(&self) -> bool {
        self.section.is_null()
    }

    /// Takes `files`, what [`files_allow_cloud`](crate::files_allow_cloud) read, as the rule from
    /// now on. A program that runs on after its settings change holds a fresh reading.
    pub fn hold(&mut self, files: Result<bool, String>) {
        self.files = Some(files);
    }
}

/// [`SafetyConfig::allows_cloud`] for the `safety` section of one source.
pub(crate) fn section_allows_cloud(section: Option<&Value>) -> Result<bool, String> {
    let Some(section) = section else {
        return Ok(true);
    };
    let Some(section) = section.as_object() else {
        return Err("invalid safety section: expected a mapping".to_owned());
    };
    let Some(value) = section.get("cloud_escalation") else {
        return Ok(true);
    };
    let word = value.as_str().map(|word| word.trim().to_ascii_lowercase());
    match word.as_deref() {
        Some("allow") => Ok(true),
        // `ask` is reserved, and forbids the cloud until something can ask.
        Some("never" | "ask") => Ok(false),
        _ => Err(format!(
            "invalid safety.cloud_escalation value {value}: expected allow or never"
        )),
    }
}

#[cfg(test)]
#[path = "safety_tests.rs"]
mod tests;
