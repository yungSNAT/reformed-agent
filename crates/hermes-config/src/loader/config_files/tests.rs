// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

fn home_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(home.path().join(name), text).unwrap();
    }
    home
}

/// The files merged, and the names of the ones skipped.
fn load(home: &Path) -> (GatewayConfig, Vec<String>) {
    let mut skipped = vec![];
    let config = load_config_files(home, |path, _| {
        skipped.push(path.file_name().unwrap().to_string_lossy().into_owned());
        Ok(())
    })
    .unwrap();
    (config, skipped)
}

#[test]
fn a_home_without_settings_files_gives_the_defaults() {
    let (config, skipped) = load(home_with(&[]).path());
    assert_eq!(config, GatewayConfig::default());
    assert!(skipped.is_empty());
}

#[test]
fn the_files_are_merged_with_references_left_as_written() {
    let home = home_with(&[
        (
            "gateway.json",
            r#"{"max_turns": 3, "terminal": {"timeout": 0}}"#,
        ),
        ("config.yaml", "personality: '${PATH}'\nmax_turns: 4\n"),
        ("cli-config.yaml", "terminal: {timeout: 5}\n"),
    ]);
    let (config, skipped) = load(home.path());
    assert_eq!(config.max_turns, 4);
    assert_eq!(config.personality.as_deref(), Some("${PATH}"));
    assert_eq!(config.terminal.timeout, 5);
    assert!(skipped.is_empty());
}

#[test]
fn a_file_that_does_not_load_or_is_not_valid_goes_to_skip() {
    let home = home_with(&[
        ("gateway.json", "{"),
        ("config.yaml", "max_turns: 4\n"),
        ("cli-config.yaml", "max_turns: 5\nterminal: {timeout: 0}\n"),
    ]);
    let (config, skipped) = load(home.path());
    assert_eq!(config.max_turns, 4);
    assert_eq!(skipped, ["gateway.json", "cli-config.yaml"]);
    assert!(load_config_files(home.path(), |_, err| Err(err)).is_err());
}

#[test]
fn a_provider_with_a_blank_key_is_valid() {
    let blank = "max_turns: 4\nllm_providers: {sample: {api_key: ''}}\n";
    let (config, skipped) = load(home_with(&[("config.yaml", blank)]).path());
    assert_eq!(config.max_turns, 4);
    assert!(skipped.is_empty());
}
