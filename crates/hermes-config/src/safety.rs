//! The profile's cloud rule, `safety.cloud_escalation`: whether a model call may leave this
//! computer.

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
