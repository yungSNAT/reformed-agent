// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use hermes_cli::commands::handle_cli_skills;
use std::ffi::OsString;
use std::path::Path;

const SKILL_CONFIG_CAP: usize = 256 * 1024;

struct EnvReset {
    prev_home: Option<OsString>,
    prev_bypass: Option<OsString>,
}

impl EnvReset {
    fn enter(home: &Path) -> Self {
        let prev_home = std::env::var_os("HERMES_HOME");
        let prev_bypass = std::env::var_os("HERMES_SKILLS_TIER_BYPASS");
        std::env::set_var("HERMES_HOME", home);
        std::env::set_var("HERMES_SKILLS_TIER_BYPASS", "1");
        Self {
            prev_home,
            prev_bypass,
        }
    }
}

impl Drop for EnvReset {
    fn drop(&mut self) {
        match self.prev_home.take() {
            Some(val) => std::env::set_var("HERMES_HOME", val),
            None => std::env::remove_var("HERMES_HOME"),
        }
        match self.prev_bypass.take() {
            Some(val) => std::env::set_var("HERMES_SKILLS_TIER_BYPASS", val),
            None => std::env::remove_var("HERMES_SKILLS_TIER_BYPASS"),
        }
    }
}

#[cfg(unix)]
fn plant_link(link: &Path, target: &Path) {
    std::os::unix::fs::symlink(target, link).expect("create symlink");
}

#[cfg(windows)]
fn plant_link(link: &Path, target: &Path) {
    let shell = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());
    let res = std::process::Command::new(shell)
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("create junction");
    assert!(res.status.success(), "mklink /J failed: {res:?}");
}

fn prepare_skill_fixture(root: &Path) {
    let skills = root.join("skills");
    let safe_skill = skills.join("demo-skill");
    std::fs::create_dir_all(&safe_skill).expect("create demo-skill dir");
    std::fs::write(safe_skill.join("SKILL.md"), "# Demo\n").expect("write SKILL.md");

    let outside = root.join("outside-target");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    std::fs::write(outside.join("config.json"), r#"{"secret":"keep"}"#)
        .expect("write outside config");
    plant_link(&skills.join("linked-skill"), &outside);

    let linked_cfg_skill = skills.join("linked-cfg-skill");
    std::fs::create_dir_all(&linked_cfg_skill).expect("create linked-cfg-skill");
    plant_link(&linked_cfg_skill.join("config.json"), &outside);

    let huge_skill = skills.join("huge-skill");
    std::fs::create_dir_all(&huge_skill).expect("create huge-skill");
    std::fs::write(
        huge_skill.join("config.json"),
        vec![b' '; SKILL_CONFIG_CAP + 1],
    )
    .expect("write oversized config.json");

    let corrupt_skill = skills.join("corrupt-skill");
    std::fs::create_dir_all(&corrupt_skill).expect("create corrupt-skill");
    std::fs::write(corrupt_skill.join("config.json"), "{bad json")
        .expect("write corrupt config.json");

    let hardlink_skill = skills.join("hardlink-skill");
    std::fs::create_dir_all(&hardlink_skill).expect("create hardlink-skill");
    let cfg = hardlink_skill.join("config.json");
    std::fs::write(&cfg, "{}").expect("write hardlink config.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o640))
            .expect("set group-readable mode for hard-link guard test");
    }
    std::fs::hard_link(&cfg, hardlink_skill.join("alias.json")).expect("create hard link alias");
}

fn verify_demo_config(root: &Path) {
    let cfg = root.join("skills").join("demo-skill").join("config.json");
    let raw = std::fs::read_to_string(&cfg).expect("read demo config.json");
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("parse demo config.json");
    assert_eq!(parsed["mode"], "fast");
    assert_eq!(parsed["region"], "au=syd");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cfg)
            .expect("stat demo config.json")
            .permissions()
            .mode();
        assert_eq!(mode & 0o177, 0, "group/other/exec bits must be 0: {mode:o}");
        assert_eq!(mode & 0o600, 0o600, "owner rw bits must be set: {mode:o}");
    }

    let outside = std::fs::read_to_string(root.join("outside-target").join("config.json"))
        .expect("read outside config.json");
    assert_eq!(outside, r#"{"secret":"keep"}"#);
}

async fn run_skills_cfg(
    name: Option<&str>,
    extra: Option<&str>,
) -> Result<(), hermes_core::AgentError> {
    handle_cli_skills(
        Some("config".into()),
        name.map(Into::into),
        extra.map(Into::into),
        false,
        false,
        false,
    )
    .await
}

async fn assert_skills_config_rejections() {
    let missing_name = run_skills_cfg(None, None)
        .await
        .expect_err("missing skill name must fail");
    assert!(
        missing_name.to_string().contains("Missing skill name"),
        "{missing_name}"
    );

    for bad in ["../outside-target", "..", "/etc", "linked-skill"] {
        let err = run_skills_cfg(Some(bad), Some("k=v"))
            .await
            .expect_err("unconfined skill name must fail");
        assert!(
            err.to_string().contains("Invalid or unconfined"),
            "{bad}: {err}"
        );
    }

    let linked_cfg = run_skills_cfg(Some("linked-cfg-skill"), None)
        .await
        .expect_err("symlinked config.json must fail");
    assert!(
        linked_cfg.to_string().contains("Invalid skill config path"),
        "{linked_cfg}"
    );

    let no_dir = run_skills_cfg(Some("missing-skill"), Some("k=v"))
        .await
        .expect_err("setting a key for a skill with no folder must fail");
    assert!(
        no_dir.to_string().contains("No skill directory"),
        "{no_dir}"
    );

    let huge_err = run_skills_cfg(Some("huge-skill"), None)
        .await
        .expect_err("oversized config.json must fail");
    assert!(
        huge_err.to_string().contains("exceeds maximum size"),
        "{huge_err}"
    );

    let hardlink_err = run_skills_cfg(Some("hardlink-skill"), Some("k=v"))
        .await
        .expect_err("hard-linked config.json write must fail");
    assert!(!hardlink_err.to_string().is_empty());
}

async fn assert_skills_config_roundtrip() {
    run_skills_cfg(Some("missing-skill"), None)
        .await
        .expect("show for a skill with no folder reports no config");
    run_skills_cfg(Some("missing-skill"), Some("mode"))
        .await
        .expect("get for a skill with no folder reports no config");
    run_skills_cfg(Some("demo-skill"), None)
        .await
        .expect("show absent config succeeds");
    run_skills_cfg(Some("demo-skill"), Some("mode"))
        .await
        .expect("get absent config succeeds");
    run_skills_cfg(Some("demo-skill"), Some("mode=fast"))
        .await
        .expect("set initial key succeeds");
    run_skills_cfg(Some("demo-skill"), Some("region=au=syd"))
        .await
        .expect("set second key preserves existing json");
    run_skills_cfg(Some("demo-skill"), Some("mode"))
        .await
        .expect("get existing key succeeds");
    run_skills_cfg(Some("demo-skill"), Some("missing_key"))
        .await
        .expect("get unknown key succeeds");
    run_skills_cfg(Some("demo-skill"), None)
        .await
        .expect("show existing config succeeds");
    run_skills_cfg(Some("corrupt-skill"), Some("mode"))
        .await
        .expect("get on corrupt json falls back cleanly");
}

#[tokio::test]
async fn skills_config_confines_paths_bounds_reads_and_writes_owner_only() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let root = dir.path();
    prepare_skill_fixture(root);
    let _env = EnvReset::enter(root);

    assert_skills_config_rejections().await;
    assert_skills_config_roundtrip().await;
    verify_demo_config(root);

    let empty = tempfile::tempdir().expect("create home without skills dir");
    let _empty_env = EnvReset::enter(empty.path());
    run_skills_cfg(Some("demo-skill"), None)
        .await
        .expect("no skills folder reports no config, not an invalid name");
    let no_skills = run_skills_cfg(Some("demo-skill"), Some("k=v"))
        .await
        .expect_err("setting a key with no skills folder must fail");
    assert!(
        no_skills.to_string().contains("No skill directory"),
        "{no_skills}"
    );
    assert!(!empty.path().join("skills").exists());
}
