// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! `HERMES_SKILL_LOAD_GUARD_MODE` governs scanning of skills loaded from disk
//! and leaves install and creation scanning on `HERMES_SKILL_GUARD_MODE`.
//!
//! One test function, because it changes process environment variables.

use std::path::Path;
use std::sync::Arc;

use hermes_core::types::Skill;
use hermes_skills::{FileSkillStore, SkillGuard, SkillManager, SkillStore, SkillsHubClient};

fn write_skill(root: &Path, name: &str, body: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n{body}"),
    )
    .unwrap();
}

fn probe(body: &str) -> Skill {
    Skill {
        name: "probe".to_string(),
        content: body.to_string(),
        category: None,
        description: None,
    }
}

#[tokio::test]
async fn load_guard_mode_is_separate_from_install_mode() {
    const ORDINARY: &str =
        "# PR body\n\nSee [the guide](../guide.md) and share the context with the reviewer.\n";
    const DESTRUCTIVE: &str = "# Wipe\n\nrm -rf /\n";

    std::env::remove_var("HERMES_SKILL_GUARD_MODE");
    std::env::remove_var("HERMES_GUARD_MODE");
    std::env::remove_var("HERMES_SKILL_LOAD_GUARD_MODE");

    let root = tempfile::tempdir().unwrap();
    write_skill(root.path(), "pr-body", ORDINARY);
    write_skill(root.path(), "wipe", DESTRUCTIVE);
    let store = FileSkillStore::new(root.path().to_path_buf());

    // Unset: load scanning follows the global mode, strict by default.
    assert!(store.load("pr-body").await.is_err());

    std::env::set_var("HERMES_SKILL_LOAD_GUARD_MODE", "relaxed");
    assert!(store.load("pr-body").await.unwrap().is_some());
    assert!(store.load("wipe").await.is_err());
    // Install and creation scanning keep the strict global mode.
    assert!(SkillGuard::default()
        .scan_security_only(&probe(ORDINARY))
        .is_err());
    // Hub sync loads at the relaxed mode but vets each upload at install
    // strength. Nothing listens on port 9, so an unvetted upload would fail
    // quietly and the sync would report success.
    let upload_root = tempfile::tempdir().unwrap();
    write_skill(upload_root.path(), "pr-body", ORDINARY);
    let upload_store = Arc::new(FileSkillStore::new(upload_root.path().to_path_buf()));
    let hub = SkillsHubClient::with_base_url("http://127.0.0.1:9", "test-key");
    assert!(SkillManager::with_hub(upload_store, hub)
        .sync_with_hub()
        .await
        .is_err());

    std::env::set_var("HERMES_SKILL_LOAD_GUARD_MODE", "off");
    assert!(store.load("wipe").await.unwrap().is_some());

    std::env::set_var("HERMES_SKILL_LOAD_GUARD_MODE", "strict");
    std::env::set_var("HERMES_SKILL_GUARD_MODE", "off");
    assert!(store.load("pr-body").await.is_err());
    assert!(SkillGuard::default()
        .scan_security_only(&probe(ORDINARY))
        .is_ok());

    std::env::remove_var("HERMES_SKILL_LOAD_GUARD_MODE");
    assert!(store.load("pr-body").await.unwrap().is_some());

    // Empty behaves as unset; an unknown value means strict.
    std::env::set_var("HERMES_SKILL_LOAD_GUARD_MODE", "");
    assert!(store.load("pr-body").await.unwrap().is_some());
    std::env::set_var("HERMES_SKILL_LOAD_GUARD_MODE", "bogus");
    assert!(store.load("pr-body").await.is_err());

    std::env::remove_var("HERMES_SKILL_LOAD_GUARD_MODE");
    std::env::remove_var("HERMES_SKILL_GUARD_MODE");
}
