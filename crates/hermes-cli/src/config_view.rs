//! The settings as `reformed config show` prints them. People paste that output when they ask
//! for help, so text or a number is printed only under a setting known to hold no secret.

use hermes_config::GatewayConfig;
use hermes_core::secret_values::{is_secret_name, MASK};
use serde_json::Value;

use crate::mcp_config::redact_display;

/// The settings that are printed, with everything below them. `*` stands for any one name, and
/// the items of a list share the list's own path.
///
/// Left out because they can hold a secret in no known shape: commands and their arguments,
/// `terminal.docker_env`, proxy, webhook and MCP server addresses, MCP headers and every setting
/// that `GatewayConfig` keeps without knowing its name.
const PRINTED: &[&str] = &[
    "agent",
    "approval",
    "auxiliary.*.base_url",
    "auxiliary.*.download_timeout",
    "auxiliary.*.model",
    "auxiliary.*.provider",
    "auxiliary.*.timeout",
    "budget",
    "context_policy",
    "delegation.base_url",
    "delegation.max_iterations",
    "delegation.max_spawn_depth",
    "delegation.model",
    "delegation.provider",
    "display",
    "fallback_model",
    "fallback_models",
    "harness",
    "home_dir",
    "llm_providers.*.api_key_env",
    "llm_providers.*.api_mode",
    "llm_providers.*.base_url",
    "llm_providers.*.max_tokens",
    "llm_providers.*.model",
    "llm_providers.*.model_context_windows",
    "llm_providers.*.models",
    "llm_providers.*.oauth_client_id",
    "llm_providers.*.oauth_token_url",
    "llm_providers.*.rate_limit",
    "llm_providers.*.request_timeout_seconds",
    "llm_providers.*.temperature",
    "max_turns",
    "mcp_servers.allowed_tools",
    "mcp_servers.denied_tools",
    "mcp_servers.keepalive_interval",
    "mcp_servers.name",
    "mcp_servers.stdio_mode",
    "mcp_tool_mode",
    "model",
    "personality",
    "platform_toolsets",
    "platforms.*.admin_users",
    "platforms.*.allowed_users",
    "platforms.*.home_channel",
    "platforms.*.host",
    "platforms.*.port",
    "platforms.*.unauthorized_dm_behavior",
    "prefill_messages_file",
    "profile",
    "prompt",
    "prompt_caching",
    "quick_commands.*.target",
    "quick_commands.*.timeout",
    "quick_commands.*.timeout_secs",
    "quick_commands.*.type",
    "security.tool_guard.timeout_secs",
    "security.website_blocklist",
    "session",
    "sessions",
    "skills",
    "smart_model_routing",
    "streaming",
    "system_prompt",
    "terminal.backend",
    "terminal.container_cpu",
    "terminal.container_disk",
    "terminal.container_memory",
    "terminal.docker_container_id",
    "terminal.docker_forward_env",
    "terminal.docker_image",
    "terminal.docker_volumes",
    "terminal.env_passthrough",
    "terminal.home_mode",
    "terminal.max_output_size",
    "terminal.modal_mode",
    "terminal.shell_init_files",
    "terminal.ssh_host",
    "terminal.ssh_key_path",
    "terminal.ssh_port",
    "terminal.ssh_user",
    "terminal.timeout",
    "terminal.vercel_runtime",
    "terminal.workdir",
    "tool_output",
    "tools",
    "tools_config.disabled",
    "tools_config.enabled",
    "tools_config.mcp_query_max_bytes",
    "tools_config.mcp_query_max_tools",
    "tts.*.model",
    "tts.*.voice",
    "tts.provider",
    "vertex",
    "web",
];

/// The settings as JSON text with secret and unknown values masked, and whether any was.
pub fn masked_json(config: &GatewayConfig) -> serde_json::Result<(String, bool)> {
    // Read back from text, because converting a 32-bit 0.7 directly gives 0.699999988079071.
    let full: Value = serde_json::from_str(&serde_json::to_string(config)?)?;
    let mut shown = full.clone();
    mask(&mut shown, &[], false);
    Ok((serde_json::to_string_pretty(&shown)?, shown != full))
}

fn mask(value: &mut Value, path: &[&str], printed: bool) {
    match value {
        Value::Object(settings) => {
            for (name, item) in settings {
                let path = [path, &[name.as_str()]].concat();
                let printed = !is_secret_name(name) && (printed || is_printed(&path));
                mask(item, &path, printed);
            }
        }
        Value::Array(items) => {
            for item in items {
                mask(item, path, printed);
            }
        }
        Value::String(text) if printed => *text = redact_display(text),
        Value::String(text) if !text.is_empty() => *text = MASK.to_string(),
        Value::Number(_) if !printed => *value = MASK.into(),
        // An unset value, a switch or a number that may be printed.
        _ => {}
    }
}

fn is_printed(path: &[&str]) -> bool {
    PRINTED.iter().any(|setting| {
        let names: Vec<_> = setting.split('.').collect();
        names.len() == path.len() && names.iter().zip(path).all(|(n, p)| *n == "*" || n == p)
    })
}

#[cfg(test)]
#[path = "config_view_tests.rs"]
mod tests;
