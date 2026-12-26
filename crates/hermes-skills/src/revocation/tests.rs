// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use crate::store::{FileSkillStore, SkillStore};
use serde_json::json;

const LISTED: &str = "aaronspencer649/drizzle-deployment-graphql-deployment-kit";
const ADVICE: &str = "If this skill ever ran, this computer may be compromised, and removing the skill does not fix that. From a clean device, change your passwords and replace your API keys.";

/// A skills folder with one skill in each of `dirs` and `record` as its install record.
fn skills_home(dirs: &[&str], record: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    for dir in dirs {
        let name = dir.rsplit('/').next().unwrap();
        fs::create_dir_all(home.path().join(dir)).unwrap();
        fs::write(
            home.path().join(dir).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Notes\n---\n# {dir}\n"),
        )
        .unwrap();
    }
    fs::create_dir_all(home.path().join(".hub")).unwrap();
    fs::write(home.path().join(".hub/lock.json"), record).unwrap();
    home
}

fn entry(name: &str, install_path: &str, repo: &str) -> Value {
    json!({
        "name": name,
        "source": "github",
        "identifier": format!("{repo}/skills/{name}"),
        "install_path": install_path,
        "metadata": {"repo": repo},
    })
}

#[test]
fn decode_percent_handles_truncated_and_exact_sequences() {
    assert_eq!(decode_percent("%4"), "%4");
    assert_eq!(decode_percent("%41"), "A");
    assert_eq!(decode_percent("abcd%2f"), "abcd/");
    assert_eq!(decode_percent("%zz"), "%zz");
}

#[test]
fn the_shipped_list_is_sorted_lower_case_and_unique() {
    let repos: Vec<&str> = REVOKED_REPOS
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect();
    assert_eq!(repos.len(), 350);
    assert!(repos.windows(2).all(|pair| pair[0] < pair[1]));
    for repo in repos {
        assert_eq!(repo, repo.to_ascii_lowercase());
        assert_eq!(repo.split('/').count(), 2, "{repo}");
        assert_eq!(revoked_repo(repo), Some(repo));
    }
}

#[test]
fn a_revoked_repository_is_recognised_in_every_accepted_form() {
    let (owner, name) = LISTED.split_once('/').unwrap();
    for source in [
        LISTED.to_string(),
        format!("  {}  ", LISTED.to_ascii_uppercase()),
        format!("{LISTED}/skills/helper"),
        format!("{LISTED}@helper"),
        format!("{LISTED}::skills"),
        format!("{LISTED}.git"),
        format!("github/{LISTED}/skills/helper"),
        format!("GitHub / {LISTED}"),
        format!("tap/{LISTED}/helper"),
        format!("skills.sh/{LISTED}/helper"),
        format!("skills-sh/{LISTED}/helper"),
        format!("skils-sh/{LISTED}/helper"),
        format!("skils.sh/{LISTED}/helper"),
        format!("https://skills.sh/{LISTED}/helper"),
        format!("https://www.skills.sh/{LISTED}/helper"),
        format!("github.com/{LISTED}"),
        format!("https://github.com/{LISTED}"),
        format!("HTTPS://GitHub.com/{LISTED}/tree/main/skills/helper"),
        format!("http://www.github.com/{LISTED}.git"),
        format!("https://github.com/{LISTED}?tab=readme"),
        format!("https://github.com/{LISTED}#readme"),
        format!("https://token@github.com/{LISTED}"),
        format!("https://raw.githubusercontent.com/{LISTED}/main/SKILL.md"),
        format!("https://codeload.github.com/{LISTED}/tar.gz/main"),
        format!("https://api.github.com/repos/{LISTED}/contents/skills"),
        format!("https://cdn.jsdelivr.net/gh/{LISTED}@main/SKILL.md"),
        format!("git@github.com:{LISTED}.git"),
        format!("ssh://git@github.com/{LISTED}.git"),
        format!("https://github.com/{owner}%2F{name}/helper"),
        format!("%61{}/helper", &LISTED[1..]),
        format!("{owner}\\{name}/helper"),
        format!("{owner}\t/{name}/helper"),
    ] {
        assert_eq!(revoked_repo(&source), Some(LISTED), "{source}");
    }
}

#[test]
fn near_misses_of_a_revoked_repository_are_accepted() {
    let (owner, name) = LISTED.split_once('/').unwrap();
    for source in [
        String::new(),
        "/".to_string(),
        "...".to_string(),
        "helper".to_string(),
        owner.to_string(),
        format!("{owner}/another-kit/skills/helper"),
        format!("{LISTED}-extras/skills/helper"),
        format!("another-owner/{name}"),
        // The listed name as a path inside another repository.
        format!("openai/skills/{LISTED}"),
        format!("https://github.com/openai/skills/tree/main/{LISTED}"),
        // Registry slugs are not repositories.
        format!("clawhub/{LISTED}"),
        format!("official/{LISTED}"),
        format!("https://example.com/{LISTED}"),
    ] {
        assert_eq!(revoked_repo(&source), None, "{source}");
    }
    let unnamed = revoked_install_refusal("", LISTED);
    assert!(unnamed.contains("'<unnamed>'"), "{unnamed}");
}

#[test]
fn an_install_record_is_matched_by_its_metadata_or_repository_identifier() {
    let none = Value::Null;
    let identifier = format!("{LISTED}/skills/helper");
    for source in [
        "github",
        "tap",
        "skills.sh",
        "claude-marketplace",
        "community-index",
    ] {
        let found = revoked_install(source, &identifier, &none);
        assert_eq!(found, Some(LISTED), "{source}");
    }
    for source in ["official", " LobeHub ", "clawhub", "browse-sh"] {
        assert_eq!(
            revoked_install(source, &identifier, &none),
            None,
            "{source}"
        );
    }
    for key in ["repo", "source_url", "repo_url", "upstream_repo"] {
        let metadata = json!({key: format!("https://github.com/{LISTED}")});
        let found = revoked_install("clawhub", "helper", &metadata);
        assert_eq!(found, Some(LISTED), "{key}");
    }
    let other = json!({"repo": "openai/skills", "branch": LISTED, "repo_url": 7});
    assert_eq!(revoked_install("github", "openai/skills/a", &other), None);
}

#[test]
fn refusals_name_the_repository_the_reason_and_the_steps_to_take() {
    let install = revoked_repo_refusal(LISTED);
    assert!(install.contains(LISTED) && install.contains("malicious skills campaign"));
    assert!(!install.contains(ADVICE));
    let installed = revoked_install_refusal("helper", LISTED);
    assert!(installed.starts_with("Skill 'helper' is revoked. "));
    assert!(installed.contains(&install) && installed.contains(ADVICE));
    assert!(installed.contains("hermes skills uninstall 'helper'"));
}

#[test]
fn revoked_repo_normalises_ports_dots_dot_segments_and_refuses_symlink_records() {
    let (owner, name) = LISTED.split_once('/').expect("listed repo");
    for source in [
        format!("https://github.com:443/{LISTED}"),
        format!("https://github.com./{LISTED}"),
        format!("https://raw.githubusercontent.com./{LISTED}/main/SKILL.md"),
        format!("https://github.com/./{LISTED}"),
        format!("https://github.com/foo/../{LISTED}"),
        format!("&{LISTED}"),
        format!("https://github.com/{owner}%2f{name}/helper"),
    ] {
        assert_eq!(revoked_repo(&source), Some(LISTED), "{source}");
    }
    assert_eq!(
        revoked_repo("https://github.com/12345/helper"),
        None,
        "numeric owner"
    );
    let dirty_refusal = revoked_install_refusal("bad\x1b[31m`name`", LISTED);
    assert!(
        dirty_refusal.contains("hermes skills uninstall 'bad[31mname'"),
        "{dirty_refusal}"
    );
    assert!(
        !dirty_refusal.contains('\x1b') && !dirty_refusal.contains("`bad"),
        "{dirty_refusal}"
    );

    #[cfg(unix)]
    {
        let home = tempfile::tempdir().expect("tempdir");
        let hub = home.path().join(".hub");
        fs::create_dir_all(&hub).expect("hub dir");
        let target = home.path().join("outside-lock.json");
        fs::write(&target, r#"{"installed":[]}"#).expect("target");
        let link = hub.join("lock.json");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(
            read_install_record::<InstallRecord>(home.path()).is_err(),
            "live symlink lock.json must fail"
        );
        fs::remove_file(&target).expect("remove target");
        assert!(
            read_install_record::<InstallRecord>(home.path()).is_err(),
            "dangling symlink lock.json must fail"
        );
    }
}

#[test]
fn install_records_are_read_as_a_list_or_a_map_by_name() {
    let list = json!({"installed": [entry("bad", "bad", LISTED)]});
    let map = json!({"installed": {
        "bad": {"source": "skills-sh", "identifier": format!("skills-sh/{LISTED}/bad"), "install_path": "bad"},
        "broken": "not an entry",
    }});
    for record in [list, map] {
        let home = skills_home(&["bad", "good"], &record.to_string());
        let revoked = RevokedInstalls::read(&[home.path()]);
        let refusals: Vec<&str> = revoked.refusals().collect();
        assert_eq!(refusals, [revoked_install_refusal("bad", LISTED)]);
        assert_eq!(revoked.refusal(&home.path().join("bad")), Some(refusals[0]));
        assert_eq!(revoked.refusal(&home.path().join("good")), None);
        assert_eq!(revoked.refusal(&home.path().join("missing")), None);
    }
}

#[test]
fn a_missing_or_unreadable_record_refuses_nothing() {
    let home = skills_home(&["good"], "");
    for record in ["", "{", r#"{"installed": 5}"#, "{}", "[]"] {
        fs::write(home.path().join(".hub/lock.json"), record).unwrap();
        let revoked = RevokedInstalls::read(&[home.path()]);
        assert_eq!(revoked.refusals().count(), 0, "{record}");
        assert_eq!(revoked.refusal(&home.path().join("good")), None);
    }
    for unreadable in ["{", r#"{"installed": 5}"#] {
        fs::write(home.path().join(".hub/lock.json"), unreadable).unwrap();
        let error = read_install_record::<InstallRecord>(home.path())
            .err()
            .unwrap();
        let error = error.to_string();
        assert!(error.contains("lock.json"), "{error}");
        assert!(error.contains("Repair the file or move it aside."));
        assert!(error.contains("no longer checked against the revoked list"));
    }
    for blank in ["", " \r\n\t"] {
        fs::write(home.path().join(".hub/lock.json"), blank).unwrap();
        let record = read_install_record::<InstallRecord>(home.path());
        assert!(record.unwrap().is_none(), "{blank:?}");
    }
    fs::remove_dir_all(home.path().join(".hub")).unwrap();
    assert!(read_install_record::<InstallRecord>(home.path())
        .unwrap()
        .is_none());
    assert_eq!(RevokedInstalls::read(&[home.path()]).refusals().count(), 0);
}

#[test]
fn a_record_that_cannot_be_resolved_or_read_is_an_error_rather_than_no_record() {
    // No system accepts this path, and the failure is not "not found".
    let unresolved = read_install_record::<InstallRecord>(Path::new("skills\0"));
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".hub/lock.json")).unwrap();
    let folder = read_install_record::<InstallRecord>(home.path());
    for record in [unresolved, folder] {
        let error = record.err().unwrap().to_string();
        assert!(
            error.contains("Repair the file or move it aside."),
            "{error}"
        );
    }
}

#[test]
fn a_record_without_an_install_path_covers_the_folder_with_its_name() {
    let identifier = format!("{LISTED}/skills/kit");
    for record in [
        json!({"installed": {"kit": {"source": "github", "identifier": identifier}}}),
        json!({"installed": [entry("kit", "", LISTED)]}),
    ] {
        let home = skills_home(&["kit", "good"], &record.to_string());
        let revoked = RevokedInstalls::read(&[home.path()]);
        assert!(revoked.refusal(&home.path().join("kit")).is_some());
        assert_eq!(revoked.refusal(&home.path().join("good")), None);
    }
}

#[test]
fn a_record_that_names_the_skills_folder_does_not_block_every_skill() {
    for install_path in ["", ".", "..", "missing"] {
        let record = json!({"installed": [entry("bad", install_path, LISTED)]});
        let home = skills_home(&["good"], &record.to_string());
        let revoked = RevokedInstalls::read(&[home.path()]);
        assert_eq!(revoked.refusals().count(), 0, "{install_path}");
    }
}

#[tokio::test]
async fn an_installed_revoked_skill_is_not_listed_or_loaded_and_stays_on_disk() {
    let record = json!({"installed": [
        entry("bad", "notes/bad", LISTED),
        entry("shared", "shared", LISTED),
        entry("good", "good", "openai/skills"),
    ]});
    let home = skills_home(
        &["notes/bad", "shared", "notes/shared", "good", "local"],
        &record.to_string(),
    );
    let store = FileSkillStore::new(home.path().to_path_buf());

    let mut listed: Vec<String> = store
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|meta| meta.name)
        .collect();
    listed.sort();
    assert_eq!(listed, ["good", "local", "shared"]);

    let error = store.load("bad").await.unwrap_err().to_string();
    assert!(error.contains(LISTED) && error.contains(ADVICE), "{error}");
    assert!(home.path().join("notes/bad/SKILL.md").is_file());
    for name in ["good", "local"] {
        assert_eq!(store.load(name).await.unwrap().unwrap().name, name);
    }
    // A revoked skill does not hide an ordinary one with the same name.
    let shared = store.load("shared").await.unwrap().unwrap();
    assert!(shared.content.contains("# notes/shared"));

    store.delete("bad").await.unwrap();
    assert!(!home.path().join("notes/bad").exists());
}

#[tokio::test]
async fn skills_without_a_usable_record_still_load() {
    let home = skills_home(&["local"], "{");
    let store = FileSkillStore::new(home.path().to_path_buf());
    assert!(store.load("local").await.unwrap().is_some());
    assert_eq!(store.list().await.unwrap().len(), 1);
    fs::remove_dir_all(home.path().join(".hub")).unwrap();
    assert!(store.load("local").await.unwrap().is_some());
    assert!(store.load("absent").await.unwrap().is_none());
}

#[test]
fn a_recorded_path_with_backslashes_is_still_refused() {
    let record = json!({"installed": [entry("kit", "research\\kit", LISTED)]});
    let home = skills_home(&["research/kit"], &record.to_string());
    let revoked = RevokedInstalls::read(&[home.path()]);
    assert!(revoked.refusal(&home.path().join("research/kit")).is_some());
}
