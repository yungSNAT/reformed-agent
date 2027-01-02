// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Backend manager – orchestrates the active terminal backend.

use std::sync::Arc;

use async_trait::async_trait;
use hermes_config::{TerminalBackendType, TerminalConfig};
use hermes_core::{AgentError, CommandOutput, TerminalBackend};

use crate::local::LocalBackend;

#[cfg(feature = "docker")]
use crate::docker::DockerBackend;

#[cfg(feature = "ssh")]
use crate::ssh::SshBackend;

#[cfg(feature = "daytona")]
use crate::daytona::DaytonaBackend;

#[cfg(feature = "modal")]
use hermes_config::managed_gateway::{
    has_direct_modal_credentials, resolve_managed_tool_gateway, resolve_modal_backend_state,
    ModalMode, ResolveOptions, SelectedBackend,
};

#[cfg(feature = "modal")]
use crate::managed_modal::ManagedModalBackend;

#[cfg(feature = "modal")]
use crate::modal::ModalBackend;

#[cfg(feature = "singularity")]
use crate::singularity::SingularityBackend;

/// Stands in for a configured backend this build lacks. Every operation
/// fails: the user chose that backend for isolation, so running on the host
/// instead would remove it.
struct UnavailableBackend {
    reason: String,
}

impl UnavailableBackend {
    fn new(backend: TerminalBackendType) -> Self {
        let name = match backend {
            TerminalBackendType::Local => "local",
            TerminalBackendType::Docker => "docker",
            TerminalBackendType::Ssh => "ssh",
            TerminalBackendType::Daytona => "daytona",
            TerminalBackendType::Modal => "modal",
            TerminalBackendType::Singularity => "singularity",
        };
        Self {
            reason: format!(
                "terminal.backend is `{name}`, but this build does not include that backend \
                 (Cargo feature `{name}` of hermes-environments), so commands and file \
                 operations are refused rather than run on this machine. Set terminal.backend \
                 to `local` or use a build with the feature."
            ),
        }
    }

    #[cfg(feature = "modal")]
    fn with_reason(reason: String) -> Self {
        Self { reason }
    }

    fn refuse<T>(&self) -> Result<T, AgentError> {
        Err(AgentError::Config(self.reason.clone()))
    }
}

#[async_trait]
impl TerminalBackend for UnavailableBackend {
    async fn execute_command(
        &self,
        _command: &str,
        _timeout: Option<u64>,
        _workdir: Option<&str>,
        _background: bool,
        _pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        self.refuse()
    }

    async fn read_file(
        &self,
        _path: &str,
        _offset: Option<u64>,
        _limit: Option<u64>,
    ) -> Result<String, AgentError> {
        self.refuse()
    }

    async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
        self.refuse()
    }

    async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
        self.refuse()
    }
}

/// Manages the active terminal backend and provides a unified interface
/// for command execution and file operations regardless of backend type.
pub struct BackendManager {
    current_backend: Arc<dyn TerminalBackend>,
    active_backend_type: TerminalBackendType,
    config: TerminalConfig,
}

impl BackendManager {
    /// Create a new `BackendManager` with the given configuration.
    ///
    /// The initial backend is selected based on `config.backend`.
    /// If the selected backend type is not compiled in, every operation fails
    /// with a reason naming its Cargo feature; nothing runs on the host instead.
    pub fn new(config: TerminalConfig) -> Self {
        let (backend, active_backend_type) = Self::create_backend(&config);
        Self {
            current_backend: backend,
            active_backend_type,
            config,
        }
    }

    /// Create the appropriate backend based on configuration.
    fn create_backend(config: &TerminalConfig) -> (Arc<dyn TerminalBackend>, TerminalBackendType) {
        match config.backend {
            TerminalBackendType::Local => (
                Arc::new(LocalBackend::from_terminal_config(config)),
                TerminalBackendType::Local,
            ),
            #[cfg(feature = "docker")]
            TerminalBackendType::Docker => (
                Arc::new(DockerBackend::new(
                    config.docker_container_id.clone(),
                    config.docker_image.clone(),
                    config.docker_mount_cwd_to_workspace,
                    config.docker_run_as_host_user,
                    config.container_cpu,
                    config.container_memory,
                    config.container_disk,
                    config.container_persistent,
                    config.docker_env.clone(),
                    config.docker_forward_env.clone(),
                    config.docker_volumes.clone(),
                    config.timeout,
                    config.max_output_size,
                )),
                TerminalBackendType::Docker,
            ),
            #[cfg(feature = "ssh")]
            TerminalBackendType::Ssh => (
                Arc::new(SshBackend::new(
                    config
                        .ssh_host
                        .clone()
                        .unwrap_or_else(|| "localhost".to_string()),
                    config.ssh_port.unwrap_or(22),
                    config.ssh_user.clone(),
                    config.ssh_key_path.clone(),
                    config.timeout,
                    config.max_output_size,
                )),
                TerminalBackendType::Ssh,
            ),
            #[cfg(feature = "daytona")]
            TerminalBackendType::Daytona => (
                Arc::new(DaytonaBackend::new(
                    None,
                    None,
                    None,
                    config.timeout,
                    config.max_output_size,
                )),
                TerminalBackendType::Daytona,
            ),
            #[cfg(feature = "modal")]
            TerminalBackendType::Modal => (
                Self::create_modal_backend(config),
                TerminalBackendType::Modal,
            ),
            #[cfg(feature = "singularity")]
            TerminalBackendType::Singularity => (
                Arc::new(
                    SingularityBackend::new(None, None, config.timeout, config.max_output_size)
                        .with_env_passthrough(config.env_passthrough.clone()),
                ),
                TerminalBackendType::Singularity,
            ),
            #[allow(unreachable_patterns)]
            missing => {
                let backend = UnavailableBackend::new(missing);
                tracing::error!("{}", backend.reason);
                (Arc::new(backend), missing)
            }
        }
    }

    /// Create the appropriate Modal backend based on `modal_mode` and gateway readiness.
    #[cfg(feature = "modal")]
    fn create_modal_backend(config: &TerminalConfig) -> Arc<dyn TerminalBackend> {
        let modal_mode = effective_modal_mode(config);
        let has_direct = has_direct_modal_credentials();
        let managed_cfg = resolve_managed_tool_gateway("modal", ResolveOptions::default());
        let state =
            resolve_modal_backend_state(modal_mode.as_deref(), has_direct, managed_cfg.is_some());
        match (state.selected_backend, managed_cfg) {
            (Some(SelectedBackend::Managed), Some(cfg)) => Arc::new(
                ManagedModalBackend::from_managed(&cfg)
                    .with_timeout(config.timeout)
                    .with_max_output_size(config.max_output_size),
            ),
            _ if state.mode == ModalMode::Managed => {
                let reason = managed_modal_unavailable_reason(state.managed_mode_blocked);
                tracing::error!("{reason}");
                Arc::new(UnavailableBackend::with_reason(reason))
            }
            _ => Arc::new(ModalBackend::new(
                None,
                None,
                config.timeout,
                config.max_output_size,
            )),
        }
    }

    /// Clone the currently selected backend.
    pub fn terminal_backend(&self) -> Arc<dyn TerminalBackend> {
        self.current_backend.clone()
    }

    /// Execute a command through the active backend.
    pub async fn execute_command(
        &self,
        command: &str,
        timeout: Option<u64>,
        workdir: Option<&str>,
        background: bool,
        pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        self.current_backend
            .execute_command(command, timeout, workdir, background, pty)
            .await
    }

    /// Read a file through the active backend.
    pub async fn read_file(
        &self,
        path: &str,
        offset: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, AgentError> {
        self.current_backend.read_file(path, offset, limit).await
    }

    /// Write a file through the active backend.
    pub async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError> {
        self.current_backend.write_file(path, content).await
    }

    /// Check if a file exists through the active backend.
    pub async fn file_exists(&self, path: &str) -> Result<bool, AgentError> {
        self.current_backend.file_exists(path).await
    }

    /// Switch to a different backend type at runtime.
    ///
    /// Creates a new backend of the specified type and replaces the active one.
    /// If the feature for the requested backend is not compiled in, returns an error.
    pub fn switch_backend(&mut self, backend_type: TerminalBackendType) -> Result<(), AgentError> {
        // Validate that the backend type is available
        match backend_type {
            TerminalBackendType::Local => {}
            #[cfg(feature = "docker")]
            TerminalBackendType::Docker => {}
            #[cfg(feature = "ssh")]
            TerminalBackendType::Ssh => {}
            #[cfg(feature = "daytona")]
            TerminalBackendType::Daytona => {}
            #[cfg(feature = "modal")]
            TerminalBackendType::Modal => {}
            #[cfg(feature = "singularity")]
            TerminalBackendType::Singularity => {}
            #[allow(unreachable_patterns)]
            _ => {
                return Err(AgentError::Config(format!(
                    "Backend type {:?} is not available (feature not enabled at compile time)",
                    backend_type
                )));
            }
        }

        self.config.backend = backend_type;
        let (backend, active_backend_type) = Self::create_backend(&self.config);
        self.current_backend = backend;
        self.active_backend_type = active_backend_type;
        Ok(())
    }

    /// Get a reference to the current configuration.
    pub fn config(&self) -> &TerminalConfig {
        &self.config
    }

    /// Get the current backend type.
    pub fn backend_type(&self) -> TerminalBackendType {
        self.active_backend_type
    }

    /// Get the configured backend type from the provided config.
    pub fn configured_backend_type(&self) -> TerminalBackendType {
        self.config.backend
    }
}

#[cfg(feature = "modal")]
fn effective_modal_mode(config: &TerminalConfig) -> Option<String> {
    config
        .modal_mode
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("TERMINAL_MODAL_MODE")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
}

#[cfg(feature = "modal")]
fn managed_modal_unavailable_reason(managed_mode_blocked: bool) -> String {
    if managed_mode_blocked {
        "Modal backend selected with modal_mode=managed, but Nous Tool Gateway access is not \
         currently enabled (set HERMES_ENABLE_NOUS_MANAGED_TOOLS=1) and direct fallback is \
         disabled in managed mode."
            .into()
    } else {
        "Modal backend selected with modal_mode=managed, but the managed tool gateway is \
         unavailable (set TOOL_GATEWAY_USER_TOKEN or sign in with Nous OAuth) and direct \
         fallback is disabled in managed mode."
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_config::TerminalConfig;

    #[test]
    fn local_backend_selected_from_default_config() {
        let manager = BackendManager::new(TerminalConfig::default());
        assert_eq!(manager.backend_type(), TerminalBackendType::Local);
        assert_eq!(
            manager.configured_backend_type(),
            TerminalBackendType::Local
        );
        for (backend, name) in [
            (TerminalBackendType::Local, "local"),
            (TerminalBackendType::Docker, "docker"),
        ] {
            assert!(UnavailableBackend::new(backend)
                .reason
                .contains(&format!("`{name}`")));
        }
    }

    /// Backends this build lacks, with their Cargo feature names.
    fn missing_backends() -> Vec<(TerminalBackendType, &'static str)> {
        [
            (
                TerminalBackendType::Docker,
                "docker",
                cfg!(feature = "docker"),
            ),
            (TerminalBackendType::Ssh, "ssh", cfg!(feature = "ssh")),
            (
                TerminalBackendType::Daytona,
                "daytona",
                cfg!(feature = "daytona"),
            ),
            (TerminalBackendType::Modal, "modal", cfg!(feature = "modal")),
            (
                TerminalBackendType::Singularity,
                "singularity",
                cfg!(feature = "singularity"),
            ),
        ]
        .into_iter()
        .filter(|(_, _, built)| !built)
        .map(|(backend, feature, _)| (backend, feature))
        .collect()
    }

    #[test]
    fn switching_backends_keeps_the_previous_backend_on_rejection() {
        let mut manager = BackendManager::new(TerminalConfig {
            timeout: 42,
            ..TerminalConfig::default()
        });
        let local = manager.terminal_backend();
        for (backend, feature) in missing_backends() {
            let error = manager.switch_backend(backend).unwrap_err();
            assert!(error.to_string().contains("feature not enabled"));
            assert_eq!(
                manager.configured_backend_type(),
                TerminalBackendType::Local,
                "{feature}"
            );
            assert!(
                Arc::ptr_eq(&manager.terminal_backend(), &local),
                "{feature}"
            );
        }

        for backend in [
            #[cfg(feature = "docker")]
            TerminalBackendType::Docker,
            #[cfg(feature = "ssh")]
            TerminalBackendType::Ssh,
            #[cfg(feature = "singularity")]
            TerminalBackendType::Singularity,
        ]
        .into_iter()
        .chain([TerminalBackendType::Local])
        {
            let previous = manager.terminal_backend();
            manager.switch_backend(backend).unwrap();
            assert_eq!(manager.backend_type(), backend);
            assert_eq!(manager.configured_backend_type(), backend);
            assert_eq!(manager.config().timeout, 42);
            assert!(!Arc::ptr_eq(&manager.terminal_backend(), &previous));
        }
    }

    /// A configured backend the build lacks must refuse every operation,
    /// never run it on the host: the user chose that backend for isolation.
    #[tokio::test]
    async fn a_configured_backend_this_build_lacks_refuses_to_run_on_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran-on-host");
        let file = dir.path().join("host-file.txt");
        std::fs::write(&file, "host secret").unwrap();
        // With every feature on (`--all-features`) nothing is missing and the
        // loop checks nothing; the workspace build always lacks some.
        for (backend, feature) in missing_backends() {
            let manager = BackendManager::new(TerminalConfig {
                backend,
                ..TerminalConfig::default()
            });
            let command = format!("echo ran > \"{}\"", marker.display());
            let err = manager
                .execute_command(&command, Some(20), None, false, false)
                .await
                .expect_err("a missing backend must not run commands");
            let text = err.to_string();
            assert!(
                text.contains(&format!("`{feature}`")) && text.contains("terminal.backend"),
                "{text}"
            );
            assert!(!marker.exists(), "{feature}: the command ran on the host");

            let path = file.to_str().unwrap();
            assert!(manager.read_file(path, None, None).await.is_err());
            assert!(manager.file_exists(path).await.is_err());
            assert!(manager.write_file(path, "overwritten").await.is_err());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "host secret");

            assert_eq!(manager.configured_backend_type(), backend);
            assert_eq!(manager.backend_type(), backend, "not reported as local");
        }
    }

    #[cfg(feature = "modal")]
    struct ModalEnvGuard {
        saved: Vec<(&'static str, Option<String>)>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    #[cfg(feature = "modal")]
    impl ModalEnvGuard {
        fn new() -> Self {
            let lock = hermes_config::managed_gateway::test_lock::lock();
            let keys = [
                "TERMINAL_MODAL_MODE",
                "HERMES_ENABLE_NOUS_MANAGED_TOOLS",
                "TOOL_GATEWAY_USER_TOKEN",
                "MODAL_TOKEN_ID",
                "MODAL_TOKEN_SECRET",
                "MODAL_API_TOKEN",
                "HOME",
                "USERPROFILE",
                "HERMES_HOME",
                "HERMES_AUTH_FILE",
            ];
            let saved = keys.iter().map(|k| (*k, std::env::var(k).ok())).collect();
            for k in keys {
                std::env::remove_var(k);
            }
            Self { saved, _lock: lock }
        }
    }

    #[cfg(feature = "modal")]
    impl Drop for ModalEnvGuard {
        fn drop(&mut self) {
            for (k, v) in &self.saved {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    #[cfg(feature = "modal")]
    async fn modal_exec_err(modal_mode: Option<&str>) -> AgentError {
        let manager = BackendManager::new(TerminalConfig {
            backend: TerminalBackendType::Modal,
            modal_mode: modal_mode.map(str::to_string),
            ..TerminalConfig::default()
        });
        assert_eq!(manager.backend_type(), TerminalBackendType::Modal);
        manager
            .execute_command("echo hi", Some(1), None, false, false)
            .await
            .unwrap_err()
    }

    #[cfg(feature = "modal")]
    #[tokio::test]
    async fn modal_managed_mode_selects_managed_backend_and_refuses_silent_direct_fallback() {
        let _env = ModalEnvGuard::new();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", tmp.path());
        std::env::set_var("USERPROFILE", tmp.path());
        std::env::set_var("HERMES_HOME", tmp.path());
        std::env::set_var("MODAL_API_TOKEN", "invalid\ntoken");
        std::env::set_var("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1");
        std::env::set_var("TOOL_GATEWAY_USER_TOKEN", "nous-test-token");

        let err = modal_exec_err(Some("managed")).await;
        assert!(err.to_string().contains("No workspace active"), "{err}");

        std::env::set_var("TERMINAL_MODAL_MODE", "managed");
        let err = modal_exec_err(Some("   ")).await;
        assert!(err.to_string().contains("No workspace active"), "{err}");

        std::env::remove_var("TOOL_GATEWAY_USER_TOKEN");
        std::env::set_var("MODAL_TOKEN_ID", "id");
        std::env::set_var("MODAL_TOKEN_SECRET", "sec");
        let unavail = modal_exec_err(Some("managed")).await;
        assert!(
            matches!(unavail, AgentError::Config(_))
                && unavail.to_string().contains("managed tool gateway"),
            "{unavail}"
        );

        std::env::remove_var("HERMES_ENABLE_NOUS_MANAGED_TOOLS");
        let blocked = modal_exec_err(Some("managed")).await;
        assert!(
            matches!(blocked, AgentError::Config(_))
                && blocked
                    .to_string()
                    .contains("HERMES_ENABLE_NOUS_MANAGED_TOOLS"),
            "{blocked}"
        );
    }

    #[cfg(feature = "modal")]
    #[tokio::test]
    async fn modal_auto_direct_and_unknown_modes_follow_selection_rules() {
        let _env = ModalEnvGuard::new();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", tmp.path());
        std::env::set_var("USERPROFILE", tmp.path());
        std::env::set_var("HERMES_HOME", tmp.path());
        std::env::set_var("MODAL_API_TOKEN", "invalid\ntoken");
        std::env::set_var("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1");
        std::env::set_var("TOOL_GATEWAY_USER_TOKEN", "nous-test-token");
        std::env::set_var("TERMINAL_MODAL_MODE", "managed");

        // Explicit config direct overrides TERMINAL_MODAL_MODE=managed.
        let direct = modal_exec_err(Some("direct")).await;
        assert!(direct.to_string().contains("Modal API request"), "{direct}");

        // Auto and coerced unknown/empty modes route to managed when ready.
        std::env::remove_var("TERMINAL_MODAL_MODE");
        for mode in [Some("auto"), Some("bogus"), Some(""), None] {
            let err = modal_exec_err(mode).await;
            assert!(
                err.to_string().contains("No workspace active"),
                "{mode:?}: {err}"
            );
        }

        // Auto prefers direct when direct creds exist and managed gateway is off.
        std::env::remove_var("HERMES_ENABLE_NOUS_MANAGED_TOOLS");
        std::env::set_var("MODAL_TOKEN_ID", "id");
        std::env::set_var("MODAL_TOKEN_SECRET", "sec");
        let auto_direct = modal_exec_err(Some("auto")).await;
        assert!(
            auto_direct.to_string().contains("Modal API request"),
            "{auto_direct}"
        );
    }

    #[cfg(feature = "modal")]
    #[test]
    fn effective_modal_mode_prefers_config_and_trims_blank_values() {
        let _env = ModalEnvGuard::new();
        let cfg = |mode: Option<&str>| TerminalConfig {
            modal_mode: mode.map(str::to_string),
            ..TerminalConfig::default()
        };
        assert_eq!(effective_modal_mode(&cfg(None)), None);
        std::env::set_var("TERMINAL_MODAL_MODE", "   ");
        assert_eq!(effective_modal_mode(&cfg(None)), None);
        std::env::set_var("TERMINAL_MODAL_MODE", " direct ");
        assert_eq!(
            effective_modal_mode(&cfg(Some("  "))),
            Some("direct".to_string())
        );
        assert_eq!(
            effective_modal_mode(&cfg(Some(" managed "))),
            Some("managed".to_string())
        );
    }
}
