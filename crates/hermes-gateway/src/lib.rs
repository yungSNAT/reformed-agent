//! # hermes-gateway
//!
//! Message gateway and platform adapters for the Hermes Agent system.
//!
//! This crate implements the message gateway system (Requirement 7), providing:
//! - A unified `Gateway` orchestrator for all platform adapters
//! - Session management with configurable reset policies
//! - Streaming output management for progressive message updates
//! - Media caching for images, audio, and documents
//! - DM pairing mechanism for unauthorized user handling
//! - Platform-specific adapters behind feature flags

pub mod adapter;
pub mod agent_cache;
pub mod background;
pub mod channel_directory;
pub mod chat_mute;
pub mod commands;
pub mod delivery;
pub mod dm;
pub mod format;
pub mod gateway;
pub mod hooks;
pub mod markdown_split;
pub mod media;
pub mod mirror;
pub mod pairing;
pub mod platforms;
pub mod relay;
pub mod reply_recovery;
pub mod session;
pub mod session_control;
pub mod sticker_cache;
pub mod stream;
pub mod tool_backends;
pub mod voice;
pub mod voice_mixer;

#[cfg(test)]
#[allow(
    dead_code,
    reason = "adapter suites that use it sit behind platform features"
)]
mod conformance;

// Re-export core types from hermes-core
pub use hermes_core::errors::GatewayError;
pub use hermes_core::traits::{ParseMode, PlatformAdapter};
pub use hermes_core::types::Message;

// Re-export gateway orchestrator and runtime context
pub use gateway::{Gateway, GatewayRuntimeContext, SessionRewindHandler, SessionRewindRequest};

// Re-export gateway cache/session-control contracts
pub use agent_cache::{
    agent_config_signature, extract_cache_busting_config, AgentConfigSignatureInput,
    GatewayAgentCache,
};
pub use session_control::{
    build_session_key, ActiveSessionControl, AgentActivitySummary, BusyInputMode,
    BusyMessageDecision, BusySessionCoordinator, MessageEvent, MessageType, ProcessingOutcome,
    SessionSource,
};

// Re-export session management
pub use session::{Session, SessionManager};

// Re-export stream management
pub use stream::{StreamHandle, StreamManager};

// Re-export media caching
pub use media::MediaCache;

// Re-export DM management
pub use channel_directory::{ChannelDirectory, ChannelEntry};
pub use delivery::{
    parse_target, parse_target_with_origin, DeadTargetRegistry, DeliveryItem, DeliveryOrigin,
    DeliveryQueue, DeliveryRouter, DeliveryTarget,
};
pub use dm::{DmDecision, DmManager};
pub use mirror::MirrorManager;
pub use pairing::{PairingManager, PairingState};
pub use relay::{
    relay_client_credentials_form, relay_close_disposition, relay_dual_write_scope_id,
    relay_fetch_client_credentials_identity_token, relay_going_idle_frame,
    relay_identity_provider_config_from_sources, relay_identity_token_mode,
    relay_inbound_ack_frame, relay_passthrough_forward_from_frame, relay_platform_state_for_close,
    relay_policy_url, relay_relevance_policy, relay_scope_id_from_source,
    relay_wake_url_from_sources, RelayCloseDisposition, RelayIdentityProviderConfig,
    RelayIdentityTokenError, RelayIdentityTokenMode, RelayPassthroughForward, RelayRelevancePolicy,
    RELAY_UNAUTHORIZED_CLOSE_CODE,
};
pub use sticker_cache::{StickerCache, StickerMeta};

// Re-export adapter base
pub use adapter::BasePlatformAdapter;

// Re-export platform adapters behind feature flags

#[cfg(feature = "telegram")]
pub use platforms::telegram::TelegramAdapter;

#[cfg(feature = "discord")]
pub use platforms::discord::DiscordAdapter;

#[cfg(feature = "slack")]
pub use platforms::slack::SlackAdapter;

#[cfg(feature = "whatsapp")]
pub use platforms::whatsapp::WhatsAppAdapter;

#[cfg(feature = "signal")]
pub use platforms::signal::SignalAdapter;

#[cfg(feature = "matrix")]
pub use platforms::matrix::MatrixAdapter;

#[cfg(feature = "mattermost")]
pub use platforms::mattermost::MattermostAdapter;

#[cfg(feature = "dingtalk")]
pub use platforms::dingtalk::DingTalkAdapter;

#[cfg(feature = "feishu")]
pub use platforms::feishu::FeishuAdapter;

#[cfg(feature = "wecom")]
pub use platforms::wecom::WeComAdapter;

#[cfg(feature = "wecom-callback")]
pub use platforms::wecom_callback::WeComCallbackAdapter;

#[cfg(feature = "weixin")]
pub use platforms::weixin::WeChatAdapter;

#[cfg(feature = "qqbot")]
pub use platforms::qqbot::QqBotAdapter;

#[cfg(feature = "bluebubbles")]
pub use platforms::bluebubbles::BlueBubblesAdapter;

#[cfg(feature = "email")]
pub use platforms::email::EmailAdapter;

#[cfg(feature = "sms")]
pub use platforms::sms::SmsAdapter;

#[cfg(feature = "homeassistant")]
pub use platforms::homeassistant::HomeAssistantAdapter;

#[cfg(feature = "ntfy")]
pub use platforms::ntfy::NtfyAdapter;

#[cfg(feature = "api-server")]
pub use platforms::api_server::ApiServerAdapter;

#[cfg(feature = "webhook")]
pub use platforms::webhook::WebhookAdapter;

#[cfg(test)]
pub(crate) mod test_child {
    use std::io::Read;
    use std::process::{Command, Output, Stdio};
    use std::time::{Duration, Instant};

    const CHILD_TIMEOUT: Duration = Duration::from_secs(15);

    pub(crate) fn run_command_bounded(command: &mut Command, label: &str) -> Output {
        try_run_command_bounded(command, label, CHILD_TIMEOUT).unwrap_or_else(|e| panic!("{e}"))
    }

    fn try_run_command_bounded(
        command: &mut Command,
        label: &str,
        timeout: Duration,
    ) -> Result<Output, String> {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {label}: {e}"));

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdout_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });
        let stderr_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child
                .try_wait()
                .unwrap_or_else(|e| panic!("wait for {label}: {e}"))
            {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(25));
        };

        let stdout = stdout_thread.join().unwrap_or_default();
        let stderr = stderr_thread.join().unwrap_or_default();
        let Some(status) = status else {
            return Err(format!(
                "{label} timed out after {}ms\nstdout:\n{}\nstderr:\n{}",
                timeout.as_millis(),
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr),
            ));
        };
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    pub(crate) fn run_isolated_in_module(module: &str, test: &str) -> bool {
        if std::env::var_os("HERMES_COVERAGE_GEN_ISOLATED").is_some() {
            return false;
        }
        let path = format!("{module}::{test}");
        let name = path
            .split_once("::")
            .map_or(path.as_str(), |(_, rest)| rest);
        let mut command = Command::new(std::env::current_exe().expect("test binary")); // nosemgrep: rust.lang.security.current-exe.current-exe
        command
            .args([name, "--exact", "--test-threads=1", "--nocapture"])
            .env("HERMES_COVERAGE_GEN_ISOLATED", "1");
        let out = run_command_bounded(&mut command, name);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated test {name} failed:\n{stdout}\n{stderr}"
        );
        true
    }

    #[test]
    fn try_run_command_bounded_kills_hung_child() {
        #[cfg(windows)]
        let mut command = {
            let mut cmd = Command::new("ping");
            cmd.args(["-n", "6", "127.0.0.1"]);
            cmd
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut cmd = Command::new("sleep");
            cmd.arg("5");
            cmd
        };
        let err = try_run_command_bounded(&mut command, "hung-child", Duration::from_millis(50))
            .unwrap_err();
        assert!(err.contains("hung-child timed out after"), "{err}");
    }
}
