use std::collections::HashSet;

use serde_json::{Map, Value};

use super::secret::looks_secret;
use super::{ChoiceOption, ElicitationField, ElicitationRequest, FieldKind, TextFormat};
use crate::boundary::sanitize_model_text;

const ANNOTATIONS: &[&str] = &["type", "title", "description", "default"];

// Bound validation and terminal output before cloning fields or compiling patterns.
fn charge_text(text: &str, remaining: &mut usize) -> Result<(), String> {
    if text.len() > 4096 {
        return Err("form text exceeds 4096 bytes".into());
    }
    *remaining = remaining
        .checked_sub(text.len())
        .ok_or("form text exceeds 64 KiB in total")?;
    Ok(())
}

fn check_size(value: &Value, remaining: &mut usize) -> Result<(), String> {
    match value {
        Value::Object(fields) => {
            if fields.len() > 64 {
                return Err("form object has more than 64 fields".into());
            }
            for (key, child) in fields {
                charge_text(key, remaining)?;
                check_size(child, remaining)?;
            }
        }
        Value::Array(items) => {
            if items.len() > 256 {
                return Err("form list has more than 256 entries".into());
            }
            for child in items {
                check_size(child, remaining)?;
            }
        }
        Value::String(text) => charge_text(text, remaining)?,
        _ => {}
    }
    Ok(())
}

fn bounds<T: PartialOrd>(
    minimum: Option<T>,
    maximum: Option<T>,
    what: &str,
) -> Result<(Option<T>, Option<T>), String> {
    if matches!((&minimum, &maximum), (Some(min), Some(max)) if min > max) {
        return Err(format!("{what} has a minimum greater than its maximum"));
    }
    Ok((minimum, maximum))
}

fn check_keys(map: &Map<String, Value>, extra: &[&str], what: &str) -> Result<(), String> {
    match map
        .keys()
        .find(|key| !ANNOTATIONS.contains(&key.as_str()) && !extra.contains(&key.as_str()))
    {
        Some(key) => Err(format!(
            "{what} uses '{}', which form elicitation does not allow",
            sanitize_model_text(key)
        )),
        None => Ok(()),
    }
}

fn text_of(map: &Map<String, Value>, key: &str, what: &str) -> Result<Option<String>, String> {
    map.get(key)
        .map(|value| {
            value
                .as_str()
                .map(sanitize_model_text)
                .ok_or_else(|| format!("{what}.{key} must be text"))
        })
        .transpose()
}

/// Text checked against the person's answer exactly as the server sent it,
/// refused if it holds characters that cannot be shown.
fn exact_text_of(
    map: &Map<String, Value>,
    key: &str,
    what: &str,
) -> Result<Option<String>, String> {
    let text = map
        .get(key)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| format!("{what}.{key} must be text"))
        })
        .transpose()?;
    if text
        .is_some_and(|text| text.chars().any(char::is_control) || sanitize_model_text(text) != text)
    {
        return Err(format!("{what}.{key} has hidden or control characters"));
    }
    Ok(text.map(str::to_string))
}

fn count_of(map: &Map<String, Value>, key: &str, what: &str) -> Result<Option<u64>, String> {
    map.get(key)
        .map(|value| {
            value
                .as_u64()
                .ok_or_else(|| format!("{what}.{key} must be a whole number"))
        })
        .transpose()
}

fn number_of(map: &Map<String, Value>, key: &str, what: &str) -> Result<Option<f64>, String> {
    map.get(key)
        .map(|value| {
            super::supported_number(value).map_err(|error| format!("{what}.{key} {error}"))
        })
        .transpose()
}

/// The choices in `map`: plain `enum` values, labelled by `enumNames` when
/// given, else the `const`/`title` entries under `titled`.
fn options_of(
    map: &Map<String, Value>,
    titled: &str,
    what: &str,
) -> Result<Vec<ChoiceOption>, String> {
    if map.contains_key("enum") {
        check_keys(map, &["enum", "enumNames"], what)?;
    } else {
        check_keys(map, &[titled], what)?;
    }
    let options = match map.get("enum") {
        Some(values) => enum_options(map, values, what)?,
        None => titled_options(map, titled, what)?,
    };
    if options.is_empty() {
        return Err(format!("{what} offers no choices"));
    }
    Ok(options)
}

fn enum_options(
    map: &Map<String, Value>,
    values: &Value,
    what: &str,
) -> Result<Vec<ChoiceOption>, String> {
    let values = values
        .as_array()
        .ok_or_else(|| format!("{what}.enum must be a list"))?;
    let names = match map.get("enumNames") {
        None => None,
        Some(Value::Array(names)) if names.len() == values.len() => Some(names),
        Some(_) => return Err(format!("{what}.enumNames must name each enum value")),
    };
    values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            let value = value
                .as_str()
                .ok_or_else(|| format!("{what}.enum values must be text"))?;
            let label = match names {
                Some(names) => names[i]
                    .as_str()
                    .ok_or_else(|| format!("{what}.enumNames must be text"))?,
                None => value,
            };
            Ok(ChoiceOption {
                value: value.to_string(),
                label: sanitize_model_text(label),
            })
        })
        .collect()
}

fn titled_options(
    map: &Map<String, Value>,
    titled: &str,
    what: &str,
) -> Result<Vec<ChoiceOption>, String> {
    map.get(titled)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{what}.{titled} must be a list"))?
        .iter()
        .map(|choice| {
            let choice = choice
                .as_object()
                .ok_or_else(|| format!("{what}.{titled} entries must be objects"))?;
            check_keys(choice, &["const"], &format!("{what}.{titled}"))?;
            let value = choice
                .get("const")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{what}.{titled} entries need a text const"))?;
            let label = text_of(choice, "title", what)?;
            Ok(ChoiceOption {
                value: value.to_string(),
                label: label.unwrap_or_else(|| sanitize_model_text(value)),
            })
        })
        .collect()
}

fn text_kind(spec: &Map<String, Value>, what: &str) -> Result<FieldKind, String> {
    let format = match spec.get("format") {
        None => None,
        Some(format) => Some(
            [
                TextFormat::Email,
                TextFormat::Uri,
                TextFormat::Date,
                TextFormat::DateTime,
            ]
            .into_iter()
            .find(|known| format.as_str() == Some(known.name()))
            .ok_or_else(|| {
                format!(
                    "{what} has an unsupported format {}",
                    sanitize_model_text(&format.to_string())
                )
            })?,
        ),
    };
    let (min_length, max_length) = bounds(
        count_of(spec, "minLength", what)?,
        count_of(spec, "maxLength", what)?,
        what,
    )?;
    let pattern = exact_text_of(spec, "pattern", what)?
        .map(|pattern| pattern.parse())
        .transpose()
        .map_err(|_| format!("{what} has an unusable pattern"))?;
    Ok(FieldKind::Text {
        min_length,
        max_length,
        format,
        pattern,
    })
}

fn string_kind(spec: &Map<String, Value>, what: &str) -> Result<FieldKind, String> {
    if spec.contains_key("enum") || spec.contains_key("oneOf") {
        Ok(FieldKind::Choice(options_of(spec, "oneOf", what)?))
    } else {
        check_keys(spec, &["minLength", "maxLength", "pattern", "format"], what)?;
        text_kind(spec, what)
    }
}

fn array_kind(spec: &Map<String, Value>, what: &str) -> Result<FieldKind, String> {
    check_keys(spec, &["items", "minItems", "maxItems"], what)?;
    let items_what = format!("{what}.items");
    let items = spec
        .get("items")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{items_what} must be a schema object"))?;
    if items.get("type").is_some_and(|kind| kind != "string") {
        return Err(format!("{items_what} must be text choices"));
    }
    let (min_items, max_items) = bounds(
        count_of(spec, "minItems", what)?,
        count_of(spec, "maxItems", what)?,
        what,
    )?;
    Ok(FieldKind::MultiChoice {
        options: options_of(items, "anyOf", &items_what)?,
        min_items,
        max_items,
    })
}

fn kind_of(spec: &Map<String, Value>, what: &str) -> Result<FieldKind, String> {
    match spec.get("type").and_then(Value::as_str) {
        Some("string") => string_kind(spec, what),
        Some(kind @ ("number" | "integer")) => {
            check_keys(spec, &["minimum", "maximum"], what)?;
            let (minimum, maximum) = bounds(
                number_of(spec, "minimum", what)?,
                number_of(spec, "maximum", what)?,
                what,
            )?;
            Ok(FieldKind::Number {
                integer: kind == "integer",
                minimum,
                maximum,
            })
        }
        Some("boolean") => {
            check_keys(spec, &[], what)?;
            Ok(FieldKind::Boolean)
        }
        Some("array") => array_kind(spec, what),
        _ => Err(format!(
            "{what} must have type string, number, integer, boolean or array"
        )),
    }
}

fn parse_field(name: &str, spec: &Value, required: bool) -> Result<ElicitationField, String> {
    let visible = sanitize_model_text(name);
    let what = format!("property '{visible}'");
    let spec = spec
        .as_object()
        .ok_or_else(|| format!("{what} must be a schema object"))?;
    let title = text_of(spec, "title", &what)?;
    let description = text_of(spec, "description", &what)?;
    if [
        Some(name),
        Some(visible.as_str()),
        title.as_deref(),
        description.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(looks_secret)
        || spec.get("format").and_then(Value::as_str) == Some("password")
    {
        return Err(format!(
            "{what} looks like a secret; form elicitation must not ask for passwords, tokens or keys"
        ));
    }
    let field = ElicitationField {
        name: name.to_string(),
        title,
        description,
        required,
        default: spec.get("default").cloned(),
        kind: kind_of(spec, &what)?,
    };
    if let Some(default) = &field.default {
        field
            .check(default)
            .map_err(|err| format!("{what} has a default that {err}"))?;
    }
    Ok(field)
}

/// Read `elicitation/create` params from `server_name` into a request,
/// refusing a schema outside the restricted form and any field that looks
/// like a secret.
pub(crate) fn parse_request(
    server_name: &str,
    params: &Value,
) -> Result<ElicitationRequest, String> {
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .ok_or("the request has no message")?;
    let schema = params
        .get("requestedSchema")
        .ok_or("the request has no requestedSchema object")?;
    let mut remaining = 64 * 1024;
    charge_text(message, &mut remaining)?;
    check_size(schema, &mut remaining)?;
    let schema = schema
        .as_object()
        .ok_or("the request has no requestedSchema object")?;
    let what = "requestedSchema";
    check_keys(schema, &["$schema", "properties", "required"], what)?;
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err("requestedSchema must have type object".into());
    }
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or("requestedSchema.properties must be an object")?;
    let required = match schema.get("required") {
        None => HashSet::new(),
        Some(Value::Array(names)) => names
            .iter()
            .map(|name| {
                name.as_str()
                    .filter(|name| properties.contains_key(*name))
                    .ok_or_else(|| {
                        format!(
                            "requestedSchema.required names {}, which is not a property",
                            sanitize_model_text(&name.to_string())
                        )
                    })
            })
            .collect::<Result<HashSet<_>, _>>()?,
        Some(_) => return Err("requestedSchema.required must be a list".into()),
    };
    let fields = properties
        .iter()
        .map(|(name, spec)| parse_field(name, spec, required.contains(name.as_str())))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ElicitationRequest {
        server_name: server_name.to_string(),
        message: sanitize_model_text(message),
        fields,
    })
}
