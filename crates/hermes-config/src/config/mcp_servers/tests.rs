// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::config::GatewayConfig;
use crate::i18n::tests::with_logs;
use crate::loader::{load_config_files, ConfigError, UserConfigEdit};

/// What `yaml` loads as in `config.yaml`, or why the file would be skipped.
fn try_load(yaml: &str) -> Result<GatewayConfig, ConfigError> {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.yaml"), yaml).unwrap();
    load_config_files(home.path(), |_, err| Err(err))
}

fn load(yaml: &str) -> GatewayConfig {
    try_load(yaml).unwrap()
}

/// The entry for a remote server with `settings`, or why it is left out.
fn remote(settings: &str) -> Result<McpServerEntry, String> {
    let mut server: Value = serde_yaml::from_str(settings).unwrap();
    server["url"] = "https://mcp.example.com/mcp".into();
    named_server("docs", server).map(|entry| entry.expect("the server is turned on"))
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(ToString::to_string).collect()
}

#[test]
fn named_servers_load_beside_the_rest_of_the_file() {
    let (config, logs) = with_logs(|| {
        load(
            "model: nous:test
max_turns: 17
mcp_servers:
  docs:
    url: https://mcp.example.com/mcp
    headers: {Authorization: Bearer synthetic-token}
    timeout: 30
  local: {command: /opt/local-mcp, stdio_mode: standard_stdio, headers: }
  search: {command: npx, args: [synthetic-secret], env: {KEY: synthetic-secret}}
  retired: {url: https://old.example.com/mcp, enabled: false}
  broken: {url: [synthetic-secret]}
  7: {command: numbered-mcp}
",
        )
    });

    assert_eq!(config.model.as_deref(), Some("nous:test"));
    assert_eq!(config.max_turns, 17);
    let [docs, local] = &config.mcp_servers[..] else {
        panic!("{:?}", config.mcp_servers);
    };
    assert_eq!(
        (docs.name.as_str(), docs.url.as_deref()),
        ("docs", Some("https://mcp.example.com/mcp"))
    );
    assert_eq!(docs.headers["Authorization"], "Bearer synthetic-token");
    assert_eq!(
        (local.name.as_str(), local.command.as_deref()),
        ("local", Some("/opt/local-mcp"))
    );
    assert!(local.stdio_mode.is_some());

    for line in [
        "MCP server \"docs\" uses the default timeouts",
        "MCP server \"search\" is left out: config.yaml does not support its [\"args\", \"env\"] (",
        "MCP server \"broken\" is left out: a setting has the wrong type",
        "MCP server \"\" is left out: its name must be text",
    ] {
        assert_eq!(logs.matches(line).count(), 1, "{line} in {logs}");
    }
    assert!(
        !logs.contains("retired") && !logs.contains("\"local\""),
        "{logs}"
    );
    assert!(!logs.contains("synthetic"), "{logs}");
}

#[test]
fn a_value_in_neither_form_says_what_is_expected() {
    let error = try_load("mcp_servers: npx").unwrap_err().to_string();
    assert!(
        error.contains("mcp_servers: expected a list or a mapping of servers"),
        "{error}"
    );
}

/// The loader drops blank settings first, but `doctor` reads the file as written.
#[test]
fn a_blank_entry_is_no_servers_in_the_file_as_written() {
    let config: GatewayConfig = serde_yaml::from_str("mcp_servers:\nmax_turns: 17\n").unwrap();
    assert!(config.mcp_servers.is_empty());
    assert_eq!(config.max_turns, 17);
}

#[test]
fn both_forms_give_the_same_servers() {
    let named = load("mcp_servers: {a: {url: https://a.example/mcp}, b: {command: b-mcp}}");
    let list = "mcp_servers: [{name: a, url: https://a.example/mcp}, {name: b, command: b-mcp}]";
    assert_eq!(named.mcp_servers, load(list).mcp_servers);
    assert_eq!(named.mcp_servers.len(), 2);

    for empty in ["mcp_servers:", "mcp_servers: {}", "mcp_servers: []"] {
        assert!(load(empty).mcp_servers.is_empty(), "{empty}");
    }
    for bad in [
        "mcp_servers: npx",
        "mcp_servers: [{url: https://a.example/mcp}]",
    ] {
        assert!(serde_yaml::from_str::<GatewayConfig>(bad).is_err(), "{bad}");
    }
    let json = r#"{"mcp_servers": {"a": {"url": "https://a.example/mcp"}}}"#;
    let json: GatewayConfig = serde_json::from_str(json).unwrap();
    assert_eq!(json.mcp_servers[..], named.mcp_servers[..1]);
}

/// Merged by name, the server in the higher file would get the headers of the lower one.
#[test]
fn a_higher_file_replaces_the_servers_instead_of_adding_to_them() {
    let home = tempfile::tempdir().unwrap();
    for (name, server) in [
        (
            "config.yaml",
            "{url: https://a.example/mcp, headers: {Authorization: synthetic-token}}",
        ),
        ("cli-config.yaml", "{url: https://b.example/mcp, tools: }"),
    ] {
        let yaml = format!("mcp_servers: {{docs: {server}}}");
        std::fs::write(home.path().join(name), yaml).unwrap();
    }

    let config = load_config_files(home.path(), |_, err| Err(err)).unwrap();

    let [docs] = &config.mcp_servers[..] else {
        panic!("{:?}", config.mcp_servers);
    };
    assert_eq!(docs.url.as_deref(), Some("https://b.example/mcp"));
    assert!(docs.headers.is_empty());
}

/// The merge drops a blank option, so it must not read the server again without it.
#[test]
fn a_blank_unknown_option_still_leaves_the_server_out() {
    let yaml = "mcp_servers: {docs: {url: https://a.example/mcp, tools: {includes: }}}";
    assert!(load(yaml).mcp_servers.is_empty());
}

#[test]
fn a_tool_policy_never_offers_more_than_it_says() {
    let all = [
        "list_resources",
        "read_resource",
        "list_prompts",
        "get_prompt",
    ];
    for (tools, allowed, denied) in [
        ("{}", None, &[][..]),
        ("{include: , exclude: }", None, &[]),
        (
            "{include: [a, b], exclude: [b, c]}",
            Some(&["a", "b"][..]),
            &[],
        ),
        ("{include: a}", Some(&["a"]), &[]),
        ("{include: []}", Some(&[]), &[]),
        ("{exclude: [c, d]}", None, &["c", "d"]),
        ("{resources: false, prompts: 'no'}", None, &all),
        ("{resources: true, prompts: true}", None, &[]),
        (
            "{include: [a], resources: true, prompts: false}",
            Some(&["a", "list_resources", "read_resource"]),
            &all[2..],
        ),
    ] {
        let entry = remote(&format!("tools: {tools}")).unwrap();
        assert_eq!(entry.allowed_tools, allowed.map(names), "{tools}");
        assert_eq!(entry.denied_tools, names(denied), "{tools}");
    }

    let entry = remote("{tools: {exclude: c}, allowed_tools: [a], denied_tools: [b]}").unwrap();
    assert_eq!(entry.allowed_tools, Some(names(&["a"])));
    assert_eq!(entry.denied_tools, names(&["b", "c"]));
}

#[test]
fn a_server_is_left_out_when_a_setting_would_be_lost() {
    for (settings, reason) in [
        ("{auth: oauth}", "does not support its [\"auth\"] ("),
        ("{name: other}", "does not support its [\"name\"] ("),
        (
            "{sampling: {}, tools: {only: [a]}}",
            "does not support its [\"sampling\", \"tools.only\"] (",
        ),
        (
            "{tools: {include: [a]}, allowed_tools: []}",
            "both tools.include and allowed_tools",
        ),
        ("{tools: [a]}", "wrong type"),
        ("{enabled: maybe}", "wrong type"),
    ] {
        let error = remote(settings).unwrap_err();
        assert!(error.contains(reason), "{settings}: {error}");
    }
    assert!(named_server("docs", "npx".into()).is_err());
    assert!(named_server(" ", Value::Mapping(Default::default())).is_err());
}

#[test]
fn saving_another_setting_keeps_named_servers_as_written() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.yaml");
    let servers = "mcp_servers:\n  docs:\n    url: https://mcp.example.com/mcp\n  search:\n    command: npx\n    args:\n      - search\n";
    std::fs::write(&path, servers).unwrap();

    let (mut config, edit) = UserConfigEdit::open(&path).unwrap();
    config.max_turns = 17;
    edit.save(&config).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains(servers), "{saved}");
    assert!(saved.contains("max_turns: 17"), "{saved}");

    // `search` did not load, so writing the servers back as a list would delete it.
    let (mut config, edit) = UserConfigEdit::open(&path).unwrap();
    config.mcp_servers.pop();
    edit.save(&config).unwrap_err();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
}
