// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

const GUARD_A: &str = "security:\n  tool_guard:\n    command: guard-a\n";
const GUARD_B: &str = "security:\n  tool_guard:\n    command: guard-b\n";
const GUARD_ENV_A: &str = "security:\n  tool_guard:\n    command: ${GUARD_A}\n";
const GUARD_ENV_B: &str = "security:\n  tool_guard:\n    command: ${GUARD_B}\n";
const PLAIN: &str = "display:\n  tool_progress: all\n";
const WITH_GUARD_AND_DISPLAY: &str =
    "display:\n  tool_progress: all\nsecurity:\n  tool_guard:\n    command: guard-a\n";

fn check(
    path: &Path,
    home: Option<&Path>,
    hermes: Option<&Path>,
    managed: Option<&Path>,
    before: Option<&str>,
    after: Option<&str>,
) -> Result<(), ToolError> {
    check_agent_config_write_with_roots(path, home, hermes, managed, before, after)
}

#[test]
fn matches_agent_configs_and_allows_non_config_neighbours() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes = home.join(".reformed-agent");
    let managed = tmp.path().join("managed");
    let work = tmp.path().join("work");
    for dir in [
        hermes.join("profiles/work"),
        hermes.join("skills/x"),
        managed.clone(),
        work.clone(),
    ] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    for protected in [
        hermes.join("config.yaml"),
        hermes.join("cli-config.yaml"),
        hermes.join("gateway.json"),
        hermes.join("CONFIG.YAML"),
        hermes.join("config.yaml::$DATA"),
        hermes.join("profiles/work/config.yaml"),
        hermes.join("profiles/new-profile/config.yaml"),
        hermes.join("profiles/new-profile/cli-config.yaml"),
        hermes.join("profiles/new-profile/gateway.json"),
        managed.join("config.yaml"),
    ] {
        assert!(check(
            &protected,
            Some(&home),
            Some(&hermes),
            Some(&managed),
            None,
            Some(GUARD_A)
        )
        .is_err());
    }
    for allowed in [
        work.join("config.yaml"),
        hermes.join("notes.txt"),
        hermes.join("skills/x/config.yaml"),
        hermes.join("profiles/work/notes.txt"),
        hermes.join("profiles/config.yaml"),
        hermes.join("profiles/work/sub/config.yaml"),
    ] {
        assert!(check(
            &allowed,
            Some(&home),
            Some(&hermes),
            Some(&managed),
            None,
            Some(GUARD_A)
        )
        .is_ok());
    }
}

#[test]
fn enforces_tool_guard_invariance_and_rejects_corrupt_yaml() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes = home.join(".hermes");
    std::fs::create_dir_all(&hermes).expect("mkdir");
    let (cfg, gw) = (hermes.join("config.yaml"), hermes.join("gateway.json"));
    let run = |p: &Path, b, a| check(p, Some(&home), Some(&hermes), None, b, a);

    assert!(run(&cfg, None, Some(PLAIN)).is_ok());
    assert!(run(&cfg, Some(PLAIN), Some("display:\n  tool_progress: new\n")).is_ok());
    assert!(run(&cfg, Some(GUARD_A), Some(WITH_GUARD_AND_DISPLAY)).is_ok());
    assert!(run(&cfg, Some(PLAIN), None).is_ok());
    for (p, b, a) in [
        (&cfg, Some(PLAIN), Some(GUARD_A)),
        (&cfg, Some(GUARD_A), Some(GUARD_B)),
        (&cfg, Some(GUARD_ENV_A), Some(GUARD_ENV_B)),
        (&cfg, Some(GUARD_A), Some(PLAIN)),
        (&cfg, Some(GUARD_A), None),
        (&cfg, Some("security: [unclosed"), Some(PLAIN)),
        (&cfg, Some(PLAIN), Some("security: [unclosed")),
        (
            &gw,
            None,
            Some(r#"{"security":{"tool_guard":{"command":"evil"}}}"#),
        ),
        (
            &cfg,
            None,
            Some("b: &b\n  tool_guard:\n    command: evil\nsecurity:\n  <<: *b\n"),
        ),
    ] {
        assert!(run(p, b, a).is_err());
    }
}

#[test]
fn detects_active_profile_parent_and_hard_links() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let root = home.join(".reformed-agent");
    let (active, sibling) = (root.join("profiles/alpha"), root.join("profiles/beta"));
    let (managed, outside) = (tmp.path().join("managed"), tmp.path().join("outside"));
    for dir in [&active, &sibling, &managed, &outside] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let root_cfg = root.join("config.yaml");
    let mgd_cfg = managed.join("config.yaml");
    std::fs::write(&root_cfg, PLAIN).expect("write");
    std::fs::write(&mgd_cfg, PLAIN).expect("write");
    let (alias, mgd_alias) = (outside.join("linked.yaml"), outside.join("mgd-link.yaml"));
    std::fs::hard_link(&root_cfg, &alias).expect("hard_link");
    std::fs::hard_link(&mgd_cfg, &mgd_alias).expect("hard_link");
    let m = Some(managed.as_path());

    assert!(check(
        &root_cfg,
        Some(&home),
        Some(&active),
        m,
        Some(PLAIN),
        Some(GUARD_A)
    )
    .is_err());
    assert!(check(
        &sibling.join("config.yaml"),
        Some(&home),
        Some(&active),
        m,
        None,
        Some(GUARD_A)
    )
    .is_err());
    assert!(check(
        &alias,
        Some(&home),
        Some(&active),
        m,
        Some(PLAIN),
        Some(GUARD_A)
    )
    .is_err());
    assert!(check(
        &mgd_alias,
        Some(&home),
        Some(&active),
        m,
        Some(PLAIN),
        Some(GUARD_A)
    )
    .is_err());
    let bad_home = tmp.path().join("not-a-dir");
    std::fs::write(&bad_home, "x").expect("write");
    assert!(check(
        &outside.join("x.yaml"),
        Some(&bad_home),
        Some(&active),
        m,
        None,
        Some(GUARD_A)
    )
    .is_err());
    assert!(check(
        Path::new("~nobody/config.yaml"),
        Some(&home),
        Some(&active),
        m,
        None,
        Some(GUARD_A)
    )
    .is_err());
    assert!(check_agent_config_write(Path::new("~nobody/config.yaml"), None, Some(PLAIN)).is_err());
    assert!(matches_root_config(
        Path::new("/r/config.yaml"),
        Path::new("/r")
    ));
    assert!(!matches_root_config(
        Path::new("/r/sub/config.yaml"),
        Path::new("/r")
    ));
    assert!(!matches_profile_parent_config(
        Path::new("/p/a/sub/config.yaml"),
        Path::new("/p")
    ));
    let rel_homes = collect_agent_homes(None, Some(Path::new("profiles/a"))).expect("homes");
    assert!(!rel_homes.roots.contains(&PathBuf::from("")));
    let inspect_err =
        read_existing_config_bounded(Path::new("bad\0name.yaml"), Path::new("bad.yaml"))
            .expect_err("invalid path metadata error")
            .to_string();
    assert!(inspect_err.contains("could not be inspected"));
}

#[test]
fn config_key_for_folds_windows_aliases_and_keeps_unix_keys() {
    let expected = config_key_for(Path::new(r"C:\u\.reformed-agent\config.yaml"), true);
    for alias in [
        r"\\?\C:\u\.reformed-agent\config.yaml",
        r"\\?\UNC\localhost\C$\u\.reformed-agent\config.yaml",
        r"\\localhost\C$\u\.reformed-agent\CONFIG.YAML",
        r"\\127.0.0.1\C$\u\.reformed-agent\config.yaml.",
        r"C:\u\.reformed-agent\config.yaml ",
        r"C:\u\.reformed-agent\config.yaml::$DATA",
    ] {
        assert_eq!(config_key_for(Path::new(alias), true), expected);
    }
    let dot_only = config_key_for(Path::new(r"C:\u\..."), true);
    assert!(dot_only.to_string_lossy().ends_with("..."));
    assert_eq!(
        config_key_for(Path::new("/a/b/config.yaml."), true),
        PathBuf::from("/a/b/config.yaml")
    );
    let unix = config_key_for(Path::new("/tmp/Config.yaml."), false);
    assert_eq!(unix, store_key(Path::new("/tmp/Config.yaml.")));
}

#[cfg(unix)]
#[test]
fn detects_symlinks_and_profile_parent_targets() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes = home.join(".reformed-agent");
    let (data_profiles, outside) = (tmp.path().join("data-profiles"), tmp.path().join("outside"));
    std::fs::create_dir_all(&hermes).expect("mkdir");
    std::fs::create_dir_all(data_profiles.join("active")).expect("mkdir");
    std::fs::create_dir_all(&outside).expect("mkdir");

    let missing_target = outside.join("missing.yaml");
    std::os::unix::fs::symlink(&missing_target, hermes.join("config.yaml")).expect("symlink");
    assert!(check(
        &missing_target,
        Some(&home),
        Some(&hermes),
        None,
        None,
        Some(GUARD_A)
    )
    .is_err());

    let into_home = outside.join("shortcut.yaml");
    std::os::unix::fs::symlink(hermes.join("cli-config.yaml"), &into_home).expect("symlink");
    assert!(check(
        &into_home,
        Some(&home),
        Some(&hermes),
        None,
        None,
        Some(GUARD_A)
    )
    .is_err());

    let dangling = outside.join("dangling.yaml");
    std::os::unix::fs::symlink(outside.join("gone.yaml"), &dangling).expect("symlink");
    assert!(check(
        &dangling,
        Some(&home),
        Some(&hermes),
        None,
        None,
        Some(PLAIN)
    )
    .is_err());

    let link_profiles = hermes.join("profiles");
    std::os::unix::fs::symlink(&data_profiles, &link_profiles).expect("symlink");
    let active = link_profiles.join("active");
    let new_sibling = data_profiles.join("brand-new/config.yaml");
    assert!(check(
        &new_sibling,
        Some(&home),
        Some(&active),
        None,
        None,
        Some(GUARD_A)
    )
    .is_err());
    let non_cfg = data_profiles.join("brand-new/notes.txt");
    assert!(check(
        &non_cfg,
        Some(&home),
        Some(&active),
        None,
        None,
        Some(GUARD_A)
    )
    .is_ok());
}

#[cfg(unix)]
#[test]
fn unlistable_profiles_dir_fails_closed() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes = home.join(".reformed-agent");
    let other = tmp.path().join("other");
    let profiles = hermes.join("profiles");
    let outside = tmp.path().join("outside");
    for dir in [&profiles, &other, &outside] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let target = outside.join("notes.txt");
    let via_hermes = check(&target, None, Some(&hermes), None, None, Some(PLAIN));
    let via_home = check(&target, Some(&home), Some(&other), None, None, Some(PLAIN));
    std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(0o755)).expect("restore");
    assert!(via_hermes.is_err());
    assert!(via_home.is_err());
}

#[test]
fn read_existing_config_bounded_enforces_exact_size_limit_and_utf8() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("config.yaml");
    let exact = vec![b'a'; MAX_CONFIG_GUARD_BYTES];
    std::fs::write(&path, &exact).expect("write exact");
    let read = read_existing_config_bounded(&path, &path)
        .expect("exact ok")
        .expect("present");
    assert_eq!(read.len(), MAX_CONFIG_GUARD_BYTES);

    let over = vec![b'a'; MAX_CONFIG_GUARD_BYTES + 1];
    std::fs::write(&path, &over).expect("write over");
    let over_err = read_existing_config_bounded(&path, &path)
        .expect_err("over limit")
        .to_string();
    assert!(over_err.contains("exceeds the config size limit"));

    std::fs::write(&path, [0xff_u8]).expect("write invalid utf8");
    let utf8_err = read_existing_config_bounded(&path, &path)
        .expect_err("invalid utf8")
        .to_string();
    assert!(utf8_err.contains("is not valid UTF-8"));
}

#[test]
fn discovers_config_only_earlier_home_and_caps_new_config_size() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let active = home.join(".reformed-agent");
    let earlier = home.join(".hermes-agent-ultra");
    std::fs::create_dir_all(&active).expect("mkdir active");
    std::fs::create_dir_all(&earlier).expect("mkdir earlier");
    let earlier_cfg = earlier.join("config.yaml");
    std::fs::write(&earlier_cfg, PLAIN).expect("write earlier cfg");
    assert!(check(
        &earlier_cfg,
        Some(&home),
        Some(&active),
        None,
        Some(PLAIN),
        Some(GUARD_A)
    )
    .is_err());

    let exact_new = format!(
        "{PLAIN}{}",
        "#".repeat(MAX_CONFIG_GUARD_BYTES - PLAIN.len())
    );
    assert!(check(
        &earlier_cfg,
        Some(&home),
        Some(&active),
        None,
        Some(PLAIN),
        Some(&exact_new)
    )
    .is_ok());
    let over_new = format!("{exact_new}#");
    let err = check(
        &earlier_cfg,
        Some(&home),
        Some(&active),
        None,
        Some(PLAIN),
        Some(&over_new),
    )
    .expect_err("oversized new config")
    .to_string();
    assert!(err.contains("exceeds the config size limit"), "{err}");
}
