use hermes_config::GatewayConfig;
use serde_json::{json, Value};

use super::{mask, masked_json, PRINTED};

/// A value for every printed setting, and `canary` or 70615243 in every place that can hold a
/// secret.
const EVERY_SETTING: &str = r#"{
  "agent": {"service_tier": "fast"},
  "approval": {"whitelist_commands": ["ls"]},
  "auxiliary": {"vision": {
    "provider": "openai", "model": "gpt-5.5", "base_url": "https://vision.example.invalid/v1",
    "timeout": 120, "download_timeout": 30, "api_key": "canary", "extra_body": {"note": "canary"},
    "future": "canary"
  }},
  "context_policy": {"state_mode": "file_backed"},
  "delegation": {
    "provider": "openai", "model": "gpt-5.5", "base_url": "https://child.example.invalid/v1",
    "max_iterations": 9, "max_spawn_depth": 2, "api_key": "canary"
  },
  "fallback_model": "openai:gpt-5.5",
  "fallback_models": ["openai:gpt-5.5"],
  "gateway": {"profile_routes": [{"chat": "canary"}]},
  "harness": {"profile": "thin"},
  "home_dir": "/srv/survey",
  "llm_providers": {"openai": {
    "api_key": "canary", "api_key_env": "SURVEY_NAME", "api_mode": "chat_completions",
    "args": ["canary"], "base_url": "https://api.example.invalid/v1", "command": "canary",
    "credential_pool": ["canary"], "extra_body": {"list": [70615243, "canary"]},
    "max_tokens": 4096, "model": "gpt-5.5", "model_context_windows": {"gpt-5.5": 128000},
    "models": ["gpt-5.5"], "oauth_client_id": "survey-app",
    "oauth_token_url": "https://sign-in.example.invalid/oauth", "rate_limit": 60,
    "request_timeout_seconds": 30.5, "temperature": 0.7
  }},
  "mcp_servers": [{
    "name": "survey", "command": "canary", "url": "https://mcp.example.invalid/canary",
    "headers": {"X-Survey": "canary"}, "stdio_mode": "standard_stdio",
    "keepalive_interval": 15, "allowed_tools": ["read"], "denied_tools": ["write"]
  }],
  "mcp_tool_mode": "gateway",
  "model": "openai:gpt-5.5",
  "personality": "quiet",
  "platform_toolsets": {"cli": ["hermes-cli"]},
  "platforms": {"telegram": {
    "enabled": true, "token": "canary", "webhook_url": "https://hooks.example.invalid/canary",
    "home_channel": "survey-room", "allowed_users": ["ada"], "admin_users": ["ada"],
    "host": "127.0.0.1", "port": 8090, "future_name": "canary", "future_pin": 70615243,
    "future_group": {"host": "canary"}
  }},
  "prefill_messages_file": "prefill.json",
  "prompt": {"profile": "minimal"},
  "prompt_caching": {"cache_ttl": "1h"},
  "proxy": {"http_proxy": "survey:canary@proxy.example.invalid:3128"},
  "quick_commands": {"tide": {
    "type": "alias", "target": "/status", "command": "canary", "timeout": 5, "timeout_secs": 6
  }},
  "security": {"tool_guard": {"command": "canary", "args": ["canary"], "timeout_secs": 7}},
  "smart_model_routing": {"cheap_model": {"model": "gpt-5.5-mini"}},
  "system_prompt": "Count the birds.",
  "terminal": {
    "home_mode": "real", "workdir": "/srv/survey", "docker_container_id": "survey-box", "docker_image": "alpine",
    "container_cpu": 2, "container_memory": 512, "container_disk": 1024,
    "docker_env": "NOTE=canary", "docker_forward_env": ["LANG"],
    "docker_volumes": ["/srv:/srv"], "vercel_runtime": "node", "modal_mode": "direct",
    "shell_init_files": ["init.sh"], "env_passthrough": ["LANG"], "ssh_host": "box",
    "ssh_port": 22, "ssh_user": "ada", "ssh_key_path": "/srv/id"
  },
  "tools_config": {
    "per_tool": {"tide": {"note": "canary"}}, "mcp_query_max_tools": 5, "mcp_query_max_bytes": 9
  },
  "tts": {"provider": "piper", "piper": {"model": "small", "voice": "ada", "future": "canary"}},
  "vertex": {"project_id": "survey", "region": "global"}
}"#;

fn parsed(config: &GatewayConfig) -> Value {
    serde_json::from_str(&serde_json::to_string(config).unwrap()).unwrap()
}

/// The values at a [`PRINTED`] path.
fn at<'a>(value: &'a Value, path: &[&str]) -> Vec<&'a Value> {
    if let Value::Array(items) = value {
        if !path.is_empty() {
            return items.iter().flat_map(|item| at(item, path)).collect();
        }
    }
    match path {
        [] => vec![value],
        ["*", rest @ ..] => {
            let named = value.as_object().into_iter().flat_map(|map| map.values());
            named.flat_map(|item| at(item, rest)).collect()
        }
        [name, rest @ ..] => value.get(name).map_or_else(Vec::new, |item| at(item, rest)),
    }
}

#[test]
fn only_settings_known_to_hold_no_secret_are_printed() {
    let config: GatewayConfig = serde_json::from_str(EVERY_SETTING).unwrap();
    let full = parsed(&config);
    let (text, masked) = masked_json(&config).unwrap();
    assert!(masked);
    for secret in ["canary", "70615243"] {
        assert!(!text.contains(secret), "{text}");
    }

    let shown: Value = serde_json::from_str(&text).unwrap();
    for setting in PRINTED {
        let path: Vec<_> = setting.split('.').collect();
        let expected = at(&full, &path);
        assert!(!expected.is_empty(), "{setting} is not a setting");
        assert_eq!(at(&shown, &path), expected, "{setting}");
    }

    let telegram = &shown["platforms"]["telegram"];
    assert_eq!(telegram["enabled"], true);
    assert_eq!(telegram["future_pin"], "***");
    assert_eq!(telegram["future_group"], json!({"host": "***"}));
    assert_eq!(
        shown["llm_providers"]["openai"]["extra_body"],
        json!({"list": ["***", "***"]})
    );
    assert_eq!(shown["proxy"]["http_proxy"], "***");
    assert_eq!(shown["mcp_servers"][0]["headers"]["X-Survey"], "***");
}

#[test]
fn a_configuration_with_no_secret_is_printed_unchanged() {
    let config = GatewayConfig::default();
    let (text, masked) = masked_json(&config).unwrap();
    assert!(!masked);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        parsed(&config)
    );
}

#[test]
fn a_printed_setting_still_hides_a_credential_in_it() {
    let address = ["https://ada:", "canary", "@api.example.invalid/v1"].concat();
    let mut value = json!({
        "llm_providers": {"openai": {"base_url": address, "api_key": ""}},
        "web": {"backend": "searxng", "api_key": "canary", "keys": 3},
    });
    mask(&mut value, &[], false);
    assert_eq!(
        value,
        json!({
            "llm_providers": {"openai": {
                "base_url": "https://***@api.example.invalid/v1", "api_key": ""
            }},
            "web": {"backend": "searxng", "api_key": "***", "keys": 3},
        })
    );
}
