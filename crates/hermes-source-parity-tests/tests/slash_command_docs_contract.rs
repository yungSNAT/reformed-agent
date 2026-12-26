// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Keeps `website/docs/reference/slash-commands.md` in step with the slash
//! commands that the command line and the messaging gateway accept.

use std::collections::BTreeSet;
use std::path::PathBuf;

use regex::Regex;

const PAGE: &str = "website/docs/reference/slash-commands.md";

fn read_source(path: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join(path))
        .unwrap_or_else(|err| panic!("read {path}: {err}"))
        .replace("\r\n", "\n")
}

/// The text after `start` and before the next `end`.
fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let (_, rest) = source
        .split_once(start)
        .unwrap_or_else(|| panic!("`{start}` not found"));
    rest.split_once(end)
        .unwrap_or_else(|| panic!("`{end}` not found after `{start}`"))
        .0
}

/// The first group of every match of `pattern`.
fn captures(source: &str, pattern: &str) -> Vec<String> {
    Regex::new(pattern)
        .expect("pattern should compile")
        .captures_iter(source)
        .map(|cap| cap[1].to_string())
        .collect()
}

/// Command names in the first column of the tables, without `/<skill-name>` rows.
fn table_names(section: &str) -> Vec<String> {
    captures(section, r"(?m)^\| ((?:\\\||[^|\n])*)\|")
        .iter()
        .flat_map(|cell| captures(cell, r"`(/[^\s`<]+)"))
        .collect()
}

/// Lists what differs between the accepted names and one part of the page.
fn differences(table: &str, accepted: &[String], documented: &[String]) -> Vec<String> {
    let accepted: BTreeSet<_> = accepted.iter().collect();
    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for name in documented {
        if !accepted.contains(name) {
            problems.push(format!("{table}: {name} is on the page but not accepted"));
        }
        if !seen.insert(name) {
            problems.push(format!("{table}: {name} is on the page twice"));
        }
    }
    for name in accepted.difference(&seen) {
        problems.push(format!("{table}: {name} is accepted but not on the page"));
    }
    problems
}

#[test]
fn slash_command_page_lists_every_accepted_name_once() {
    let page = read_source(PAGE);

    // The alias map also accepts names that the catalogue leaves out.
    let catalogue = read_source("crates/hermes-cli/src/commands/command_catalog.rs");
    let mut cli = captures(
        between(&catalogue, "pub const SLASH_COMMANDS", "\n];"),
        r#"\(\s*"(/[^"]+)""#,
    );
    assert!(!cli.is_empty(), "no names read from SLASH_COMMANDS");
    let ui = read_source("crates/hermes-cli-ui/src/lib.rs");
    let aliases = captures(
        between(&ui, "pub fn canonical_command(", "\n}"),
        r#""(/[^"]+)"(?: \||\s*=>)"#,
    );
    assert!(!aliases.is_empty(), "no names read from canonical_command");
    cli.extend(aliases);

    // The gateway treats `-` and `_` alike, so both sides use `_` here.
    let gateway = read_source("crates/hermes-gateway/src/commands.rs");
    let fold = |names: Vec<String>| -> Vec<String> {
        names.iter().map(|name| name.replace('-', "_")).collect()
    };
    let chat = fold(
        captures(
            between(&gateway, "pub fn all_commands()", "\n}"),
            r"(?m)^\s*(?:name|aliases): (.*)$",
        )
        .iter()
        .flat_map(|line| captures(line, r#""(/[^"]+)""#))
        .collect(),
    );
    assert!(!chat.is_empty(), "no names read from all_commands");

    let cli_tables = between(
        &page,
        "\n## Interactive CLI slash commands\n",
        "\n## Messaging slash commands\n",
    );
    let chat_table = between(&page, "\n## Messaging slash commands\n", "\n## Notes\n");
    let mut problems = differences("command line", &cli, &table_names(cli_tables));
    problems.extend(differences("chats", &chat, &fold(table_names(chat_table))));
    assert!(problems.is_empty(), "{PAGE}:\n{}", problems.join("\n"));
}
