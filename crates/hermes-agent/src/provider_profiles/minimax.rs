//! MiniMax rules. MiniMax runs separate global and China services, each with
//! its own keys, so a key must not follow the other service's address.

use std::collections::HashMap;

use hermes_core::providers::canonical_provider_id;
use serde_json::{json, Value};

use super::{clamp_effort, is_minimax_m3, minimax_model_name, remove_key, requested_reasoning};

/// The depths MiniMax's `output_config.effort` takes.
const MESSAGES_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Whether `provider` names MiniMax China, in any spelling.
pub fn is_minimax_china(provider: &str) -> bool {
    canonical_provider_id(provider) == "minimax-cn"
}

/// The saved entry that the MiniMax China name `provider` reads: its own, in
/// any spelling, else the `minimax` entry. A `minimax` entry with an address is
/// left alone, because its key and address belong together. So is any `minimax`
/// entry when the China key has its own variable, which is the key to send.
pub fn minimax_china_entry<'a, C>(
    providers: &'a HashMap<String, C>,
    provider: &str,
    address: impl Fn(&C) -> Option<&str>,
) -> Option<(&'a String, &'a C)> {
    let own_key = std::env::var("MINIMAX_CN_API_KEY").is_ok_and(|key| !key.trim().is_empty());
    china_entry(providers, provider, address, own_key)
}

fn china_entry<'a, C>(
    providers: &'a HashMap<String, C>,
    provider: &str,
    address: impl Fn(&C) -> Option<&str>,
    own_key: bool,
) -> Option<(&'a String, &'a C)> {
    providers
        .iter()
        .filter(|&(name, entry)| {
            is_minimax_china(name)
                || (!own_key
                    && canonical_provider_id(name) == "minimax"
                    && address(entry).is_none_or(|url| url.trim().is_empty()))
        })
        .min_by_key(|&(name, _)| {
            (
                name != provider,
                !is_minimax_china(name),
                name != "minimax",
                name.as_str(),
            )
        })
}

/// Moves the person's reasoning setting into the fields MiniMax documents for
/// its Anthropic format. With no setting, M3 is asked to think, as it does by
/// default on chat completions; the other models always think.
pub(crate) fn apply_minimax_messages_reasoning(
    body: &mut Value,
    model: &str,
    extra_body: Option<&Value>,
) {
    let m3 = is_minimax_m3(model);
    let takes_effort = matches!(
        minimax_model_name(model).as_str(),
        "minimax-m4" | "minimax-m4-highspeed" | "minimax-m3.1-flash"
    );
    if !m3 && !takes_effort {
        return;
    }
    remove_key(body, "reasoning");
    remove_key(body, "reasoning_effort");
    let (enabled, effort) = requested_reasoning(extra_body);
    if enabled.is_none() && effort.is_none() {
        if m3 && body.get("thinking").is_none() {
            body["thinking"] = json!({"type": "adaptive"});
        }
        return;
    }
    let off = enabled == Some(false) || effort.as_deref() == Some("none");
    // Only M3 can stop thinking. The others reject `disabled`, so for them
    // `off` becomes the lowest effort.
    body["thinking"] = json!({"type": if off && m3 { "disabled" } else { "adaptive" }});
    if !takes_effort {
        return;
    }
    let wanted = if off { Some("none") } else { effort.as_deref() };
    if let Some(effort) = wanted
        .map(|effort| clamp_effort(effort, MESSAGES_EFFORTS))
        .filter(|effort| MESSAGES_EFFORTS.contains(&effort.as_str()))
    {
        body["output_config"] = json!({ "effort": effort });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shaped(model: &str, setting: Value) -> Value {
        // The provider merges the setting into the body first.
        let mut body = setting.clone();
        apply_minimax_messages_reasoning(&mut body, model, Some(&setting));
        body
    }

    #[test]
    fn reasoning_setting_uses_the_documented_fields() {
        let adaptive = json!({"type": "adaptive"});
        for (model, setting, expected) in [
            (
                "MiniMax-M3",
                json!({"reasoning_effort": "high"}),
                json!({"thinking": adaptive}),
            ),
            (
                "minimax/minimax-m3",
                json!({"reasoning": {"enabled": false}}),
                json!({"thinking": {"type": "disabled"}}),
            ),
            (
                "MiniMax-M3",
                json!({"reasoning_effort": "none"}),
                json!({"thinking": {"type": "disabled"}}),
            ),
            (
                "MiniMax-M4",
                json!({"reasoning_effort": "high"}),
                json!({"thinking": adaptive, "output_config": {"effort": "high"}}),
            ),
            (
                "MiniMax-M4-Highspeed",
                json!({"reasoning_effort": "ultra"}),
                json!({"thinking": adaptive, "output_config": {"effort": "max"}}),
            ),
            (
                "MiniMax-M3.1-Flash",
                json!({"reasoning": {"enabled": false, "effort": "high"}}),
                json!({"thinking": adaptive, "output_config": {"effort": "low"}}),
            ),
            (
                "MiniMax-M4",
                json!({"reasoning": {"enabled": true}}),
                json!({"thinking": adaptive}),
            ),
            (
                "MiniMax-M4",
                json!({"reasoning_effort": "sideways"}),
                json!({"thinking": adaptive}),
            ),
            ("MiniMax-M3", json!({}), json!({"thinking": adaptive})),
            (
                "MiniMax-M3",
                json!({"thinking": {"type": "disabled"}}),
                json!({"thinking": {"type": "disabled"}}),
            ),
            ("MiniMax-M4", json!({}), json!({})),
        ] {
            let sent = shaped(model, setting.clone());
            assert_eq!(sent, expected, "{model} {setting}");
        }
    }

    #[test]
    fn reasoning_setting_for_an_undocumented_model_is_left_alone() {
        let setting = json!({"reasoning_effort": "high"});
        assert_eq!(shaped("MiniMax-M2.7", setting.clone()), setting);
    }

    /// The entry `provider` reads, where each entry is its saved address.
    fn read(entries: &[(&str, &str)], provider: &str) -> Option<String> {
        let entries: HashMap<String, String> = entries
            .iter()
            .map(|(name, url)| (name.to_string(), url.to_string()))
            .collect();
        china_entry(&entries, provider, |url| Some(url.as_str()), false)
            .map(|(name, _)| name.clone())
    }

    #[test]
    fn a_china_key_variable_leaves_the_global_entry_alone() {
        let entries = HashMap::from([("minimax".to_string(), ())]);
        for (own_key, found) in [(false, true), (true, false)] {
            let entry = china_entry(&entries, "minimax-cn", |()| None, own_key);
            assert_eq!(entry.is_some(), found, "{own_key}");
        }
    }

    #[test]
    fn china_names_read_their_own_entry_first() {
        let global = ("minimax", "https://global.example");
        let china = "https://china.example";
        for provider in ["minimax-cn", "minimax_cn", "minimax-china"] {
            assert_eq!(read(&[global], provider), None, "{provider}");
            assert_eq!(
                read(&[("minimax", " "), ("MiniMax", "")], provider).as_deref(),
                Some("minimax"),
                "{provider}"
            );
            assert_eq!(
                read(&[("minimax", ""), ("Minimax-CN", china)], provider).as_deref(),
                Some("Minimax-CN"),
                "{provider}"
            );
            assert_eq!(
                read(
                    &[
                        ("minimax-china", china),
                        ("minimax-cn", china),
                        ("minimax_cn", china)
                    ],
                    provider
                )
                .as_deref(),
                Some(provider)
            );
        }
        assert_eq!(read(&[("openai", "")], "minimax-cn"), None);
    }
}
