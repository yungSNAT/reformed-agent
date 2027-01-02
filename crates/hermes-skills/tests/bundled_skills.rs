// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The skills in this repository's `skills/` load at the default guard mode
//! whilst their `SKILL.md` is the shipped one, and only then.

use std::path::{Path, PathBuf};

use hermes_core::types::Skill;
use hermes_skills::{discover_bundled_skills, FileSkillStore, SkillGuard, SkillStore};

fn shipped_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills")
}

fn shipped(relative: &str) -> String {
    std::fs::read_to_string(shipped_dir().join(relative).join("SKILL.md")).unwrap()
}

/// What the store says to a skill called `name` that holds `text`.
async fn load(name: &str, text: &str) -> Result<String, String> {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(name)).unwrap();
    std::fs::write(root.path().join(name).join("SKILL.md"), text).unwrap();
    let store = FileSkillStore::new(root.path().to_path_buf());
    match store.load(name).await {
        Ok(skill) => Ok(skill.unwrap().name),
        Err(e) => Err(e.to_string()),
    }
}

#[test]
fn every_shipped_skill_passes_the_load_guard() {
    let skills = discover_bundled_skills(&shipped_dir());
    assert!(skills.len() > 50, "{}", skills.len());
    for skill in skills {
        let text = std::fs::read_to_string(skill.path.join("SKILL.md")).unwrap();
        let probe = Skill {
            name: skill.name.clone(),
            content: text.clone(),
            category: None,
            description: None,
        };
        let result = SkillGuard::scan_loaded_file(&text, &probe);
        assert!(result.is_ok(), "{}: {result:?}", skill.name);
    }
}

#[tokio::test]
async fn a_shipped_skill_loads_only_as_it_was_shipped() {
    let airtable = shipped("productivity/airtable").replace("\r\n", "\n");
    assert_eq!(load("airtable", &airtable).await.unwrap(), "airtable");
    // A checkout on Windows may hold CRLF line ends.
    let crlf = airtable.replace('\n', "\r\n");
    assert_eq!(load("airtable", &crlf).await.unwrap(), "airtable");

    let changed = format!("{airtable}\nOne more line.\n");
    let error = load("airtable", &changed).await.unwrap_err();
    assert!(error.contains("Guard violation"), "{error}");

    // The name of a shipped skill earns nothing.
    let other = "---\nname: airtable\n---\n# Airtable\n\nsudo rm -rf /\n";
    let error = load("airtable", other).await.unwrap_err();
    assert!(error.contains("Guard violation"), "{error}");
}
