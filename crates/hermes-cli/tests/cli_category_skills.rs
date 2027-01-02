// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `reformed skills check` and `uninstall` find the skills inside category folders.

#[path = "support/isolated_hermes.rs"]
mod support;

use std::path::Path;

async fn skills(sandbox: &Path, args: &[&str]) -> (bool, String) {
    let output = support::isolated_hermes(sandbox)
        .env("HERMES_SKILLS_EXECUTION_TIER", "open")
        .arg("skills")
        .args(args)
        .output()
        .await
        .unwrap();
    let text = [output.stdout, output.stderr].concat();
    (output.status.success(), String::from_utf8(text).unwrap())
}

#[tokio::test]
async fn skills_in_categories_are_checked_and_uninstalled_by_name() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().join("hermes").join("skills");
    for (folder, text) in [
        ("top", "---\nname: top\n---\nHi\n"),
        ("writing/essay", "---\nname: essay\n---\nHi\n"),
        ("writing/twin", "---\nname: twin\n---\nHi\n"),
        ("coding/twin", "---\nname: twin\n---\nHi\n"),
        ("coding/blank", "\n"),
        (".hub/hidden", "---\nname: hidden\n---\nHi\n"),
    ] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("SKILL.md"), text).unwrap();
    }
    std::fs::create_dir(root.join("empty")).unwrap();
    std::fs::write(root.join("note.txt"), "Not a skill\n").unwrap();

    let (_, all) = skills(sandbox.path(), &["check"]).await;
    let mut lines: Vec<&str> = all.lines().filter(|line| line.starts_with("  ")).collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        [
            "  ⚠ coding/blank — SKILL.md is empty",
            "  ✓ coding/twin",
            "  ✓ top",
            "  ✓ writing/essay",
            "  ✓ writing/twin",
            "  ✗ empty — missing SKILL.md",
        ]
    );
    assert!(all.contains("4 healthy, 2 with issues."), "{all}");
    let (_, one) = skills(sandbox.path(), &["check", "essay"]).await;
    assert!(one.contains("Skill 'essay': OK"), "{one}");

    let (done, twins) = skills(sandbox.path(), &["uninstall", "twin", "--yes"]).await;
    assert!(!done, "{twins}");
    assert!(
        twins.contains("coding/twin") && twins.contains("writing/twin"),
        "{twins}"
    );
    assert!(root.join("writing/twin").exists() && root.join("coding/twin").exists());

    let (done, asked) = skills(sandbox.path(), &["uninstall", "essay"]).await;
    assert!(!done && asked.contains("Add --yes"), "{asked}");
    let (done, removed) = skills(sandbox.path(), &["uninstall", "essay", "--yes"]).await;
    assert!(
        done && removed.contains("Skill 'essay' uninstalled."),
        "{removed}"
    );
    assert!(!root.join("writing/essay").exists());
    assert!(root.join("writing/twin").exists());
    let (_, gone) = skills(sandbox.path(), &["uninstall", "essay", "--yes"]).await;
    assert!(gone.contains("Skill 'essay' not found."), "{gone}");
}
