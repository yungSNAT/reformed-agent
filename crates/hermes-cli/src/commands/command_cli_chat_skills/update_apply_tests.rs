// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::commands::{
    hash_installed_skill_dir, hash_skill_bundle, install_skill_files, read_skills_hub_lock,
    record_skill_install_in_hub_lock, SkillInstallProvenance,
};

fn bundle(markdown: &str) -> Vec<(String, Bytes)> {
    vec![
        ("SKILL.md".into(), Bytes::from(markdown.to_string())),
        ("shared.md".into(), Bytes::from_static(b"Same in both\n")),
    ]
}

/// Installs version 1 of `name` and returns its lock entry.
fn install(skills: &Path, name: &str) -> SkillHubInstalledEntry {
    install_bundle(skills, name, &bundle("# Version 1\n"))
}

fn install_bundle(skills: &Path, name: &str, files: &[(String, Bytes)]) -> SkillHubInstalledEntry {
    let target = install_skill_files(skills, name, files).unwrap();
    let provenance = SkillInstallProvenance {
        source: "tap".into(),
        identifier: format!("field/notes/{name}"),
        trust_level: "trusted".into(),
        metadata: serde_json::Value::Null,
    };
    record_skill_install_in_hub_lock(skills, name, &target, files, &provenance).unwrap();
    let installed = read_skills_hub_lock(skills).unwrap().installed;
    tracked_skills(installed, Some(name), false)
        .unwrap()
        .remove(0)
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

/// Writes the file `name` in the skill folder `dir`, with the folders it needs.
async fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(path, text).await.unwrap();
}

fn edited(dir: &Path, entry: &SkillHubInstalledEntry) -> bool {
    skill_has_local_edits(dir, &entry.content_hash, &entry.files)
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
    assert!(listed.contains("reformed skills update --apply"), "{listed}");
    for name in ["heron", "wren"] {
        assert_eq!(
            read(skills.join(name).join("SKILL.md")).await,
            "# Version 1\n"
        );
    }

    let applied = update(skills, &entries, Some("--apply")).await;
    let folder = skills.join("heron").display().to_string();
    assert!(
        applied.contains(&format!(
            "heron kept, because {folder} holds files that you wrote or edited. 2 file(s) differ from the new version: SKILL.md, local.txt\n"
        )),
        "{applied}"
    );
    assert!(applied.contains("reformed skills update heron --force"), "{applied}");
    assert!(applied.contains("wren updated"), "{applied}");
    assert_eq!(read(skills.join("heron/SKILL.md")).await, "# Version 1\n");
    assert_eq!(read(skills.join("heron/local.txt")).await, "Mine\n");
    assert_eq!(read(skills.join("wren/SKILL.md")).await, "# Version 2\n");
    let recorded = |name| {
        let installed = read_skills_hub_lock(skills).unwrap().installed;
        tracked_skills(installed, Some(name), false)
            .unwrap()
            .remove(0)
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
async fn an_update_stays_in_the_recorded_folder() {
    let root = tempfile::tempdir().unwrap();
    let skills = root.path();
    let mut entry = install(skills, "essay");
    entry.install_path = "writing/essay".into();
    tokio::fs::create_dir(skills.join("writing")).await.unwrap();
    tokio::fs::rename(skills.join("essay"), skills.join("writing/essay"))
        .await
        .unwrap();
    // The user's own skill has the same folder name outside the category.
    write(&skills.join("essay"), "SKILL.md", "# My own\n").await;
    let entries = [entry];

    write(&skills.join("writing/essay"), "SKILL.md", "# Edited\n").await;
    let shown = update(skills, &entries, Some("--apply")).await;
    let folder = skills.join("writing/essay").display().to_string();
    assert!(
        shown.contains(&format!("essay kept, because {folder} holds"))
            && shown.contains("update writing/essay --force"),
        "{shown}"
    );

    let shown = update(skills, &entries, Some("--force")).await;
    assert!(shown.contains("essay updated"), "{shown}");
    let text = read(skills.join("writing/essay/SKILL.md")).await;
    assert_eq!(text, "# Version 2\n");
    assert_eq!(read(skills.join("essay/SKILL.md")).await, "# My own\n");
}

#[tokio::test]
async fn files_that_tools_generate_are_not_edits() {
    let root = tempfile::tempdir().unwrap();
    let skills = root.path();
    for (index, (file, expected)) in [
        (".DS_Store", false),
        ("docs/Thumbs.db", false),
        ("helper.pyc", false),
        ("scripts/__pycache__/common.txt", false),
        ("__pycache__/deep/common.txt", false),
        ("DS_Store", true),
        ("helper.pyc.md", true),
        ("helper.pyc/notes.md", true),
        ("scripts/pycache/common.txt", true),
        ("__pycache__", true),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("skill-{index}");
        let entry = install(skills, &name);
        let dir = skills.join(&name);
        assert!(!edited(&dir, &entry), "{file}");
        write(&dir, file, "Text\n").await;
        assert_eq!(edited(&dir, &entry), expected, "{file}");
        let hash = hash_installed_skill_dir(&dir, &entry.files).unwrap();
        assert_eq!(hash != entry.content_hash, expected, "{file}");
    }

    // A generated file neither blocks an update nor hides an edit beside it.
    let entries = [install(skills, "heron"), install(skills, "wren")];
    for name in ["heron", "wren"] {
        write(&skills.join(name), "__pycache__/common.pyc", "Cache\n").await;
    }
    write(&skills.join("wren"), "shared.md", "Mine\n").await;
    let shown = update(skills, &entries, Some("--apply")).await;
    assert!(shown.contains("heron updated"), "{shown}");
    assert_eq!(read(skills.join("heron/SKILL.md")).await, "# Version 2\n");
    assert!(
        shown.contains("2 file(s) differ from the new version: SKILL.md, shared.md\n"),
        "{shown}"
    );
    assert_eq!(read(skills.join("wren/shared.md")).await, "Mine\n");
}

#[tokio::test]
async fn a_generated_file_that_the_bundle_listed_belongs_to_the_skill() {
    let root = tempfile::tempdir().unwrap();
    let skills = root.path();
    let mut files = bundle("# Version 1\n");
    files.push(("seed.pyc".into(), Bytes::from_static(b"Seed\n")));
    let entry = install_bundle(skills, "heron", &files);
    assert_eq!(entry.content_hash, hash_skill_bundle(&files));
    let dir = skills.join("heron");
    assert!(!edited(&dir, &entry));
    write(&dir, ".DS_Store", "Folder view\n").await;
    assert!(!edited(&dir, &entry));
    // `install` reads the recorded names as well.
    install_bundle(skills, "heron", &files);

    write(&dir, "seed.pyc", "Mine\n").await;
    assert!(edited(&dir, &entry));
    let new = bundle("# Version 1\n");
    assert_eq!(differing_files(&dir, &new, &entry.files), ["seed.pyc"]);
}

#[tokio::test]
async fn an_official_skill_is_checked_against_the_hash_that_the_sync_recorded() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("heron");
    let is_edited = |hash: &str| skill_has_local_edits(&dir, hash, &[]);
    write(&dir, "SKILL.md", "# Official\n").await;
    let plain = format!("md5:{}", hermes_skills::dir_hash(&dir));
    write(&dir, "scripts/seed.pyc", "Seed\n").await;
    let with_cache = format!("md5:{}", hermes_skills::dir_hash(&dir));
    assert_ne!(plain, with_cache);
    write(&dir, "scripts/.DS_Store", "Finder\n").await;
    for hash in [&plain, &with_cache] {
        assert!(!is_edited(hash), "{hash}");
    }

    // The recorded hash leaves this folder out, but an update would delete it.
    write(&dir, ".git/HEAD", "ref: refs/heads/main\n").await;
    assert!(is_edited(&plain));
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_counts_as_an_edit() {
    let root = tempfile::tempdir().unwrap();
    let skills = &root.path().join("skills");
    let mine = root.path().join("mine");
    write(&mine, "notes.md", "Mine\n").await;
    for (index, (link, target)) in [
        ("notes", mine.clone()),
        ("docs/notes.md", mine.join("notes.md")),
        ("notes.pyc", mine.join("missing")),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("skill-{index}");
        let entry = install(skills, &name);
        let dir = skills.join(&name);
        tokio::fs::create_dir_all(dir.join("docs")).await.unwrap();
        assert!(!edited(&dir, &entry), "{link}");
        tokio::fs::symlink(&target, dir.join(link)).await.unwrap();
        assert!(edited(&dir, &entry), "{link}");
        let shown = update(skills, &[entry], Some("--apply")).await;
        assert!(
            shown.contains(&format!(
                "2 file(s) differ from the new version: SKILL.md, {link}\n"
            )),
            "{shown}"
        );
        assert_eq!(tokio::fs::read_link(dir.join(link)).await.unwrap(), target);
    }

    // The skill folder itself can be the link, and its target can be gone.
    let entry = install(skills, "heron");
    let dir = skills.join("heron");
    let moved = root.path().join("moved");
    tokio::fs::rename(&dir, &moved).await.unwrap();
    assert!(!edited(&dir, &entry));
    tokio::fs::symlink(&moved, &dir).await.unwrap();
    assert!(edited(&dir, &entry));
    tokio::fs::remove_dir_all(&moved).await.unwrap();
    assert!(edited(&dir, &entry));

    // `--force` puts the new version in place of the link and leaves nothing else behind.
    let shown = update(skills, &[entry], Some("--force")).await;
    assert!(shown.contains("heron updated"), "{shown}");
    assert!(!dir.is_symlink());
    assert_eq!(read(dir.join("SKILL.md")).await, "# Version 2\n");
    assert!(!tokio::fs::try_exists(&moved).await.unwrap());
    let mut folders = tokio::fs::read_dir(skills).await.unwrap();
    while let Some(folder) = folders.next_entry().await.unwrap() {
        assert!(!folder.path().is_symlink(), "{:?}", folder.path());
    }
}

#[tokio::test]
async fn a_kept_skill_names_the_files_of_the_bundle_first() {
    let root = tempfile::tempdir().unwrap();
    let skills = root.path();
    for (name, extra_files, more) in [("heron", 18, ""), ("wren", 19, " and 1 more")] {
        let entry = install(skills, name);
        let dir = skills.join(name);
        write(&dir, "shared.md", "Mine\n").await;
        for index in 0..extra_files {
            write(&dir, &format!("node_modules/{index:02}.js"), "Code\n").await;
        }
        let shown = update(skills, &[entry], Some("--apply")).await;
        let count = extra_files + 2;
        assert!(
            shown.contains(&format!(
                "{count} file(s) differ from the new version: SKILL.md, shared.md, node_modules/00.js, "
            )),
            "{shown}"
        );
        assert!(
            shown.contains(&format!("node_modules/17.js{more}\n")),
            "{shown}"
        );
    }

    let dir = root.path().join("robin");
    write(&dir, "a.txt", "Mine\n").await;
    let new = ["b.md", "c.md"].map(|name| (name.to_string(), Bytes::from_static(b"New\n")));
    assert_eq!(
        differing_files(&dir, &new, &["c.md".to_string()]),
        ["c.md", "b.md", "a.txt"]
    );
}

#[tokio::test]
async fn a_kept_skill_names_new_files_without_terminal_controls() {
    let root = tempfile::tempdir().unwrap();
    let skills = root.path();
    let entry = install(skills, "heron");
    write(&skills.join("heron"), "shared.md", "Mine\n").await;
    let mut files = bundle("# Version 2\n");
    files.push((
        "a\u{1b}[2J\u{1b}[H\u{7}\r\n\theron updated.md".into(),
        Bytes::from_static(b"New\n"),
    ));
    let pending = vec![PendingUpdate {
        entry,
        upstream_hash: hash_skill_bundle(&files),
        files,
    }];
    let mut shown = String::new();
    finish_updates(skills, pending, Some("--apply"), |line| {
        shown.push_str(line);
        shown.push('\n');
    })
    .await
    .unwrap();
    assert!(
        shown.contains(
            "3 file(s) differ from the new version: SKILL.md, shared.md, a  heron updated.md\n"
        ),
        "{shown:?}"
    );
    assert!(!shown.contains('\u{1b}'), "{shown:?}");
}

#[test]
fn a_shared_name_covers_each_folder_but_replaces_edits_only_in_1() {
    let root = tempfile::tempdir().unwrap();
    let installed = install(root.path(), "kit");
    let find = |folders: &[&str], name: &str, replace_edits: bool| {
        let entries = folders.iter().map(|folder| {
            let mut entry = installed.clone();
            entry.install_path = (*folder).into();
            entry
        });
        let found = tracked_skills(entries.collect(), Some(name), replace_edits);
        found.map(|found| {
            let folders: Vec<_> = found.into_iter().map(|e| e.install_path).collect();
            folders.join(" ")
        })
    };
    let both = ["research/kit", "writing/kit"];
    assert_eq!(
        find(&both, "kit", false).unwrap(),
        "research/kit writing/kit"
    );
    let error = find(&both, "kit", true).unwrap_err().to_string();
    assert!(
        error.contains("Name the folder to replace: research/kit, writing/kit."),
        "{error}"
    );
    assert_eq!(find(&both, "writing/kit", true).unwrap(), "writing/kit");
    // The skill in the folder of that name comes before one that only shares the name.
    let found = find(&["research/kit", "kit"], "kit", true);
    assert_eq!(found.unwrap(), "kit");
}

#[tokio::test]
async fn an_update_covers_only_the_named_skill() {
    let root = tempfile::tempdir().unwrap();
    let skills = root.path();
    let entries = vec![install(skills, "heron"), install(skills, "wren")];
    let names = |entries: Vec<SkillHubInstalledEntry>| {
        entries.into_iter().map(|e| e.name).collect::<Vec<_>>()
    };
    let all = tracked_skills(entries.clone(), None, true).unwrap();
    assert_eq!(names(all), ["heron", "wren"]);
    let one = tracked_skills(entries.clone(), Some("wren"), true).unwrap();
    assert_eq!(names(one), ["wren"]);
    let error = tracked_skills(entries, Some("robin"), false).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("'robin' is not a hub-installed skill"),
        "{error}"
    );

    let shown = update(skills, &[], Some("--force")).await;
    assert_eq!(shown, "All tracked hub skills are up to date.\n");
}

#[tokio::test]
async fn finish_updates_collects_bootstrap_failure_and_continues() {
    let root = tempfile::tempdir().unwrap();
    let skills = root.path();
    let entries = [install(skills, "heron"), install(skills, "wren")];
    let bad_files = vec![("SKILL.md".into(), Bytes::from_static(&[0xff, 0xfe]))];
    let good_files = bundle("# Version 2\n");
    let pending = vec![
        PendingUpdate {
            entry: entries[0].clone(),
            upstream_hash: hash_skill_bundle(&bad_files),
            files: bad_files,
        },
        PendingUpdate {
            entry: entries[1].clone(),
            upstream_hash: hash_skill_bundle(&good_files),
            files: good_files,
        },
    ];
    let mut shown = String::new();
    let err = finish_updates(skills, pending, Some("--force"), |line| {
        shown.push_str(line);
        shown.push('\n');
    })
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("heron") && !err.contains("wren"), "{err}");
    assert!(shown.contains("heron bootstrap failed"), "{shown}");
    assert_eq!(read(skills.join("wren/SKILL.md")).await, "# Version 2\n");

    let missing_md = vec![PendingUpdate {
        entry: entries[1].clone(),
        upstream_hash: "sha256:0".into(),
        files: vec![("README.md".into(), Bytes::from_static(b"no md\n"))],
    }];
    let install_err = finish_updates(skills, missing_md, Some("--force"), |_| {})
        .await
        .unwrap_err()
        .to_string();
    assert!(install_err.contains("wren"), "{install_err}");

    #[cfg(unix)]
    {
        let link = skills.join("sym-skill");
        std::os::unix::fs::symlink(skills.join("wren"), &link).unwrap();
        assert_eq!(differing_files(&link, &[], &[]), ["<symlink>"]);
    }
}
