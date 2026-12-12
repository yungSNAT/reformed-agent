//! Recover an explicit refusal of an enabled chat reasoning level.

use hermes_intelligence::reasoning_effort::lower_rejected_effort;
use serde_json::Value;

fn effort_path(body: &Value) -> Option<&'static str> {
    if body["supports_reasoning"] == false
        || [
            "reasoning_config",
            "thinking",
            "thinking_config",
            "thinking_budget",
            "enable_thinking",
            "chat_template_kwargs",
        ]
        .iter()
        .any(|key| body.get(*key).is_some())
    {
        return None;
    }
    match (body.get("reasoning_effort"), body.get("reasoning")) {
        (Some(Value::String(_)), None) => Some("/reasoning_effort"),
        (None, Some(Value::Object(cfg)))
            if cfg
                .get("enabled")
                .is_none_or(|enabled| enabled.as_bool() == Some(true)) =>
        {
            Some("/reasoning/effort")
        }
        _ => None,
    }
}

pub(super) fn lower_chat_effort(
    body: &mut Value,
    extra: Option<&Value>,
    error: &str,
) -> Option<()> {
    let extra = extra?;
    let path = effort_path(extra)?;
    if effort_path(body) != Some(path) {
        return None;
    }
    let field = body.pointer_mut(path)?;
    if extra.pointer(path)? != field {
        return None;
    }
    let decoded: Value = serde_json::from_str(error).ok()?;
    let rejection = decoded.get("error").unwrap_or(&decoded);
    let param = if path == "/reasoning_effort" {
        "reasoning_effort"
    } else {
        "reasoning.effort"
    };
    let level = lower_rejected_effort(field.as_str()?, param, rejection)?;
    tracing::info!(level, "Retrying at a lower supported reasoning effort");
    *field = Value::String(level.into());
    Some(())
}
