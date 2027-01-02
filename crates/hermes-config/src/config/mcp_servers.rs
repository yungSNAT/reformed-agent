// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `mcp_servers` as a list of entries or as Hermes' mapping from each server's name to its
//! settings.

use std::collections::BTreeMap;

use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_yaml::{Mapping, Value};

use super::{
    default_true, deserialize_boolish, deserialize_option_boolish, deserialize_string_list,
    McpServerEntry,
};

/// What a named server can set besides `enabled`, `tools` and the timeouts.
const OPTIONS: [&str; 9] = [
    "allowed_tools",
    "command",
    "denied_tools",
    "headers",
    "keepalive_interval",
    "modern_http",
    "stdio_mode",
    "supports_parallel_tool_calls",
    "url",
];

#[derive(Deserialize)]
struct NamedServer {
    #[serde(default = "default_true", deserialize_with = "deserialize_boolish")]
    enabled: bool,
    #[serde(default)]
    tools: ToolPolicy,
    #[serde(flatten)]
    settings: BTreeMap<String, Value>,
}

#[derive(Default, Deserialize)]
struct ToolPolicy {
    include: Option<Names>,
    exclude: Option<Names>,
    #[serde(default, deserialize_with = "deserialize_option_boolish")]
    resources: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_option_boolish")]
    prompts: Option<bool>,
    #[serde(flatten)]
    unknown: BTreeMap<String, IgnoredAny>,
}

impl ToolPolicy {
    /// As in Hermes, `include` wins over `exclude`.
    fn apply(self, entry: &mut McpServerEntry) -> Result<(), String> {
        if let Some(Names(include)) = self.include {
            if entry.allowed_tools.replace(include).is_some() {
                return Err("it sets both tools.include and allowed_tools".into());
            }
        } else if let Some(Names(exclude)) = self.exclude {
            entry.denied_tools.extend(exclude);
        }
        for (choice, names) in [
            (self.resources, ["list_resources", "read_resource"]),
            (self.prompts, ["list_prompts", "get_prompt"]),
        ] {
            let names = names.map(String::from);
            match (choice, &mut entry.allowed_tools) {
                (Some(false), _) => entry.denied_tools.extend(names),
                (Some(true), Some(allowed)) => allowed.extend(names),
                _ => {}
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(transparent)]
struct Names(#[serde(deserialize_with = "deserialize_string_list")] Vec<String>);

pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<Vec<McpServerEntry>, D::Error>
where
    D: Deserializer<'de>,
{
    deserializer.deserialize_any(EitherForm)
}

struct EitherForm;

impl<'de> Visitor<'de> for EitherForm {
    type Value = Vec<McpServerEntry>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a list or a mapping of servers")
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Default::default())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, list: A) -> Result<Self::Value, A::Error> {
        Vec::deserialize(SeqAccessDeserializer::new(list))
    }

    /// A named server that cannot run as written is left out with a warning. It costs neither the
    /// other servers nor the rest of the file, and never starts with a setting missing.
    fn visit_map<A: MapAccess<'de>>(self, servers: A) -> Result<Self::Value, A::Error> {
        let mut entries = Vec::new();
        for (name, settings) in Mapping::deserialize(MapAccessDeserializer::new(servers))? {
            let name = name.as_str().unwrap_or_default();
            match named_server(name, settings) {
                Ok(entry) => entries.extend(entry),
                Err(reason) => tracing::warn!("MCP server {name:?} is left out: {reason}"),
            }
        }
        Ok(entries)
    }
}

/// The entry for one named server, or `None` when it is turned off. The reason for an error holds
/// no value from the file, as one can be a credential.
fn named_server(name: &str, mut settings: Value) -> Result<Option<McpServerEntry>, String> {
    if name.trim().is_empty() {
        return Err("its name must be text".into());
    }
    if let Value::Mapping(settings) = &mut settings {
        settings.retain(|_, value| !value.is_null());
    }
    let unreadable = |_| "a setting has the wrong type".to_string();
    let NamedServer {
        enabled,
        tools,
        mut settings,
    } = serde_yaml::from_value(settings).map_err(unreadable)?;
    if !enabled {
        return Ok(None);
    }
    let timeouts = ["timeout", "connect_timeout"].map(|option| settings.remove(option));
    let options = settings
        .keys()
        .filter(|key| !OPTIONS.contains(&key.as_str()));
    let unsupported: Vec<_> = options
        .cloned()
        .chain(tools.unknown.keys().map(|key| format!("tools.{key}")))
        .collect();
    if !unsupported.is_empty() {
        return Err(format!(
            "config.yaml does not support its {unsupported:?} (args and env go in mcp_servers.json)"
        ));
    }

    settings.insert("name".into(), name.into());
    let mut entry: McpServerEntry = serde_yaml::to_value(settings)
        .and_then(serde_yaml::from_value)
        .map_err(unreadable)?;
    tools.apply(&mut entry)?;
    if timeouts.iter().any(Option::is_some) {
        tracing::warn!(
            "MCP server {name:?} uses the default timeouts: config.yaml cannot set them"
        );
    }
    Ok(Some(entry))
}

#[cfg(test)]
mod tests;
