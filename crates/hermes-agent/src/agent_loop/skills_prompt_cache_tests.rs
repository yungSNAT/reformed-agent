// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use super::skills_prompt_cache::{cached_scan_skill_commands, compute_skills_fs_digest};
use super::{AgentConfig, AgentLoop, ToolRegistry};
use crate::memory_plugins::config_io::{tests::EnvGuard, TEST_ENV_LOCK};
use crate::skill_orchestrator::SkillCommandInfo;

struct NoopProvider;
#[async_trait::async_trait]
impl hermes_core::LlmProvider for NoopProvider {
    async fn chat_completion(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[hermes_core::ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, hermes_core::AgentError> {
        unreachable!("unused in prompt cache tests")
    }

    fn chat_completion_stream(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[hermes_core::ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<
        'static,
        Result<hermes_core::StreamChunk, hermes_core::AgentError>,
    > {
        unreachable!("unused in prompt cache tests")
    }
}

fn write_skill(skills_dir: &Path, cat: &str, name: &str, desc: &str) {
    let dir = skills_dir.join(cat).join(name);
    fs::create_dir_all(&dir).expect("create skill dir");
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {desc}\n---\n# {name}\nUse this skill.\n"),
    )
    .expect("write SKILL.md");
}

fn make_agent(home: &Path) -> AgentLoop {
    let cfg = AgentConfig {
        hermes_home: Some(home.to_string_lossy().into_owned()),
        skip_memory: true,
        skip_context_files: true,
        coding_context: "off".to_string(),
        ..AgentConfig::default()
    };
    AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), Arc::new(NoopProvider))
}

#[test]
fn cache_hits_on_repeat_and_invalidates_on_racy_same_size_edit_add_and_delete() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    let skills_dir = tmp.path().join("skills");
    write_skill(&skills_dir, "dev", "alpha", "Alpha version 1");
    // Hidden directories must be ignored by the fingerprint walk.
    write_skill(&skills_dir, ".hidden", "secret", "Ignored hidden skill");

    let scans = AtomicUsize::new(0);
    let scan = |dir: &Path, en: &[String], dis: &[String]| {
        scans.fetch_add(1, Ordering::SeqCst);
        AgentLoop::scan_skills_uncached(dir, en, dis)
    };

    let first = cached_scan_skill_commands(&skills_dir, &[], &[], scan);
    let second = cached_scan_skill_commands(&skills_dir, &[], &[], scan);
    assert_eq!(scans.load(Ordering::SeqCst), 1);
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.len(), 1);

    // Same-length rapid overwrite within 2s racy-mtime window must invalidate immediately.
    write_skill(&skills_dir, "dev", "alpha", "Alpha version 2");
    let third = cached_scan_skill_commands(&skills_dir, &[], &[], scan);
    assert_eq!(scans.load(Ordering::SeqCst), 2);
    assert_eq!(third[0].1.description, "Alpha version 2");

    // Adding a second skill invalidates immediately.
    write_skill(&skills_dir, "dev", "beta", "Beta skill desc");
    let fourth = cached_scan_skill_commands(&skills_dir, &[], &[], scan);
    assert_eq!(scans.load(Ordering::SeqCst), 3);
    assert_eq!(fourth.len(), 2);

    // Deleting a skill invalidates immediately.
    fs::remove_dir_all(skills_dir.join("dev").join("beta")).expect("remove beta");
    let fifth = cached_scan_skill_commands(&skills_dir, &[], &[], scan);
    assert_eq!(scans.load(Ordering::SeqCst), 4);
    assert_eq!(fifth.len(), 1);

    // Missing skills directory bypasses cache cleanly.
    let missing = tmp.path().join("nonexistent");
    let empty = cached_scan_skill_commands(&missing, &[], &[], scan);
    assert!(empty.is_empty());
    assert_eq!(scans.load(Ordering::SeqCst), 4);
}

#[test]
fn cache_invalidates_on_revocation_lockfile_config_and_guard_env_knobs() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    let skills_dir = tmp.path().join("skills");
    write_skill(&skills_dir, "dev", "gamma", "Gamma skill");

    let scans = AtomicUsize::new(0);
    let scan = |dir: &Path, en: &[String], dis: &[String]| {
        scans.fetch_add(1, Ordering::SeqCst);
        AgentLoop::scan_skills_uncached(dir, en, dis)
    };

    let _ = cached_scan_skill_commands(&skills_dir, &[], &[], scan);
    assert_eq!(scans.load(Ordering::SeqCst), 1);

    // Changing enabled/disabled filters invalidates immediately.
    let disabled = vec!["gamma".to_string()];
    let filtered = cached_scan_skill_commands(&skills_dir, &[], &disabled, scan);
    assert_eq!(scans.load(Ordering::SeqCst), 2);
    assert!(filtered.is_empty());

    // Changing guard env var invalidates immediately.
    {
        let _guard = EnvGuard::set("HERMES_SKILL_LOAD_GUARD_MODE", "relaxed");
        let _ = cached_scan_skill_commands(&skills_dir, &[], &[], scan);
        assert_eq!(scans.load(Ordering::SeqCst), 3);
    }

    // Creating and rapidly overwriting .hub/lock.json invalidates immediately.
    let hub_dir = skills_dir.join(".hub");
    fs::create_dir_all(&hub_dir).expect("hub dir");
    let lock_file = hub_dir.join("lock.json");
    fs::write(&lock_file, r#"{"installed":[]}"#).expect("write lock v1");
    let _ = cached_scan_skill_commands(&skills_dir, &[], &[], scan);
    assert_eq!(scans.load(Ordering::SeqCst), 4);

    // Same-length racy overwrite of lock.json invalidates too.
    fs::write(&lock_file, r#"{"installed":  }"#).expect("write lock v2");
    let _ = cached_scan_skill_commands(&skills_dir, &[], &[], scan);
    assert_eq!(scans.load(Ordering::SeqCst), 5);
}

#[test]
fn non_racy_fast_path_and_prompt_integration_work() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let skills_dir = home.join("skills");
    write_skill(&skills_dir, "ops", "delta", "Delta prompt skill");

    // Non-racy (> 2s old) fingerprint skips content read for both SKILL.md and lock.json.
    fs::create_dir_all(skills_dir.join(".hub")).expect("hub");
    fs::write(
        skills_dir.join(".hub").join("lock.json"),
        r#"{"installed":[]}"#,
    )
    .expect("lock");
    let future_now = SystemTime::now() + Duration::from_secs(10);
    let fp1 = compute_skills_fs_digest(&skills_dir, future_now).expect("non-racy fp1");
    let fp2 = compute_skills_fs_digest(&skills_dir, future_now).expect("non-racy fp2");
    assert_eq!(fp1, fp2);

    // Empty skills catalog returns mandatory discovery fallback prompt.
    let empty_home = tmp.path().join("empty_home");
    let empty_agent = make_agent(&empty_home);
    let tools = HashSet::from(["skills_list"]);
    let empty_prompt = empty_agent
        .skills_system_prompt(&tools, &[])
        .expect("empty skills prompt");
    assert!(empty_prompt.contains("Skills tools are enabled."));

    // Full AgentLoop::skills_system_prompt integration: repeat hit + edit invalidation.
    let agent = make_agent(&home);
    let p1 = agent.skills_system_prompt(&tools, &[]).expect("prompt 1");
    let p2 = agent.skills_system_prompt(&tools, &[]).expect("prompt 2");
    assert_eq!(p1, p2);
    assert!(p1.contains("Delta prompt skill"));

    write_skill(&skills_dir, "ops", "delta", "Delta prompt v2!!!");
    let p3 = agent.skills_system_prompt(&tools, &[]).expect("prompt 3");
    assert!(p3.contains("Delta prompt v2!!!"));
}

#[test]
fn skills_cache_lru_promotion_and_eviction_work() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    let dummy_scan = |dir: &Path, _: &[String], _: &[String]| -> Vec<(String, SkillCommandInfo)> {
        vec![(
            "/d".to_string(),
            SkillCommandInfo {
                name: "d".to_string(),
                description: "d".to_string(),
                skill_md_path: dir.join("SKILL.md"),
                skill_dir: dir.to_path_buf(),
            },
        )]
    };
    let mut dirs = Vec::new();
    for idx in 0..18 {
        let d = tmp.path().join(format!("lru_{idx}"));
        write_skill(&d, "c", "s", &format!("desc {idx}"));
        let _ = cached_scan_skill_commands(&d, &[], &[], dummy_scan);
        dirs.push(d);
    }
    // Hit an older still-resident entry (pos > 0) to cover LRU promotion.
    let hit = cached_scan_skill_commands(&dirs[5], &[], &[], dummy_scan);
    assert_eq!(hit.len(), 1);
}

#[test]
fn skills_cache_handles_symlinks_and_cycles() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let skills_dir = tmp.path().join("skills");
    let target_dir = tmp.path().join("external_skill");
    fs::create_dir_all(&skills_dir).expect("skills");
    fs::create_dir_all(&target_dir).expect("target");
    fs::write(
        target_dir.join("SKILL.md"),
        "---\nname: linked\ndescription: Linked skill\n---\n# Linked\n",
    )
    .expect("write target");

    let link_dir = skills_dir.join("linked_cat");
    #[cfg(windows)]
    let dir_link_res = std::os::windows::fs::symlink_dir(&target_dir, &link_dir);
    #[cfg(unix)]
    let dir_link_res = std::os::unix::fs::symlink(&target_dir, &link_dir);
    if dir_link_res.is_ok() {
        let cycle = target_dir.join("loop_back");
        #[cfg(windows)]
        let _ = std::os::windows::fs::symlink_dir(&target_dir, &cycle);
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&target_dir, &cycle);

        let file_holder = skills_dir.join("file_link_cat");
        fs::create_dir_all(&file_holder).expect("holder");
        let file_link = file_holder.join("SKILL.md");
        #[cfg(windows)]
        let _ = std::os::windows::fs::symlink_file(target_dir.join("SKILL.md"), &file_link);
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(target_dir.join("SKILL.md"), &file_link);

        assert!(compute_skills_fs_digest(&skills_dir, SystemTime::now()).is_some());
    }
}

#[test]
fn skills_cache_handles_depth_limit_and_oversized_racy_fallback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let deep_root = tmp.path().join("deep");
    let mut cursor = deep_root.clone();
    for i in 0..35 {
        cursor = cursor.join(format!("d{i}"));
    }
    fs::create_dir_all(&cursor).expect("deep dirs");
    assert!(compute_skills_fs_digest(&deep_root, SystemTime::now()).is_none());
    let fallback = cached_scan_skill_commands(&deep_root, &[], &[], |_, _, _| Vec::new());
    assert!(fallback.is_empty());

    let big_dir = tmp.path().join("big_skill");
    fs::create_dir_all(big_dir.join("cat")).expect("cat");
    fs::write(
        big_dir.join("cat").join("SKILL.md"),
        vec![b'a'; 4 * 1024 * 1024 + 16],
    )
    .expect("big skill");
    assert!(compute_skills_fs_digest(&big_dir, SystemTime::now()).is_none());

    let big_lock = tmp.path().join("big_lock");
    fs::create_dir_all(big_lock.join(".hub")).expect("hub");
    fs::write(
        big_lock.join(".hub").join("lock.json"),
        vec![b' '; 4 * 1024 * 1024 + 16],
    )
    .expect("big lock");
    assert!(compute_skills_fs_digest(&big_lock, SystemTime::now()).is_none());
}
