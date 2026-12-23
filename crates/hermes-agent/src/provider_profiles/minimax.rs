//! MiniMax rules. MiniMax runs separate global and China services, each with
//! its own keys, so neither may use the other's saved entry. `minimax-oauth`
//! signs in to the global service and keeps an entry of its own.

use hermes_core::providers::canonical_provider_id;
use serde_json::{json, Value};

use super::{clamp_effort, is_minimax_m3, minimax_model_name, remove_key, requested_reasoning};

/// The depths MiniMax's `output_config.effort` takes.
const MESSAGES_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Whether `provider` names MiniMax China, in any spelling.
pub fn is_minimax_china(provider: &str) -> bool {
    canonical_provider_id(provider) == "minimax-cn"
}

/// Whether `provider` names MiniMax, MiniMax China or MiniMax OAuth, in any
/// spelling.
pub fn is_minimax(provider: &str) -> bool {
    matches!(
        canonical_provider_id(provider).as_str(),
        "minimax" | "minimax-cn" | "minimax-oauth"
    )
}

/// The saved entry, of those named `names`, that the MiniMax name `provider`
/// reads: one for the same service in any spelling, its own spelling first.
/// The other service's entry holds a key that this one must not be sent.
pub fn minimax_entry<'a>(
    names: impl Iterator<Item = &'a String>,
    provider: &str,
) -> Option<&'a String> {
    let service = canonical_provider_id(provider);
    names
        .filter(|name| canonical_provider_id(name) == service)
        .min_by_key(|name| (*name != provider, **name != service, *name))
}

/// Moves the person's reasoning setting into the fields MiniMax documents for
/// its Anthropic format. With no setting, M3 is asked to think, as it does by
/// default on chat completions; the other models think by default.
pub(crate) fn apply_minimax_messages_reasoning(
    body: &mut Value,
    model: &str,
    extra_body: Option<&Value>,
) {
    let m3 = is_minimax_m3(model);
    let deepseek_flash = minimax_model_name(model) == "deepseek-flash";
    let takes_effort = deepseek_flash
        || matches!(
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
    // Only M3 and DeepSeek-Flash can stop thinking. The others reject
    // `disabled`, so for them `off` becomes the lowest effort.
    let disabled = off && (m3 || deepseek_flash);
    body["thinking"] = json!({"type": if disabled { "disabled" } else { "adaptive" }});
    if disabled || !takes_effort {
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
            (
                "DeepSeek-Flash",
                json!({"reasoning": {"enabled": false}}),
                json!({"thinking": {"type": "disabled"}}),
            ),
            (
                "DeepSeek-Flash",
                json!({"reasoning_effort": "low"}),
                json!({"thinking": adaptive, "output_config": {"effort": "low"}}),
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

    #[test]
    fn only_the_china_names_are_minimax_china() {
        for name in ["minimax-cn", "minimax_cn", "MiniMax-China"] {
            assert!(is_minimax_china(name), "{name}");
        }
        for name in ["minimax", "mini-max", "minimax-oauth", "openai"] {
            assert!(!is_minimax_china(name), "{name}");
        }
    }

    #[test]
    fn each_minimax_name_reads_only_its_own_services_entry() {
        for (saved, provider, read) in [
            (&["minimax", "mini-max"][..], "minimax-cn", None),
            (
                &["minimax", "Minimax-CN"],
                "minimax-china",
                Some("Minimax-CN"),
            ),
            (
                &["minimax-china", "minimax-cn", "minimax_cn"],
                "minimax_cn",
                Some("minimax_cn"),
            ),
            (
                &["MiniMax-China", "minimax-cn"],
                "minimax_cn",
                Some("minimax-cn"),
            ),
            (&["minimax-cn", "minimax-china"], "minimax", None),
            (&["minimax-cn", "mini-max"], "minimax", Some("mini-max")),
            (&["minimax-cn", "minimax"], "mini-max", Some("minimax")),
            (&["minimax-oauth", "openai"], "minimax", None),
            (
                &["minimax", "minimax_oauth"],
                "minimax-oauth",
                Some("minimax_oauth"),
            ),
            (
                &["minimax", "minimax-oauth"],
                "minimax_oauth",
                Some("minimax-oauth"),
            ),
        ] {
            let saved: Vec<String> = saved.iter().map(|name| name.to_string()).collect();
            assert_eq!(
                minimax_entry(saved.iter(), provider).map(String::as_str),
                read,
                "{provider} with {saved:?}"
            );
        }
    }
}
