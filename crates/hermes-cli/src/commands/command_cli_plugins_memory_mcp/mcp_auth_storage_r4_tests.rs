use std::fs;

use hermes_core::AgentError;

use super::storage::{
    next_lock_generation, parse_lock_generation, stage_temp_bytes_at, with_mcp_config_lock_in,
    StagedTempGuard, MAX_LOCK_GEN_BYTES, MCP_AUTH_STAGE_DIR, MCP_CONFIG_LOCK_FILENAME,
};
use super::MCP_AUTH_FILENAME;

#[test]
fn staged_temp_guard_in_slot_removes_file_and_slot_on_drop_and_preserves_disarmed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let armed_slot = dir.path().join("armed-slot");
    let armed_file = armed_slot.join(MCP_AUTH_FILENAME);
    fs::create_dir(&armed_slot).expect("mkdir armed slot");
    fs::write(&armed_file, b"secret").expect("write armed file");
    {
        let _guard = StagedTempGuard::new(armed_file.clone(), Some(armed_slot.clone()));
    }
    assert!(!armed_file.exists(), "armed file must be deleted on drop");
    assert!(
        !armed_slot.exists(),
        "armed slot dir must be removed on drop"
    );

    let disarmed_slot = dir.path().join("disarmed-slot");
    let disarmed_file = disarmed_slot.join(MCP_AUTH_FILENAME);
    let moved_target = dir.path().join(MCP_AUTH_FILENAME);
    fs::create_dir(&disarmed_slot).expect("mkdir disarmed slot");
    fs::write(&disarmed_file, b"keep").expect("write disarmed file");
    {
        let mut guard = StagedTempGuard::new(disarmed_file.clone(), Some(disarmed_slot.clone()));
        fs::rename(&disarmed_file, &moved_target).expect("rename out of slot");
        guard.disarm();
    }
    assert!(moved_target.exists(), "renamed auth target must remain");
    assert!(
        !disarmed_slot.exists(),
        "empty slot dir must be removed on drop"
    );
}

#[test]
fn stage_temp_bytes_at_rejects_occupied_slot_and_cleans_up_staged_bytes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let stage_dir = dir.path().join(MCP_AUTH_STAGE_DIR);
    hermes_config::create_dir_owner_only(&stage_dir).expect("create owner-only stage dir");

    let occupied = stage_dir.join(".mcp_auth.json.tmp.occupied");
    fs::write(&occupied, b"keep-me").expect("plant occupied file");
    let err = stage_temp_bytes_at(
        &stage_dir,
        ".mcp_auth.json.tmp.occupied",
        MCP_AUTH_FILENAME,
        b"{}",
    )
    .err()
    .expect("occupied staging slot must be rejected");
    assert!(matches!(err, AgentError::Io(_)), "expected Io error: {err}");
    assert_eq!(fs::read(&occupied).expect("read occupied"), b"keep-me");

    let (staged_path, guard) = stage_temp_bytes_at(
        &stage_dir,
        ".mcp_auth.json.tmp.fresh",
        MCP_AUTH_FILENAME,
        b"{\"ok\":1}",
    )
    .expect("fresh staging slot succeeds");
    assert_eq!(fs::read(&staged_path).expect("read staged"), b"{\"ok\":1}");
    let slot_dir = staged_path.parent().expect("slot parent").to_path_buf();
    drop(guard);
    assert!(!staged_path.exists(), "staged file cleaned on drop");
    assert!(!slot_dir.exists(), "slot dir cleaned on drop");
}

#[cfg(unix)]
#[test]
fn stage_temp_bytes_at_rejects_planted_leaf_symlink_without_modifying_target() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().expect("tempdir");
    let stage_dir = dir.path().join(MCP_AUTH_STAGE_DIR);
    hermes_config::create_dir_owner_only(&stage_dir).expect("create stage dir");

    let outside = dir.path().join("outside.txt");
    fs::write(&outside, b"untouched").expect("write outside");
    let planted = stage_dir.join(".mcp_auth.json.tmp.symlink");
    symlink(&outside, &planted).expect("plant leaf symlink");

    let err = stage_temp_bytes_at(
        &stage_dir,
        ".mcp_auth.json.tmp.symlink",
        MCP_AUTH_FILENAME,
        b"{}",
    )
    .err()
    .expect("planted leaf symlink must be rejected");
    assert!(matches!(err, AgentError::Io(_)), "expected Io error: {err}");
    assert_eq!(
        fs::read(&outside).expect("read outside"),
        b"untouched",
        "symlink target must never be overwritten"
    );
}

#[test]
fn config_lock_generation_helpers_enforce_bounds_and_overflow() {
    assert_eq!(parse_lock_generation("").expect("empty"), 0);
    assert_eq!(parse_lock_generation("  \n").expect("blank"), 0);
    assert_eq!(parse_lock_generation("0").expect("zero"), 0);
    assert_eq!(parse_lock_generation("42\n").expect("forty-two"), 42);
    let exact_limit = " ".repeat(MAX_LOCK_GEN_BYTES as usize);
    assert_eq!(parse_lock_generation(&exact_limit).expect("exact limit"), 0);
    let over_limit = " ".repeat(MAX_LOCK_GEN_BYTES as usize + 1);
    assert!(parse_lock_generation(&over_limit).is_err());
    assert!(parse_lock_generation("not-a-number").is_err());
    assert!(parse_lock_generation("-1").is_err());

    assert_eq!(next_lock_generation(0).expect("0->1"), 1);
    assert_eq!(next_lock_generation(1).expect("1->2"), 2);
    assert!(next_lock_generation(u64::MAX).is_err());
}

#[test]
fn config_lock_tracks_monotonic_generation_and_rejects_corrupt_or_bad_targets() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lock_path = dir.path().join(MCP_CONFIG_LOCK_FILENAME);

    let (g0, g1, g2) = with_mcp_config_lock_in(dir.path(), |lock| {
        let a = lock.read_generation()?;
        let b = lock.bump_generation()?;
        let c = lock.bump_generation()?;
        Ok((a, b, c))
    })
    .expect("initial lock and bumps");
    assert_eq!((g0, g1, g2), (0, 1, 2));

    let persisted = with_mcp_config_lock_in(dir.path(), |lock| lock.read_generation())
        .expect("read persisted gen");
    assert_eq!(persisted, 2);

    fs::write(&lock_path, " ".repeat(MAX_LOCK_GEN_BYTES as usize + 1)).expect("write oversized");
    assert!(with_mcp_config_lock_in(dir.path(), |lock| lock.read_generation()).is_err());

    fs::write(&lock_path, "corrupt").expect("write corrupt");
    assert!(with_mcp_config_lock_in(dir.path(), |lock| lock.read_generation()).is_err());

    fs::write(&lock_path, format!("{}\n", u64::MAX)).expect("write max");
    assert_eq!(
        with_mcp_config_lock_in(dir.path(), |lock| lock.read_generation()).expect("read max"),
        u64::MAX
    );
    assert!(with_mcp_config_lock_in(dir.path(), |lock| lock.bump_generation()).is_err());

    fs::remove_file(&lock_path).expect("rm lock");
    fs::create_dir(&lock_path).expect("dir as lock");
    assert!(with_mcp_config_lock_in(dir.path(), |lock| lock.read_generation()).is_err());
    assert!(with_mcp_config_lock_in(&dir.path().join("missing"), |_| Ok(())).is_err());
    let file_root = dir.path().join("file_root");
    fs::write(&file_root, b"x").expect("file root");
    assert!(with_mcp_config_lock_in(&file_root, |_| Ok(())).is_err());
}

#[cfg(unix)]
#[test]
fn config_lock_refuses_symlink_lock_file_without_modifying_target() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().expect("tempdir");
    let outside = dir.path().join("outside.txt");
    fs::write(&outside, b"keep").expect("write outside");
    symlink(&outside, dir.path().join(MCP_CONFIG_LOCK_FILENAME)).expect("symlink lock");

    let err = with_mcp_config_lock_in(dir.path(), |lock| lock.bump_generation())
        .expect_err("symlinked config lock must be rejected");
    assert!(matches!(err, AgentError::Io(_)), "expected Io error: {err}");
    assert_eq!(fs::read(&outside).expect("outside"), b"keep");
}
