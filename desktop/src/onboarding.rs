//! Non-blocking onboarding state detection and dismissal.
//!
//! Onboarding is always exposed as a non-blocking inline banner/drawer (`blocking: false`) so
//! navigation, About, Gateway settings, and saved sessions remain clickable on empty profiles.

use std::fs;
use std::io;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

const CONFIG_FILE_NAME: &str = "config.yaml";
const MAX_CONFIG_SCAN_BYTES: u64 = 1024 * 1024;
const PROVIDER_KEYS: &[&str] = &["model:", "llm_providers:", "provider:", "base_url:"];

/// Non-blocking onboarding status snapshot returned over Tauri IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardingStatus {
    pub needs_setup: bool,
    pub dismissed: bool,
    pub visible: bool,
    pub blocking: bool,
    pub provider_configured: bool,
    pub config_present: bool,
    pub reason: String,
}

impl OnboardingStatus {
    fn build(
        needs_setup: bool,
        dismissed: bool,
        provider_configured: bool,
        config_present: bool,
        reason: String,
    ) -> Self {
        Self {
            needs_setup,
            dismissed,
            visible: needs_setup && !dismissed,
            blocking: false,
            provider_configured,
            config_present,
            reason,
        }
    }

    /// Returns a copy marked dismissed while keeping `blocking` strictly `false`.
    #[must_use]
    pub fn dismiss(&self) -> Self {
        Self::build(
            self.needs_setup,
            true,
            self.provider_configured,
            self.config_present,
            self.reason.clone(),
        )
    }

    /// Updates onboarding state from an authoritative live gateway `setup.status` response.
    #[must_use]
    pub fn with_gateway_setup(&self, ready: bool, reason: &str, provider_configured: bool) -> Self {
        let needs_setup = !ready;
        let normalized_reason = if reason.trim().is_empty() {
            if ready { "ready" } else { "no_model" }
        } else {
            reason.trim()
        };
        Self::build(
            needs_setup,
            self.dismissed && needs_setup,
            provider_configured,
            self.config_present || ready,
            normalized_reason.to_owned(),
        )
    }
}

/// Detects initial non-blocking onboarding status from `<home>/config.yaml`.
#[must_use]
pub fn detect_local_onboarding(home: Option<&Path>) -> OnboardingStatus {
    let Some(dir) = home else {
        return OnboardingStatus::build(true, false, false, false, "no_config".to_owned());
    };
    match read_config_yaml(&dir.join(CONFIG_FILE_NAME)) {
        ConfigRead::Missing => {
            OnboardingStatus::build(true, false, false, false, "no_config".to_owned())
        }
        ConfigRead::Unreadable => {
            OnboardingStatus::build(true, false, false, false, "config_unreadable".to_owned())
        }
        ConfigRead::Loaded(contents) if has_configured_provider_lines(&contents) => {
            OnboardingStatus::build(false, false, true, true, "ready".to_owned())
        }
        ConfigRead::Loaded(_) => {
            OnboardingStatus::build(true, false, false, true, "no_model".to_owned())
        }
    }
}

enum ConfigRead {
    Missing,
    Unreadable,
    Loaded(String),
}

fn read_config_yaml(path: &Path) -> ConfigRead {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return ConfigRead::Missing,
        Err(_) => return ConfigRead::Unreadable,
    };
    if !meta.is_file() || meta.len() > MAX_CONFIG_SCAN_BYTES {
        return ConfigRead::Unreadable;
    }
    match fs::read_to_string(path) {
        Ok(contents) => ConfigRead::Loaded(contents),
        Err(_) => ConfigRead::Unreadable,
    }
}

fn has_configured_provider_lines(yaml: &str) -> bool {
    yaml.lines().any(|line| {
        let trimmed = line.trim();
        !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && PROVIDER_KEYS.iter().any(|key| trimmed.starts_with(key))
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::CONFIG_FILE_NAME;
    use super::detect_local_onboarding;

    #[test]
    fn detects_missing_empty_configured_and_unreadable_config_files() {
        let no_home = detect_local_onboarding(None);
        assert!(no_home.needs_setup);
        assert!(no_home.visible);
        assert!(!no_home.blocking);
        assert_eq!(no_home.reason, "no_config");

        let temp = TempDir::new().expect("tempdir");
        let empty_home = detect_local_onboarding(Some(temp.path()));
        assert!(empty_home.needs_setup);
        assert!(!empty_home.config_present);
        assert!(!empty_home.blocking);

        let cfg_path = temp.path().join(CONFIG_FILE_NAME);
        fs::write(&cfg_path, "# comment only\n\n").expect("write comment config");
        let no_model = detect_local_onboarding(Some(temp.path()));
        assert!(no_model.needs_setup);
        assert!(no_model.config_present);
        assert_eq!(no_model.reason, "no_model");

        fs::write(&cfg_path, "model:\n  default: demo-model\n").expect("write configured yaml");
        let ready = detect_local_onboarding(Some(temp.path()));
        assert!(!ready.needs_setup);
        assert!(!ready.visible);
        assert!(ready.provider_configured);
        assert!(ready.config_present);
        assert!(!ready.blocking);
        assert_eq!(ready.reason, "ready");
    }

    #[test]
    fn handles_invalid_config_entries_dismissal_and_gateway_updates() {
        let temp = TempDir::new().expect("tempdir");
        let dir_cfg = temp.path().join(CONFIG_FILE_NAME);
        fs::create_dir(&dir_cfg).expect("create dir obstacle");
        let unreadable_dir = detect_local_onboarding(Some(temp.path()));
        assert_eq!(unreadable_dir.reason, "config_unreadable");
        assert!(!unreadable_dir.blocking);

        fs::remove_dir(&dir_cfg).expect("remove dir obstacle");
        fs::write(&dir_cfg, [0xff_u8; 8]).expect("write invalid utf8");
        let bad_utf8 = detect_local_onboarding(Some(temp.path()));
        assert_eq!(bad_utf8.reason, "config_unreadable");

        let bad_path = detect_local_onboarding(Some(std::path::Path::new("bad\0home")));
        assert_eq!(bad_path.reason, "config_unreadable");

        let dismissed = bad_utf8.dismiss();
        assert!(dismissed.dismissed);
        assert!(!dismissed.visible);
        assert!(!dismissed.blocking);

        let still_unready = dismissed.with_gateway_setup(false, "no_key", false);
        assert!(still_unready.needs_setup);
        assert!(still_unready.dismissed);
        assert!(!still_unready.visible);
        assert_eq!(still_unready.reason, "no_key");

        let fallback_unready = bad_utf8.with_gateway_setup(false, "  ", false);
        assert_eq!(fallback_unready.reason, "no_model");

        let now_ready = dismissed.with_gateway_setup(true, "", true);
        assert!(!now_ready.needs_setup);
        assert!(!now_ready.visible);
        assert!(now_ready.provider_configured);
        assert_eq!(now_ready.reason, "ready");
    }
}
