// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::ffi::OsStr;
use std::fs;
use std::path::Path;

use super::super::tests::settings_files::clear_env;
use super::super::MANAGED_SCOPE_ENV;
use super::files_allow_cloud;
use crate::managed_gateway::test_lock::ENV_LOCK;

/// The rule of a home that holds `files`, with `managed` as the managed folder.
fn rule(files: &[(&str, &str)], managed: Option<&OsStr>) -> Result<bool, String> {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_env();
    let home = tempfile::tempdir().unwrap();
    for (name, text) in files {
        fs::write(home.path().join(name), text).unwrap();
    }
    if let Some(dir) = managed {
        std::env::set_var(MANAGED_SCOPE_ENV, dir);
    }
    let rule = files_allow_cloud(home.path());
    clear_env();
    rule
}

#[test]
fn gateway_json_is_read_as_json() {
    // Python writes an emoji as 2 escapes, which YAML refuses.
    const NOTE: &str = r#""note": "\ud83d\ude00""#;
    let json = |text: &str| rule(&[("gateway.json", text)], None);
    assert_eq!(json(&format!("{{{NOTE}}}")), Ok(true));
    let never = r#""safety": {"cloud_escalation": "never"}"#;
    assert_eq!(json(&format!("{{{NOTE}, {never}}}")), Ok(false));
    assert_eq!(json(""), Ok(true), "an empty file has no rule");
    assert!(json(&format!("{{{never}, \"safety\": {{}}}}")).is_err());
    assert!(json("{").is_err());
    assert!(json("[]").is_err());
}

#[test]
fn a_config_yaml_behind_a_byte_order_mark_keeps_its_rule() {
    let never = "\u{feff}name: x\nsafety: {cloud_escalation: never}\n";
    assert_eq!(rule(&[("config.yaml", never)], None), Ok(false));
    assert_eq!(rule(&[("config.yaml", "\u{feff}")], None), Ok(true));
    assert!(rule(&[("gateway.json", "\u{feff}{}")], None).is_err());
}

#[test]
fn a_rule_from_a_merge_key_refuses() {
    const BASE: &str = "base: &base {cloud_escalation: never}\nall: &all {safety: *base}\n";
    for (text, expected) in [
        ("safety: {<<: *base}\n", None),
        ("safety: {<<: [{other: 1}, *base]}\n", None),
        ("more: &more {<<: *base}\nsafety: {<<: *more}\n", None),
        ("<<: *all\n", None),
        ("safety: *base\n", Some(false)),
        // What a section says itself wins over a merge key, and other settings do not matter.
        ("safety: {<<: *base, cloud_escalation: allow}\n", Some(true)),
        ("<<: *all\nsafety: {cloud_escalation: allow}\n", Some(true)),
        ("safety: {<<: {other: 1}}\n", Some(true)),
        ("<<: {max_turns: 3}\n", Some(true)),
    ] {
        let text = format!("{BASE}{text}");
        assert_eq!(
            rule(&[("config.yaml", &text)], None).ok(),
            expected,
            "{text}"
        );
        let managed = tempfile::tempdir().unwrap();
        fs::write(managed.path().join("config.yaml"), &text).unwrap();
        let managed = rule(&[], Some(managed.path().as_os_str()));
        assert_eq!(managed.ok(), expected, "managed: {text}");
    }
}

#[test]
fn a_managed_folder_that_cannot_be_examined_refuses() {
    let missing = tempfile::tempdir().unwrap().path().join("missing");
    assert_eq!(rule(&[], Some(missing.as_os_str())), Ok(true));
    assert_eq!(rule(&[], Some(OsStr::new(""))), Ok(true));
    // A name longer than any file system allows gives an error other than "not found".
    let too_long = Path::new(&"x".repeat(300)).to_path_buf();
    assert!(rule(&[], Some(too_long.as_os_str())).is_err());
    // The loader takes no rule from a file named as the folder, such as the managed config.yaml.
    let file = tempfile::NamedTempFile::new().unwrap();
    assert!(rule(&[], Some(file.path().as_os_str())).is_err());
    // A server that cannot be reached is not a folder that does not exist.
    #[cfg(windows)]
    assert!(rule(&[], Some(OsStr::new(r"\\localhost\no-such-share\managed"))).is_err());
}
