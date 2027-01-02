// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `reformed skills check` and the agent agree on which skills open.

#[path = "support/isolated_hermes.rs"]
mod support;

use std::path::Path;

async fn check(sandbox: &Path, name: Option<&str>) -> String {
    let output = support::isolated_hermes(sandbox)
        .env("HERMES_SKILLS_EXECUTION_TIER", "open")
        .args(["skills", "check"])
        .args(name)
        .output()
        .await
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
async fn skills_check_reports_a_skill_the_agent_cannot_open() {
    let sandbox = tempfile::tempdir().unwrap();
    let skills = sandbox.path().join("hermes").join("skills");
    for (name, text) in [
        (
            "plain",
            "---\nname: plain\ndescription: 'use when: x'\n---\nHi\n",
        ),
        ("marked", "\u{feff}---\nname: marked\n---\nHi\n"),
        (
            "colon",
            "---\nname: colon\ndescription: use when: x\n---\nHi\n",
        ),
    ] {
        std::fs::create_dir_all(skills.join(name)).unwrap();
        std::fs::write(skills.join(name).join("SKILL.md"), text).unwrap();
    }

    let all = check(sandbox.path(), None).await;
    assert!(all.contains("✓ plain"), "{all}");
    assert!(all.contains("✗ marked"), "{all}");
    assert!(all.contains("byte order mark"), "{all}");
    assert!(all.contains("✗ colon"), "{all}");
    assert!(all.contains("1 healthy, 2 with issues."), "{all}");

    let plain = check(sandbox.path(), Some("plain")).await;
    assert!(plain.contains("Skill 'plain': OK"), "{plain}");
    let colon = check(sandbox.path(), Some("colon")).await;
    assert!(!colon.contains("OK"), "{colon}");
    assert!(colon.contains("mapping values"), "{colon}");
}
