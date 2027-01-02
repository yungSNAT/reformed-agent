// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Deep merge logic for configuration values.
//!
//! Priority order (highest wins):
//!   1. Environment variables
//!   2. cli-config.yaml
//!   3. config.yaml
//!   4. gateway.json
//!   5. Built-in defaults

use serde_json::Value;
use serde_yaml::{Mapping, Value as Yaml};

use crate::config::GatewayConfig;

mod users;

use users::{leave_old_users, use_one_user_list};

// ---------------------------------------------------------------------------
// deep_merge
// ---------------------------------------------------------------------------

/// Recursively merge `overlay` into `base`.
///
/// - Objects are merged key-by-key; keys present in `overlay` replace those in `base`.
/// - All other types (arrays, strings, numbers, etc.) are overwritten by `overlay`.
/// - `null` values in `overlay` cause the corresponding key to be **removed** from `base`.
pub fn deep_merge(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(overlay_map)) => {
            for (key, overlay_val) in overlay_map {
                if overlay_val.is_null() {
                    // Remove key on null overlay
                    base_map.remove(key);
                } else if let Some(base_val) = base_map.get_mut(key) {
                    deep_merge(base_val, overlay_val);
                } else {
                    base_map.insert(key.clone(), overlay_val.clone());
                }
            }
        }
        // All non-object overlays simply replace the base value
        (base, overlay) => {
            *base = overlay.clone();
        }
    }
}

// ---------------------------------------------------------------------------
// merge_configs
// ---------------------------------------------------------------------------

/// A non-string YAML route key must not prevent other settings from reaching
/// the managed overlay, later merges or the credential redactor. Callers that
/// round-trip the config retain the original routes outside the JSON bridge.
pub(crate) fn config_as_json(config: &GatewayConfig) -> Result<Value, serde_json::Error> {
    serde_json::to_value(config).or_else(|_| {
        let mut copy = config.clone();
        copy.gateway.profile_routes = None;
        serde_json::to_value(copy)
    })
}

/// Settings that had another name: the section (`.*` for each entry in it), the old name and the
/// current one.
const OLD_NAMES: &[(&str, &str, &str)] = &[
    ("agent", "apiMaxRetries", "api_max_retries"),
    ("auxiliary.*", "timeout_secs", "timeout"),
    ("llm_providers.*", "max_output_tokens", "max_tokens"),
    (
        "llm_providers.*",
        "model_context_lengths",
        "model_context_windows",
    ),
    ("quick_commands.*", "kind", "type"),
    ("quick_commands.*", "timeout", "timeout_secs"),
    ("terminal", "cwd", "workdir"),
    ("terminal", "env_type", "backend"),
];

fn drop_null(section: &mut Mapping, name: &str) {
    if section.get(name).is_some_and(Yaml::is_null) {
        section.remove(name);
    }
}

/// A name left blank says nothing. Where both names have a value both stay, as the types refuse
/// that.
fn rename(section: &mut Mapping, old: &str, new: &str) {
    drop_null(section, old);
    drop_null(section, new);
    if !section.contains_key(new) {
        let value = section.remove(old);
        section.extend(value.map(|value| (new.into(), value)));
    }
}

/// Gives each setting in `file` its current name, so that files which name it differently still
/// set the same one.
pub(crate) fn use_current_names(file: &mut Mapping) {
    for (path, old, new) in OLD_NAMES {
        let section = path.trim_end_matches(".*");
        let Some(Yaml::Mapping(section)) = file.get_mut(section) else {
            continue;
        };
        if path.ends_with(".*") {
            for entry in section.values_mut().filter_map(Yaml::as_mapping_mut) {
                rename(entry, old, new);
            }
        } else {
            rename(section, old, new);
        }
    }
    let is_blank = |value: Option<&Yaml>| {
        value
            .and_then(Yaml::as_str)
            .is_none_or(|text| text.trim().is_empty())
    };
    if let Some(Yaml::Mapping(agent)) = file.get_mut("agent") {
        let path = agent.remove("prefill_messages_file");
        if !is_blank(path.as_ref()) && is_blank(file.get("prefill_messages_file")) {
            file.extend(path.map(|path| ("prefill_messages_file".into(), path)));
        }
    }
    let discord = file
        .get_mut("platforms")
        .and_then(|platforms| platforms.get_mut("discord"));
    if let Some(Yaml::Mapping(discord)) = discord {
        use_one_user_list(discord);
    }
}

/// Drops each key the file leaves blank, as it then says nothing about that setting. In a
/// free-form value, where `read` keeps a null, the null stays and removes the key below it. JSON
/// has no infinite number, so one reads as blank.
fn drop_blank(said: &mut Mapping, read: &Value) {
    said.retain(|key, value| {
        let read = key.as_str().and_then(|key| read.get(key));
        match value {
            Yaml::Null => read.is_some_and(Value::is_null),
            Yaml::Number(number) => number.as_f64().is_some_and(f64::is_finite),
            Yaml::Mapping(inner) => {
                drop_blank(inner, read.unwrap_or(&Value::Null));
                true
            }
            _ => true,
        }
    });
}

/// What one settings file says.
pub(crate) struct FileSettings {
    /// The settings the file names, under their current names and without any default.
    said: Mapping,
    /// The file read alone, with a default for each setting it leaves out.
    alone: GatewayConfig,
}

impl FileSettings {
    /// `root` is the mapping that `alone` was read from.
    pub(crate) fn new(root: &Yaml, alone: GatewayConfig) -> Self {
        let mut said = root.as_mapping().cloned().unwrap_or_default();
        // The one setting where a null is a choice: no limit.
        if let Some(limit) = said
            .get_mut("delegation")
            .and_then(|delegation| delegation.get_mut("max_iterations"))
            .filter(|limit| limit.is_null())
        {
            *limit = 0.into();
        }
        drop_blank(&mut said, &config_as_json(&alone).unwrap_or_default());
        use_current_names(&mut said);
        // Entries an earlier release wrote are not the user's.
        if let Some(Yaml::Mapping(toolsets)) = said.get_mut("platform_toolsets") {
            toolsets.retain(|platform, _| {
                platform
                    .as_str()
                    .is_some_and(|platform| alone.platform_toolsets.contains_key(platform))
            });
        }
        // `models` is a list that can be written as a mapping, which would merge by key.
        for (name, provider) in &alone.llm_providers {
            if let Some(models) = said
                .get_mut("llm_providers")
                .and_then(|providers| providers.get_mut(name)?.get_mut("models"))
            {
                *models = provider.models.clone().into();
            }
        }
        // So can `mcp_servers`, where one file's headers would go to the address in another.
        if let Some(servers) = said
            .get_mut("mcp_servers")
            .filter(|servers| servers.is_mapping())
        {
            *servers = serde_yaml::to_value(&alone.mcp_servers).unwrap_or_default();
        }
        Self { said, alone }
    }

    /// Drops the limits the file sets to 0, which no command or turn can run under, and gives
    /// their names.
    pub(crate) fn drop_zero_limits(&mut self) -> Vec<&'static str> {
        let mut dropped = vec![];
        if self.alone.max_turns == 0 && self.said.remove("max_turns").is_some() {
            dropped.push("max_turns");
        }
        if let Some(Yaml::Mapping(terminal)) = self.said.get_mut("terminal") {
            if self.alone.terminal.timeout == 0 && terminal.remove("timeout").is_some() {
                dropped.push("terminal.timeout");
            }
        }
        dropped
    }
}

/// [`deep_merge`] for YAML, which can hold keys that JSON cannot.
fn lay_over(base: &mut Mapping, file: &Mapping) {
    for (key, value) in file {
        match (base.get_mut(key), value) {
            (Some(Yaml::Mapping(base)), Yaml::Mapping(file)) => lay_over(base, file),
            (_, Yaml::Null) => {
                base.remove(key);
            }
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

/// The key of an auxiliary task is for the endpoint it was written with. Where `file` moves a task
/// to another endpoint, drops the key and, for another provider, the address from the files below.
fn leave_old_endpoints(said: &mut Mapping, file: &Mapping) {
    let (Some(Yaml::Mapping(tasks)), Some(Yaml::Mapping(moved))) =
        (said.get_mut("auxiliary"), file.get("auxiliary"))
    else {
        return;
    };
    for (task, above) in moved {
        let Some(Yaml::Mapping(below)) = tasks.get_mut(task) else {
            continue;
        };
        if !below.contains_key("provider") && !below.contains_key("base_url") {
            continue;
        }
        let changes = |name: &str| {
            let value = above.get(name);
            value.is_some() && value != below.get(name)
        };
        let provider = changes("provider");
        if provider || changes("base_url") {
            below.remove("api_key");
        }
        if provider {
            below.remove("base_url");
        }
    }
}

/// Merges settings files, lowest priority first. A setting keeps the value of the last file that
/// names it, and only one that no file names takes its default.
///
/// After the merge, validation is applied (e.g. DailyReset at_hour clamping).
pub(crate) fn merge_configs(files: &[FileSettings]) -> Result<GatewayConfig, serde_yaml::Error> {
    let mut said = Mapping::new();
    for file in files {
        leave_old_endpoints(&mut said, &file.said);
        leave_old_users(&mut said, &file.said);
        lay_over(&mut said, &file.said);
    }
    let mut merged: GatewayConfig = serde_yaml::from_value(Yaml::Mapping(said))?;

    // A null here is a mistake to report, so it does not remove the routes.
    merged.gateway.profile_routes = files
        .iter()
        .rev()
        .find_map(|file| file.alone.gateway.profile_routes.clone());
    // Where a key came from is not a setting: take it from the file that set the key.
    for (name, provider) in &mut merged.llm_providers {
        provider.api_key_env_source = files
            .iter()
            .rev()
            .filter_map(|file| file.alone.llm_providers.get(name))
            .find(|provider| provider.api_key.is_some())
            .and_then(|provider| provider.api_key_env_source.clone());
    }
    merged.session.reset_policy = merged.session.reset_policy.validate();
    for policy in merged.session.platform_overrides.values_mut() {
        *policy = policy.validate();
    }
    for policy in merged.session.session_type_overrides.values_mut() {
        *policy = policy.validate();
    }

    Ok(merged)
}

/// The settings files with these texts, merged.
#[cfg(test)]
pub(crate) fn merge_yaml(files: &[&str]) -> GatewayConfig {
    let read = |text: &&str| {
        let root: Yaml = serde_yaml::from_str(text).unwrap();
        let alone = serde_yaml::from_value(root.clone()).unwrap();
        FileSettings::new(&root, alone)
    };
    merge_configs(&files.iter().map(read).collect::<Vec<_>>()).unwrap()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_merge_objects() {
        let mut base = serde_json::json!({
            "a": 1,
            "b": 2,
            "c": { "x": 10, "y": 20 }
        });
        let overlay = serde_json::json!({
            "b": 99,
            "c": { "y": 99, "z": 30 }
        });
        deep_merge(&mut base, &overlay);
        assert_eq!(base["a"], 1); // kept
        assert_eq!(base["b"], 99); // overridden
        assert_eq!(base["c"]["x"], 10); // kept
        assert_eq!(base["c"]["y"], 99); // overridden
        assert_eq!(base["c"]["z"], 30); // added
    }

    #[test]
    fn deep_merge_null_removes_key() {
        let mut base = serde_json::json!({
            "a": 1,
            "b": 2
        });
        let overlay = serde_json::json!({
            "b": serde_json::Value::Null
        });
        deep_merge(&mut base, &overlay);
        assert_eq!(base["a"], 1);
        assert!(base.get("b").is_none());
    }

    #[test]
    fn deep_merge_array_replaces() {
        let mut base = serde_json::json!({
            "items": [1, 2, 3]
        });
        let overlay = serde_json::json!({
            "items": [4, 5]
        });
        deep_merge(&mut base, &overlay);
        assert_eq!(base["items"], serde_json::json!([4, 5]));
    }

    #[test]
    fn merge_configs_combines() {
        let merged = merge_yaml(&[
            "{model: gpt-3.5-turbo, max_turns: 10}",
            "{model: gpt-4o, terminal: {timeout: 9}}",
        ]);
        assert_eq!(merged.model.as_deref(), Some("gpt-4o"));
        // The higher file does not name `max_turns`, so its default does not count.
        assert_eq!(merged.max_turns, 10);
        assert_eq!(merged.terminal.timeout, 9);
    }

    #[test]
    fn files_that_say_nothing_give_the_defaults() {
        for files in [&[][..], &["{}"], &["{}", "terminal: {}"]] {
            assert_eq!(merge_yaml(files), GatewayConfig::default(), "{files:?}");
        }
    }

    #[test]
    fn merge_configs_preserves_api_key_env_source_from_the_file_that_set_the_key() {
        let file = |text: &str, sources: &[(&str, &str)]| {
            let root: Yaml = serde_yaml::from_str(text).unwrap();
            let mut alone: GatewayConfig = serde_yaml::from_value(root.clone()).unwrap();
            for (name, source) in sources {
                let provider = alone.llm_providers.get_mut(*name).unwrap();
                provider.api_key_env_source = Some((*source).to_string());
            }
            FileSettings::new(&root, alone)
        };
        let merged = merge_configs(&[
            file(
                "llm_providers: {openai: {api_key: low}, both: {api_key: low}, plain: {api_key: low}}",
                &[("openai", "LOW_KEY"), ("both", "LOW_KEY"), ("plain", "LOW_KEY")],
            ),
            file(
                "llm_providers: {openai: {model: m}, both: {api_key: high}, plain: {api_key: high}}",
                &[("both", "HIGH_KEY")],
            ),
        ])
        .unwrap();
        let source = |name: &str| merged.llm_providers[name].api_key_env_source.as_deref();
        assert_eq!(source("openai"), Some("LOW_KEY"));
        assert_eq!(source("both"), Some("HIGH_KEY"));
        assert_eq!(source("plain"), None);
        assert_eq!(
            merged.llm_providers["plain"].api_key.as_deref(),
            Some("high")
        );
    }

    #[test]
    fn merge_configs_validates_session_reset_overrides() {
        use crate::session::{SessionResetPolicy, SessionType};

        let merged = merge_yaml(&[
            "session: {platform_overrides: {discord: {type: daily, at_hour: 24}}}",
            "session:
  reset_policy: {type: daily, at_hour: 24}
  session_type_overrides: {dm: {type: daily, at_hour: 24}}",
        ]);
        let reset = SessionResetPolicy::Daily { at_hour: 0 };
        assert_eq!(merged.session.reset_policy, reset);
        assert_eq!(merged.session.platform_overrides["discord"], reset);
        assert_eq!(
            merged.session.session_type_overrides[&SessionType::Dm],
            reset
        );
    }

    /// Each name in [`OLD_NAMES`], in a file above and in a file below the current name.
    #[test]
    fn an_old_name_and_the_current_name_set_the_same_setting() {
        for (path, old, new) in OLD_NAMES {
            let (low, high) = match *old {
                "kind" => ("alias", "other"),
                "env_type" => ("docker", "ssh"),
                "cwd" => ("/low", "/high"),
                "model_context_lengths" => ("{m: 1}", "{m: 2}"),
                _ => ("1", "2"),
            };
            let file = |name: &str, value: &str| match path.strip_suffix(".*") {
                Some(section) => format!("{section}: {{entry: {{{name}: {value}}}}}"),
                None => format!("{path}: {{{name}: {value}}}"),
            };
            let expected = merge_yaml(&[&file(new, high)]);
            assert_ne!(expected, merge_yaml(&[&file(new, low)]), "{path} {new}");
            for (below, above) in [(old, new), (new, old), (old, old)] {
                assert_eq!(
                    merge_yaml(&[&file(below, low), &file(above, high)]),
                    expected,
                    "{path}: {below}, then {above}"
                );
            }
        }
    }

    /// A new alias must join [`OLD_NAMES`], or 2 files could set one setting under 2 names.
    #[test]
    fn every_alias_the_types_accept_is_an_old_name() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![];
        for dir in [src.join("config"), src] {
            files.extend(std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()));
        }
        let mut aliases = vec![];
        for file in files.iter().filter(|file| file.is_file()) {
            let text = std::fs::read_to_string(file).unwrap();
            for rest in text.split(concat!("alias", " = \"")).skip(1) {
                aliases.push(rest.split('"').next().unwrap().to_string());
            }
        }
        assert!(aliases.contains(&"env_type".to_string()));
        for alias in aliases {
            assert!(
                OLD_NAMES.iter().any(|(_, old, _)| *old == alias),
                "{alias} is not in OLD_NAMES"
            );
        }
    }

    #[test]
    fn the_current_name_wins_inside_one_file() {
        let merged = merge_yaml(&["quick_commands: {entry: {timeout: 1, timeout_secs: 2}}"]);
        assert_eq!(merged.quick_commands["entry"].timeout_secs(), 2);
        let both = "{prefill_messages_file: new, agent: {prefill_messages_file: old}}";
        let merged = merge_yaml(&[both]);
        assert_eq!(merged.prefill_messages_file.as_deref(), Some("new"));
    }

    #[test]
    fn the_prefill_file_is_one_setting_in_both_places() {
        let top = |path: &str| format!("prefill_messages_file: '{path}'");
        let agent = |path: &str| format!("agent: {{prefill_messages_file: '{path}'}}");
        for (below, above, expected) in [
            (top("low"), agent("high"), "high"),
            (agent("low"), top("high"), "high"),
            (agent("low"), top(""), ""),
            (top("low"), agent(" "), "low"),
        ] {
            let merged = merge_yaml(&[&below, &above]);
            assert_eq!(merged.prefill_messages_file.as_deref(), Some(expected));
            assert_eq!(merged.agent.prefill_messages_file, None);
        }
    }

    #[test]
    fn discord_users_are_one_setting_under_both_names() {
        let discord = |line: &str| format!("platforms: {{discord: {{{line}}}}}");
        for (below, above, expected) in [
            ("allowed_users: [low]", "allow_from: [high]", &["high"][..]),
            ("allow_from: [low]", "allowed_users: [high]", &["high"]),
            (
                "allowed_users: [low]",
                "extra: {allow_from: 'high'}",
                &["high"],
            ),
            // An empty list names nobody, so it does not open the bot to everybody.
            ("allow_from: [low]", "allowed_users: []", &["low"]),
            ("allowed_users: [low]", "allow_from: []", &["low"]),
            ("allow_from: [low]", "enabled: true", &["low"]),
            // One file that gives both lets in the users of both.
            (
                "allowed_users: [low]",
                "allowed_users: [a], allow_from: b",
                &["a", "b"],
            ),
        ] {
            let merged = merge_yaml(&[&discord(below), &discord(above)]);
            let discord = &merged.platforms["discord"];
            assert_eq!(discord.allowed_users, expected, "{below}, then {above}");
            assert!(!discord.extra.contains_key("allow_from"), "{below}");
        }
    }

    #[test]
    fn users_of_a_platform_that_only_the_higher_file_names_replace_nobody() {
        let users = |name: &str| format!("platforms: {{{name}: {{allowed_users: [{name}-user]}}}}");
        let merged = merge_yaml(&[&users("discord"), &users("slack")]);
        for name in ["discord", "slack"] {
            let expected = [format!("{name}-user")];
            assert_eq!(merged.platforms[name].allowed_users, expected, "{name}");
        }
    }

    #[test]
    fn a_blank_setting_keeps_the_value_below_it() {
        let low = "
model: low
terminal: {workdir: /low}
gateway: {standalone: true}
auxiliary: {vision: {model: low}}
agent: {stream_max_lifetime: 5}
";
        for blank in [
            "terminal: {workdir: }",
            "terminal: {cwd: }",
            "gateway: {standalone: }",
            "auxiliary: {vision: {model: }}",
            "agent: {stream_max_lifetime: .inf}",
        ] {
            assert_eq!(merge_yaml(&[low, blank]), merge_yaml(&[low]), "{blank}");
        }
    }

    #[test]
    fn a_null_limit_on_child_turns_means_no_limit() {
        let null = "delegation: {max_iterations: null}";
        let merged = merge_yaml(&["delegation: {max_iterations: 5}", null]);
        assert_eq!(merged.delegation.max_iterations, Some(0));
        let merged = merge_yaml(&[null, "delegation: {model: sample}"]);
        assert_eq!(merged.delegation.max_iterations, Some(0));
    }

    #[test]
    fn a_null_in_a_free_form_value_removes_the_key_below_it() {
        let low = "tts: {openai: {voice: low, speed: 1}}";
        let merged = merge_yaml(&[low, "tts: {openai: {voice: null}}"]);
        assert_eq!(merged.tts, serde_json::json!({"openai": {"speed": 1}}));
        let merged = merge_yaml(&["tts: {openai: {voice: null}}"]);
        assert_eq!(merged.tts, serde_json::json!({"openai": {"voice": null}}));
    }

    #[test]
    fn a_model_list_replaces_the_one_below_it_however_it_is_written() {
        let models = |list: &str| format!("llm_providers: {{sample: {{models: {list}}}}}");
        for high in ["{c: {}}", "[c]", "c"] {
            let merged = merge_yaml(&[&models("{a: {}, b: {}}"), &models(high)]);
            assert_eq!(merged.llm_providers["sample"].models, ["c"], "{high}");
        }
    }

    #[test]
    fn a_null_route_list_is_kept_for_the_report() {
        let merged = merge_yaml(&[
            "gateway: {standalone: true, profile_routes: []}",
            "gateway: {profile_routes: null}",
        ]);
        assert!(merged.gateway.standalone);
        assert_eq!(merged.gateway.profile_routes, Some(Yaml::Null));
    }
}
