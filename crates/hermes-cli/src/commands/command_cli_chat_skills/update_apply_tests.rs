use super::*;
use crate::commands::{hash_skill_bundle, install_skill_files, read_skills_hub_lock};

fn bundle(markdown: &str) -> Vec<(String, Bytes)> {
    vec![
        ("SKILL.md".into(), Bytes::from(markdown.to_string())),
        ("shared.md".into(), Bytes::from_static(b"Same in both\n")),
    ]
}

/// Installs version 1 of `name` and returns its lock entry.
fn install(skills: &Path, name: &str) -> SkillHubInstalledEntry {
    let files = bundle("# Version 1\n");
    let target = install_skill_files(skills, name, &files).unwrap();
    let provenance = SkillInstallProvenance {
        source: "tap".into(),
        identifier: format!("field/notes/{name}"),
        trust_level: "trusted".into(),
        metadata: serde_json::Value::Null,
    };
    record_skill_install_in_hub_lock(skills, name, &target, &files, &provenance).unwrap();
    let installed = read_skills_hub_lock(skills).installed;
    tracked_skills(installed, Some(name)).unwrap().remove(0)
}

/// Offers version 2 of each entry and returns what the user is told.
async fn update(skills: &Path, entries: &[SkillHubInstalledEntry], extra: Option<&str>) -> String {
    let pending = entries
        .iter()
        .map(|entry| {
            let files = bundle("# Version 2\n");
            PendingUpdate {
                entry: entry.clone(),
                upstream_hash: hash_skill_bundle(&files),
                files,
            }
        })
        .collect();
    let mut shown = String::new();
    finish_updates(skills, pending, extra, |line| {
        shown.push_str(line);
        shown.push('\n');
    })
    .await
    .unwrap();
    shown
}

async fn read(path: std::path::PathBuf) -> String {
    tokio::fs::read_to_string(path).await.unwrap()
}

#[tokio::test]
async fn an_update_keeps_and_names_edited_files_until_told_to_replace_them() {
    let root = tempfile::tempdir().unwrap();
    let skills = root.path();
    let entries = [install(skills, "heron"), install(skills, "wren")];
    tokio::fs::write(skills.join("heron/local.txt"), "Mine\n")
        .await
        .unwrap();

    let listed = update(skills, &entries, None).await;
    assert!(listed.contains("2 update(s) available."), "{listed}");
    assert!(listed.contains("skills update --apply"), "{listed}");
    for name in ["heron", "wren"] {
        assert_eq!(
            read(skills.join(name).join("SKILL.md")).await,
            "# Version 1\n"
        );
    }

    let applied = update(skills, &entries, Some("--apply")).await;
    assert!(
        applied.contains(
            "heron kept, because you have edited it. 2 file(s) differ from the new version, including: SKILL.md, local.txt\n"
        ),
        "{applied}"
    );
    assert!(applied.contains("skills update heron --force"), "{applied}");
    assert!(applied.contains("wren updated"), "{applied}");
    assert_eq!(read(skills.join("heron/SKILL.md")).await, "# Version 1\n");
    assert_eq!(read(skills.join("heron/local.txt")).await, "Mine\n");
    assert_eq!(read(skills.join("wren/SKILL.md")).await, "# Version 2\n");
    let recorded = |name| {
        let installed = read_skills_hub_lock(skills).installed;
        tracked_skills(installed, Some(name)).unwrap().remove(0)
    };
    assert_eq!(recorded("heron").content_hash, entries[0].content_hash);
    let updated = recorded("wren");
    assert_eq!(
        updated.content_hash,
        hash_skill_bundle(&bundle("# Version 2\n"))
    );
    assert_eq!(updated.identifier, "field/notes/wren");

    let forced = update(skills, &entries[..1], Some("--force")).await;
    assert!(forced.contains("heron updated"), "{forced}");
    assert!(!forced.contains("kept"), "{forced}");
    assert_eq!(read(skills.join("heron/SKILL.md")).await, "# Version 2\n");
    assert!(!tokio::fs::try_exists(skills.join("heron/local.txt"))
        .await
        .unwrap());
}

#[tokio::test]
async fn an_update_checks_both_the_recorded_folder_and_the_one_it_writes_to() {
    let root = tempfile::tempdir().unwrap();
    let skills = root.path();
    let mut entry = install(skills, "essay");
    entry.install_path = "writing/essay".into();
    tokio::fs::create_dir(skills.join("writing")).await.unwrap();
    tokio::fs::rename(skills.join("essay"), skills.join("writing/essay"))
        .await
        .unwrap();

    // Another skill has the folder the update would write to.
    tokio::fs::create_dir(skills.join("essay")).await.unwrap();
    tokio::fs::write(skills.join("essay/SKILL.md"), "# My own\n")
        .await
        .unwrap();
    let entries = [entry];
    let shown = update(skills, &entries, Some("--apply")).await;
    assert!(shown.contains("essay kept"), "{shown}");
    assert_eq!(read(skills.join("essay/SKILL.md")).await, "# My own\n");

    // The recorded folder holds the edits.
    tokio::fs::remove_dir_all(skills.join("essay"))
        .await
        .unwrap();
    tokio::fs::write(skills.join("writing/essay/SKILL.md"), "# Edited\n")
        .await
        .unwrap();
    let shown = update(skills, &entries, Some("--apply")).await;
    assert!(shown.contains("essay kept"), "{shown}");
    assert!(!tokio::fs::try_exists(skills.join("essay")).await.unwrap());
}

#[tokio::test]
async fn an_update_covers_only_the_named_skill() {
    let root = tempfile::tempdir().unwrap();
    let skills = root.path();
    let entries = vec![install(skills, "heron"), install(skills, "wren")];
    let names = |entries: Vec<SkillHubInstalledEntry>| {
        entries.into_iter().map(|e| e.name).collect::<Vec<_>>()
    };
    let all = tracked_skills(entries.clone(), None).unwrap();
    assert_eq!(names(all), ["heron", "wren"]);
    let one = tracked_skills(entries.clone(), Some("wren")).unwrap();
    assert_eq!(names(one), ["wren"]);
    let error = tracked_skills(entries, Some("robin")).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("'robin' is not a hub-installed skill"),
        "{error}"
    );

    let shown = update(skills, &[], Some("--force")).await;
    assert_eq!(shown, "All tracked hub skills are up to date.\n");
}
