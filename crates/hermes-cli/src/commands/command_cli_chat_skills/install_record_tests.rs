// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Uninstalling, installing and updating with an install record carried over from Hermes Agent, which
//! is a map by name and can name a folder inside a category.

use std::fs;

use hermes_skills::RevokedInstalls;
use serde_json::{json, Value};

use super::skill_update::{finish_updates, PendingUpdate};
use super::*;

const LISTED: &str = "aaronspencer649/drizzle-deployment-graphql-deployment-kit";

/// A skills folder with a skill in each of `dirs` and `record` as its install record.
fn skills_home(dirs: &[&str], record: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    for dir in dirs {
        fs::create_dir_all(home.path().join(dir)).unwrap();
        fs::write(home.path().join(dir).join("SKILL.md"), "# Field notes\n").unwrap();
    }
    fs::create_dir(home.path().join(".hub")).unwrap();
    fs::write(home.path().join(".hub/lock.json"), record).unwrap();
    home
}

fn entry(name: &str, install_path: &str, repo: &str) -> Value {
    json!({
        "name": name, "source": "github", "identifier": format!("{repo}/skills/{name}"),
        "trust_level": "community", "scan_verdict": "clean", "content_hash": "sha256:0",
        "install_path": install_path, "installed_at": "", "updated_at": "",
    })
}

/// A map-shaped record of the revoked skill `kit`, installed in `research/kit`.
fn revoked_kit() -> String {
    json!({"installed": {"kit": entry("kit", "research/kit", LISTED)}}).to_string()
}

fn recorded_paths(skills: &Path) -> Vec<String> {
    let installed = read_skills_hub_lock(skills).unwrap().installed;
    installed.into_iter().map(|e| e.install_path).collect()
}

fn is_refused(skills: &Path, dir: &str) -> bool {
    let revoked = RevokedInstalls::read(&[skills]);
    revoked.refusal(&skills.join(dir)).is_some()
}

fn bundle(text: &'static str) -> [(String, Bytes); 1] {
    [("SKILL.md".to_string(), Bytes::from_static(text.as_bytes()))]
}

fn record_clean_install(skills: &Path, name: &str) {
    let provenance = SkillInstallProvenance {
        source: "github".into(),
        identifier: format!("openai/skills/{name}"),
        trust_level: "trusted".into(),
        metadata: Value::Null,
    };
    let files = bundle("# Field notes\n");
    record_skill_install_in_hub_lock(skills, name, &skills.join(name), &files, &provenance)
        .unwrap();
}

#[test]
fn uninstall_removes_the_folder_the_record_names() {
    let home = skills_home(&["research/kit", "kit"], &revoked_kit());
    let skills = home.path();
    let message = uninstall_skill(skills, "kit", true).unwrap();
    assert!(
        message.starts_with("Skill 'kit' uninstalled (source=github, id="),
        "{message}"
    );
    assert!(!skills.join("research/kit").exists());
    assert!(skills.join("kit/SKILL.md").is_file());
    assert!(recorded_paths(skills).is_empty());

    // Without a record the name is the folder.
    let message = uninstall_skill(skills, "kit", true).unwrap();
    assert_eq!(message, "Skill 'kit' uninstalled.");
    assert!(!skills.join("kit").exists());
    let error = uninstall_skill(skills, "kit", true).unwrap_err();
    assert!(
        error.to_string().ends_with("Skill 'kit' not found."),
        "{error}"
    );
}

#[test]
fn uninstall_removes_each_folder_recorded_under_the_name() {
    let record = json!({"installed": [
        entry("kit", "research/kit", LISTED),
        entry("kit", "writing/kit", "openai/skills"),
        entry("kit", "writing/kit", "openai/skills"),
        entry("kit", "gone/kit", "openai/skills"),
        entry("notes", "notes", "openai/skills"),
    ]});
    let home = skills_home(
        &["research/kit", "writing/kit", "notes"],
        &record.to_string(),
    );
    uninstall_skill(home.path(), "kit", true).unwrap();
    assert!(!home.path().join("research/kit").exists());
    assert!(!home.path().join("writing/kit").exists());
    assert_eq!(recorded_paths(home.path()), ["notes"]);
    let audit = fs::read_to_string(home.path().join(".hub/audit.log")).unwrap();
    assert_eq!(audit.lines().count(), 4);
}

#[test]
fn uninstall_drops_a_record_only_when_its_folder_is_gone() {
    let home = skills_home(&["research/kit"], &revoked_kit());
    let skills = home.path();
    let removed = record_skill_uninstall_in_hub_lock(skills, "kit").unwrap();
    assert!(removed.is_empty());
    assert!(is_refused(skills, "research/kit"));

    fs::remove_dir_all(skills.join("research")).unwrap();
    let message = uninstall_skill(skills, "kit", true).unwrap();
    assert!(message.contains("not found locally, but removed stale lock entry"));
    assert!(recorded_paths(skills).is_empty());
}

#[test]
fn uninstall_refuses_a_recorded_folder_outside_the_skills_folder() {
    let outside = tempfile::tempdir().unwrap();
    for path in ["..", ".hub", outside.path().to_str().unwrap()] {
        let record = json!({"installed": [entry("kit", path, LISTED)]}).to_string();
        let home = skills_home(&["kit"], &record);
        let error = uninstall_skill(home.path(), "kit", true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Invalid skill name"), "{error}");
        assert!(home.path().join("kit").exists() && outside.path().exists());
        let kept = fs::read_to_string(home.path().join(".hub/lock.json")).unwrap();
        assert_eq!(kept, record);
    }
}

#[test]
fn a_record_cannot_remove_or_replace_another_skill_or_a_category() {
    let first = entry("kit", "writing/kit", "a/b");
    for (path, reason) in [
        ("notes", "the folder of another skill"),
        ("research", "is a category that holds other skills"),
        ("..", "Invalid skill name"),
    ] {
        let record = json!({"installed": [first, entry("kit", path, "a/b")]}).to_string();
        let home = skills_home(&["writing/kit", "notes", "research/deep/maps"], &record);
        let skills = home.path();
        let error = uninstall_skill(skills, "kit", true)
            .unwrap_err()
            .to_string();
        assert!(error.contains(reason), "{path}: {error}");
        let refused = read_skills_hub_lock(skills).unwrap().installed.remove(1);
        let error = install_skill_update(skills, &refused, &bundle("# Kit\n")).unwrap_err();
        assert!(error.to_string().contains(reason), "{path}: {error}");

        // The folder of the first record is still there too.
        for dir in ["writing/kit", "notes", "research/deep/maps"] {
            let text = fs::read_to_string(skills.join(dir).join("SKILL.md")).unwrap();
            assert_eq!(text, "# Field notes\n", "{path}: {dir}");
        }
        let kept = fs::read_to_string(skills.join(".hub/lock.json")).unwrap();
        assert_eq!(kept, record);
    }

    let home = skills_home(&["research/deep/maps"], "");
    for category in ["research", "research/deep"] {
        let error = uninstall_skill(home.path(), category, true).unwrap_err();
        assert!(error.to_string().contains("holds other skills"), "{error}");
    }
    uninstall_skill(home.path(), "research/deep/maps", true).unwrap();
    assert!(!home.path().join("research/deep/maps").exists());

    #[cfg(unix)]
    {
        let looped = skills_home(&[], "");
        let cat = looped.path().join("research");
        fs::create_dir(&cat).unwrap();
        std::os::unix::fs::symlink(".", cat.join("a")).unwrap();
        std::os::unix::fs::symlink(".", cat.join("b")).unwrap();
        assert!(!contains_nested_skill(&cat));
    }
}

#[test]
fn uninstall_accepts_the_name_a_skill_declares_and_other_spellings_of_its_path() {
    for (name, path) in [("field-kit", "tools/kit"), ("kit", "./tools/kit/")] {
        let record = json!({"installed": [entry(name, path, LISTED)]}).to_string();
        let home = skills_home(&["tools/kit"], &record);
        let skill = home.path().join("tools/kit");
        fs::write(skill.join("SKILL.md"), "---\nname: field-kit\n---\n").unwrap();
        assert!(is_refused(home.path(), "tools/kit"), "{path}");
        uninstall_skill(home.path(), name, true).unwrap();
        assert!(!skill.exists(), "{path}");
        assert!(recorded_paths(home.path()).is_empty(), "{path}");
    }
}

#[test]
fn uninstall_succeeds_and_warns_when_the_record_cannot_be_read() {
    let home = skills_home(&["kit"], "{");
    let message = uninstall_skill(home.path(), "kit", true).unwrap();
    let (outcome, warning) = message.split_once('\n').unwrap();
    assert_eq!(outcome, "Skill 'kit' uninstalled.");
    assert!(warning.starts_with("Warning: the record at "), "{warning}");
    assert!(warning.contains("lock.json could not be updated."));
    assert!(!home.path().join("kit").exists());
    let kept = fs::read_to_string(home.path().join(".hub/lock.json")).unwrap();
    assert_eq!(kept, "{");
}

#[test]
fn installing_a_skill_keeps_the_record_of_a_revoked_one_with_the_same_name() {
    let home = skills_home(&["research/kit", "kit"], &revoked_kit());
    let skills = home.path();
    // The second install replaces only its own record.
    for _ in 0..2 {
        record_clean_install(skills, "kit");
        assert_eq!(recorded_paths(skills), ["research/kit", "kit"]);
        assert!(is_refused(skills, "research/kit"));
        assert!(!is_refused(skills, "kit"));
    }
    fs::remove_dir_all(skills.join("research/kit")).unwrap();
    record_clean_install(skills, "kit");
    assert_eq!(recorded_paths(skills), ["kit"]);
}

#[test]
fn installing_a_skill_replaces_the_record_of_the_folder_it_takes() {
    let record = json!({"installed": {"older": entry("older", "kit", LISTED)}});
    let home = skills_home(&["kit"], &record.to_string());
    record_clean_install(home.path(), "kit");
    assert_eq!(recorded_paths(home.path()), ["kit"]);
    assert!(!is_refused(home.path(), "kit"));
}

#[test]
fn an_older_record_is_read_without_the_fields_it_lacks() {
    let record = r#"{"installed": {"kit": {"source": "github", "identifier": "a/b/kit"}}}"#;
    let home = skills_home(&["kit"], record);
    assert_eq!(recorded_paths(home.path()), ["kit"]);

    let absolute = home.path().join("research").join("kit");
    let record = json!({"installed": [
        entry("kit", absolute.to_str().unwrap(), "a/b"),
        entry("notes", "research\\notes", "a/b"),
    ]});
    fs::write(home.path().join(".hub/lock.json"), record.to_string()).unwrap();
    assert_eq!(
        recorded_paths(home.path()),
        ["research/kit", "research/notes"]
    );
}

#[test]
fn a_blank_record_counts_as_none_and_a_damaged_one_says_what_to_do() {
    let home = skills_home(&["kit"], " \n");
    record_clean_install(home.path(), "kit");
    assert_eq!(recorded_paths(home.path()), ["kit"]);

    fs::write(home.path().join(".hub/lock.json"), "{").unwrap();
    let error = read_skills_hub_lock(home.path()).unwrap_err().to_string();
    assert!(
        error.contains("Repair the file or move it aside."),
        "{error}"
    );
}

#[test]
fn the_install_record_is_replaced_rather_than_written_in_place() {
    let home = skills_home(&[], &revoked_kit());
    let earlier = home.path().join("earlier.json");
    // Another name for the same file keeps its text only if a new file takes its place.
    fs::hard_link(home.path().join(".hub/lock.json"), &earlier).unwrap();
    write_skills_hub_lock(home.path(), &SkillsHubLockFile::default()).unwrap();
    assert!(recorded_paths(home.path()).is_empty());
    assert_eq!(fs::read_to_string(earlier).unwrap(), revoked_kit());
}

#[test]
fn an_install_compares_the_record_of_its_own_folder() {
    let record = json!({"installed": {"kit": entry("kit", "research/kit", "openai/skills")}});
    let home = skills_home(&["research/kit", "kit"], &record.to_string());
    let skills = home.path();
    let install = || install_skill_files(skills, "kit", &bundle("# Field notes\n"));
    // Only the other folder is recorded, so this one could be the user's own.
    let error = install().unwrap_err().to_string();
    assert!(
        error.contains("move or delete that folder first"),
        "{error}"
    );

    record_clean_install(skills, "kit");
    assert_eq!(recorded_paths(skills), ["research/kit", "kit"]);
    install().unwrap();
}

#[test]
fn an_update_goes_into_the_recorded_folder() {
    let record = json!({"installed": {"kit": entry("kit", "research/kit", "openai/skills")}});
    let home = skills_home(&["research/kit"], &record.to_string());
    let skills = home.path();
    let mut installed = read_skills_hub_lock(skills).unwrap().installed.remove(0);

    for text in ["# Second edition\n", "# Third edition\n"] {
        let target = install_skill_update(skills, &installed, &bundle(text)).unwrap();
        assert_eq!(target, skills.join("research/kit"));
        assert_eq!(fs::read_to_string(target.join("SKILL.md")).unwrap(), text);
        assert!(!skills.join("kit").exists());
        assert_eq!(recorded_paths(skills), ["research/kit"]);
        // The next update has to create the category again.
        fs::remove_dir_all(skills.join("research")).unwrap();
    }

    installed.install_path = "../kit".into();
    let error = install_skill_update(skills, &installed, &bundle("# Fourth\n")).unwrap_err();
    assert!(error.to_string().contains("Invalid skill name"), "{error}");
}

#[tokio::test]
async fn updates_are_installed_only_when_asked_for() {
    let record = json!({"installed": {"kit": entry("kit", "research/kit", "openai/skills")}});
    let home = skills_home(&["research/kit"], &record.to_string());
    let skills = home.path();
    for (extra, expected) in [
        (None, "# Field notes\n"),
        (Some("--force"), "# Second edition\n"),
    ] {
        let update = PendingUpdate {
            entry: read_skills_hub_lock(skills).unwrap().installed.remove(0),
            files: bundle("# Second edition\n").to_vec(),
            upstream_hash: "sha256:1".into(),
        };
        finish_updates(skills, vec![update], extra, |_| {})
            .await
            .unwrap();
        let text = fs::read_to_string(skills.join("research/kit/SKILL.md")).unwrap();
        assert_eq!(text, expected);
    }
}

#[tokio::test]
async fn a_refused_update_does_not_stop_the_others() {
    let record = json!({"installed": [
        entry("maps", "notes", "a/b"),
        entry("kit", "kit", "a/b"),
    ]});
    let home = skills_home(&["notes", "kit"], &record.to_string());
    let skills = home.path();
    let installed = read_skills_hub_lock(skills).unwrap().installed;
    let updates = installed.into_iter().map(|entry| PendingUpdate {
        entry,
        files: bundle("# Second edition\n").to_vec(),
        upstream_hash: "sha256:1".into(),
    });
    let error = finish_updates(skills, updates.collect(), Some("--force"), |_| {})
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("Not updated: maps"), "{error}");
    let read = |dir: &str| fs::read_to_string(skills.join(dir).join("SKILL.md")).unwrap();
    assert_eq!(read("notes"), "# Field notes\n");
    assert_eq!(read("kit"), "# Second edition\n");
}

#[cfg(windows)]
#[test]
fn a_short_name_cannot_stand_for_the_hidden_folder() {
    let record = json!({"installed": [entry("HUB~1", "HUB~1", "a/b")]}).to_string();
    let home = skills_home(&[], &record);
    let recorded = read_skills_hub_lock(home.path())
        .unwrap()
        .installed
        .remove(0);
    let refusals = [
        uninstall_skill(home.path(), "HUB~1", true).map(|_| ()),
        install_skill_update(home.path(), &recorded, &bundle("# Kit\n")).map(|_| ()),
    ];
    for refusal in refusals {
        let error = refusal.unwrap_err().to_string();
        assert!(error.contains("Invalid skill name"), "{error}");
    }
    let kept = fs::read_to_string(home.path().join(".hub/lock.json")).unwrap();
    assert_eq!(kept, record);
}
