use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::{
    canonicalize_or_absolute, expand_home_path, file_is_recently_produced,
    media_delivery_denied_paths, parse_media_allow_roots, parse_recency_window, parse_truthy_flag,
    path_under_denied_prefix, strip_model_path_wrapping, truthy_env, validate_media_delivery_path,
    validate_media_delivery_path_with_policy, MediaDeliveryPolicy,
    MEDIA_DELIVERY_DENIED_HERMES_FILES, MEDIA_DELIVERY_DENIED_HOME_SUBPATHS,
    MEDIA_DELIVERY_TRUST_RECENT_DEFAULT_SECONDS,
};

#[test]
fn environment_policy_keeps_profile_caches_and_recent_window() {
    if crate::test_child::run_isolated_in_module(
        module_path!(),
        "environment_policy_keeps_profile_caches_and_recent_window",
    ) {
        return;
    }
    env::set_var(super::MEDIA_DELIVERY_TRUST_RECENT_ENV, "yes");
    env::set_var(super::MEDIA_DELIVERY_TRUST_RECENT_SECONDS_ENV, "42.5");
    env::remove_var(super::MEDIA_DELIVERY_ALLOW_DIRS_ENV);
    let policy = MediaDeliveryPolicy::from_env();
    assert_eq!(policy.recent_window, Duration::from_secs_f64(42.5));
    for cache in ["image_cache", "browser_screenshots", "cache/documents"] {
        assert!(policy
            .allowed_roots
            .contains(&policy.hermes_home.join(cache)));
    }
    assert!(!policy.allowed_roots.contains(&policy.hermes_home));
}

struct PolicyFixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    hermes_home: PathBuf,
    hermes_root: PathBuf,
}

impl PolicyFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("create temp fixture dir");
        let home = tmp.path().join("home");
        let hermes_home = home.join(".reformed-agent");
        let hermes_root = home.join(".hermes");
        fs::create_dir_all(&hermes_home).expect("create hermes_home");
        fs::create_dir_all(&hermes_root).expect("create hermes_root");
        Self {
            _tmp: tmp,
            home,
            hermes_home,
            hermes_root,
        }
    }

    fn write_file(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let target = self.home.join(relative);
        let parent = target.parent().expect("fixture file has parent dir");
        fs::create_dir_all(parent).expect("create parent dir");
        fs::write(&target, bytes).expect("write fixture file");
        target
    }

    fn policy(&self, denied_prefixes: Vec<PathBuf>) -> MediaDeliveryPolicy {
        MediaDeliveryPolicy {
            home: Some(self.home.clone()),
            hermes_home: self.hermes_home.clone(),
            hermes_root: Some(self.hermes_root.clone()),
            allowed_roots: Vec::new(),
            denied_prefixes,
            strict_mode: false,
            recent_window: Duration::from_secs(MEDIA_DELIVERY_TRUST_RECENT_DEFAULT_SECONDS),
        }
    }
}

#[test]
fn media_delivery_accepts_running_users_home_deliverable_when_home_prefix_denied() {
    let fixture = PolicyFixture::new();
    let doc = fixture.write_file("work/proposal.docx", b"PK\x03\x04");
    let policy = fixture.policy(vec![fixture.home.clone()]);

    assert_eq!(
        validate_media_delivery_path_with_policy(&doc.to_string_lossy(), &policy),
        Some(fs::canonicalize(&doc).expect("canonicalize deliverable"))
    );
}

#[test]
fn media_delivery_blocks_home_credential_subdir_under_home_exception() {
    let fixture = PolicyFixture::new();
    let key = fixture.write_file(".ssh/id_rsa", b"fixture-marker");
    let policy = fixture.policy(vec![fixture.home.clone()]);

    assert!(
        validate_media_delivery_path_with_policy(&key.to_string_lossy(), &policy).is_none(),
        "ssh private key path must remain denied even when home prefix is exempted"
    );
}

#[test]
fn allowed_home_does_not_override_credential_exclusions() {
    let fixture = PolicyFixture::new();
    let protected = fixture.write_file(".codex/auth.json", b"fixture-marker");
    let report = fixture.write_file("work/report.txt", b"report");
    let mut policy = fixture.policy(Vec::new());
    policy.allowed_roots.push(fixture.home.clone());
    policy.recent_window = Duration::ZERO;
    for strict in [false, true] {
        policy.strict_mode = strict;
        assert!(
            validate_media_delivery_path_with_policy(&protected.to_string_lossy(), &policy)
                .is_none()
        );
        assert!(
            validate_media_delivery_path_with_policy(&report.to_string_lossy(), &policy).is_some()
        );
    }
}

#[test]
fn media_delivery_blocks_expanded_home_credential_subpaths_and_dotfiles() {
    let fixture = PolicyFixture::new();
    let policy = fixture.policy(vec![fixture.home.clone()]);

    let denied_relative_files = [
        ".claude/settings.json",
        ".claude/nested/state.json",
        ".claude.json",
        ".codex/config.toml",
        ".codex/auth.json",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".git-credentials",
    ];
    for rel in denied_relative_files {
        let path = fixture.write_file(rel, b"fixture-marker");
        let resolved = fs::canonicalize(&path).expect("canonicalize denied fixture");
        assert!(
            path_under_denied_prefix(&resolved, &policy),
            "{rel} should match a denied prefix"
        );
        assert!(
            validate_media_delivery_path_with_policy(&path.to_string_lossy(), &policy).is_none(),
            "{rel} must be blocked from media delivery"
        );
    }

    let safe_sibling = fixture.write_file(".claude-notes.txt", b"safe-deliverable");
    assert_eq!(
        validate_media_delivery_path_with_policy(&safe_sibling.to_string_lossy(), &policy),
        Some(fs::canonicalize(&safe_sibling).expect("canonicalize safe sibling"))
    );
}

#[test]
fn media_delivery_blocks_hermes_env_and_mcp_auth_in_both_agent_homes() {
    let fixture = PolicyFixture::new();
    let policy = fixture.policy(vec![fixture.home.clone()]);

    for root in [&fixture.hermes_home, &fixture.hermes_root] {
        for file_name in MEDIA_DELIVERY_DENIED_HERMES_FILES {
            let target = root.join(file_name);
            fs::write(&target, b"fixture-marker").expect("write agent home fixture");
            assert!(
                validate_media_delivery_path_with_policy(&target.to_string_lossy(), &policy)
                    .is_none(),
                "{} must be blocked from media delivery",
                target.display()
            );
        }
    }

    let denied = media_delivery_denied_paths(&policy);
    assert!(
        denied.contains(&fixture.hermes_home.join("mcp_auth.json")),
        "active hermes_home mcp_auth.json must appear in denied paths"
    );
    assert!(
        denied.contains(&fixture.hermes_root.join("mcp_auth.json")),
        "dot-hermes mcp_auth.json must appear in denied paths"
    );

    let mut no_home_policy = policy.clone();
    no_home_policy.home = None;
    assert!(
        format!("{no_home_policy:?}").contains("strict_mode"),
        "policy Debug formatting should include field metadata"
    );
    assert!(
        !media_delivery_denied_paths(&no_home_policy).contains(&fixture.home.join(".claude")),
        "no-home policy should omit home-relative denied subpaths"
    );
}

#[test]
fn media_delivery_denied_constants_include_expected_credential_entries() {
    for expected in [
        ".ssh",
        ".aws",
        ".gnupg",
        ".claude",
        ".claude.json",
        ".codex",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".git-credentials",
    ] {
        assert!(
            MEDIA_DELIVERY_DENIED_HOME_SUBPATHS.contains(&expected),
            "missing denied home subpath {expected}"
        );
    }
    assert!(
        MEDIA_DELIVERY_DENIED_HERMES_FILES.contains(&"mcp_auth.json"),
        "missing denied agent file mcp_auth.json"
    );
}

#[test]
fn media_delivery_blocks_other_users_home_when_not_running_home() {
    let fixture = PolicyFixture::new();
    let other_home = fixture._tmp.path().join("other-root");
    fs::create_dir_all(&other_home).expect("create other home");
    let other_doc = other_home.join("secret.docx");
    fs::write(&other_doc, b"PK\x03\x04").expect("write other user doc");
    let policy = fixture.policy(vec![fixture.home.clone(), other_home]);

    assert!(
        validate_media_delivery_path_with_policy(&other_doc.to_string_lossy(), &policy).is_none(),
        "other user home prefix must stay denied"
    );
}

#[cfg(unix)]
fn assert_symlink_denied(link_path: &Path, target: &Path, policy: &MediaDeliveryPolicy) {
    use std::os::unix::fs::symlink;

    let parent = link_path.parent().expect("symlink has parent dir");
    fs::create_dir_all(parent).expect("create symlink parent dir");
    symlink(target, link_path).expect("create test symlink");
    assert!(
        validate_media_delivery_path_with_policy(&link_path.to_string_lossy(), policy).is_none(),
        "symlink {} -> {} must be denied",
        link_path.display(),
        target.display()
    );
}

#[cfg(unix)]
#[test]
fn media_delivery_blocks_symlinks_into_credential_dirs_and_mcp_auth() {
    let fixture = PolicyFixture::new();
    let allowed_dir = fixture.home.join("allowed-exports");
    fs::create_dir_all(&allowed_dir).expect("create allowed exports dir");
    let mut policy = fixture.policy(vec![fixture.home.clone()]);
    policy.allowed_roots.push(allowed_dir.clone());

    let targets = [
        ("ssh-link.pdf", ".ssh/id_rsa"),
        ("claude-dir-link.png", ".claude/credentials.json"),
        ("claude-file-link.json", ".claude.json"),
        ("codex-link.toml", ".codex/auth.json"),
        ("netrc-link.txt", ".netrc"),
        ("hermes-mcp-link.json", ".hermes/mcp_auth.json"),
        ("active-mcp-link.json", ".reformed-agent/mcp_auth.json"),
    ];

    for (link_name, relative_target) in targets {
        let target = fixture.write_file(relative_target, b"fixture-marker");
        assert_symlink_denied(&fixture.home.join("work").join(link_name), &target, &policy);
        assert_symlink_denied(&allowed_dir.join(link_name), &target, &policy);
    }
}

#[test]
fn media_delivery_normalizes_wrapped_absolute_safe_path_and_strict_mode() {
    let fixture = PolicyFixture::new();
    let report = fixture.write_file("work/deliverable.pdf", b"%PDF-1.4");
    let wrapped = format!("`{}.`", report.display());
    let mut policy = fixture.policy(vec![fixture._tmp.path().join("other-home")]);

    let canonical_report = fs::canonicalize(&report).expect("canonicalize report");
    assert_eq!(
        validate_media_delivery_path_with_policy(&wrapped, &policy),
        Some(canonical_report.clone())
    );
    assert_eq!(
        validate_media_delivery_path_with_policy("relative.pdf", &policy),
        None
    );
    assert_eq!(
        validate_media_delivery_path_with_policy(&fixture.home.to_string_lossy(), &policy),
        None
    );
    let nonexistent = fixture.home.join("work/missing-deliverable.pdf");
    assert_eq!(
        validate_media_delivery_path_with_policy(&nonexistent.to_string_lossy(), &policy),
        None
    );

    policy.allowed_roots.push(fixture.home.join("unrelated"));
    policy.strict_mode = true;
    policy.recent_window = Duration::ZERO;
    assert_eq!(
        validate_media_delivery_path_with_policy(&report.to_string_lossy(), &policy),
        None
    );

    policy.recent_window = Duration::from_secs(3600);
    assert_eq!(
        validate_media_delivery_path_with_policy(&report.to_string_lossy(), &policy),
        Some(canonical_report.clone())
    );

    policy.recent_window = Duration::ZERO;
    policy.allowed_roots.push(fixture.home.join("work"));
    assert_eq!(
        validate_media_delivery_path_with_policy(&report.to_string_lossy(), &policy),
        Some(canonical_report)
    );
}

#[test]
fn media_delivery_env_and_recency_parsing_helpers() {
    let fixture = PolicyFixture::new();
    let separator = if cfg!(windows) { ';' } else { ':' };
    let raw_roots = format!("  ~/shared, ,relative {separator} ~ {separator} ~/inbox  ");
    assert_eq!(
        parse_media_allow_roots(&raw_roots, Some(&fixture.home)),
        vec![
            fixture.home.join("shared"),
            fixture.home.clone(),
            fixture.home.join("inbox"),
        ]
    );

    assert!(parse_truthy_flag(" YeS ", false));
    assert!(!parse_truthy_flag(" oFf ", true));
    assert!(parse_truthy_flag("maybe", true));
    assert!(!parse_truthy_flag("maybe", false));
    assert!(truthy_env("HERMES_MEDIA_DELIVERY_UNSET_FLAG_CHECK", true));
    assert!(!truthy_env("PATH", false));

    assert_eq!(parse_recency_window(false, Some("10")), Duration::ZERO);
    assert_eq!(
        parse_recency_window(true, Some("42.5")),
        Duration::from_secs_f64(42.5)
    );
    assert_eq!(
        parse_recency_window(true, Some("-5")),
        Duration::from_secs(MEDIA_DELIVERY_TRUST_RECENT_DEFAULT_SECONDS)
    );
    assert_eq!(
        parse_recency_window(true, Some("NaN")),
        Duration::from_secs(MEDIA_DELIVERY_TRUST_RECENT_DEFAULT_SECONDS)
    );
    assert_eq!(
        parse_recency_window(true, None),
        Duration::from_secs(MEDIA_DELIVERY_TRUST_RECENT_DEFAULT_SECONDS)
    );
}

#[test]
fn media_delivery_path_expansion_and_wrapping_helpers() {
    let fixture = PolicyFixture::new();
    assert_eq!(
        expand_home_path("~", Some(&fixture.home)),
        Some(fixture.home.clone())
    );
    assert_eq!(
        expand_home_path("~/doc.pdf", Some(&fixture.home)),
        Some(fixture.home.join("doc.pdf"))
    );
    assert_eq!(expand_home_path("~/doc.pdf", None), None);
    assert_eq!(expand_home_path("bad\0path", Some(&fixture.home)), None);

    for raw in [" \t ", "bad\0path", "\"", " ` ` ", "');]"] {
        assert_eq!(strip_model_path_wrapping(raw), None, "input: {raw:?}");
    }
    assert_eq!(
        strip_model_path_wrapping("  \"report.pdf;\"  ").as_deref(),
        Some("report.pdf")
    );
    assert_eq!(
        strip_model_path_wrapping(" 'single.pdf' ").as_deref(),
        Some("single.pdf")
    );
}

#[test]
fn media_delivery_canonicalization_recency_and_public_entry_point() {
    let fixture = PolicyFixture::new();
    let missing_abs = fixture._tmp.path().join("not-created-yet");
    assert_eq!(canonicalize_or_absolute(&missing_abs), Some(missing_abs));
    let missing_rel = PathBuf::from("nonexistent-media-delivery-rel");
    assert_eq!(
        canonicalize_or_absolute(&missing_rel),
        Some(env::current_dir().expect("cwd").join(missing_rel))
    );

    assert!(!file_is_recently_produced(
        &fixture.home.join("missing.txt"),
        Duration::ZERO
    ));
    let old_file = fixture.write_file("work/old.txt", b"old");
    fs::OpenOptions::new()
        .write(true)
        .open(&old_file)
        .expect("open old file")
        .set_modified(SystemTime::now() - Duration::from_secs(7200))
        .expect("set old mtime");
    assert!(!file_is_recently_produced(
        &old_file,
        Duration::from_secs(60)
    ));

    // Exercise the public environment-backed entry point end-to-end.
    assert_eq!(validate_media_delivery_path(""), None);
    assert_eq!(
        validate_media_delivery_path(Path::new("relative-only.txt").to_str().expect("utf-8")),
        None
    );
}
