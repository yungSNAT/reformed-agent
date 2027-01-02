// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use hermes_config::managed_gateway::test_lock;

#[test]
fn load_website_blocklist_merges_config_and_shared_file() {
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("community-blocklist.txt");
    std::fs::write(&shared, "# comment\nexample.org\nsub.bad.net\n").unwrap();
    let config = tmp.path().join("config.yaml");
    std::fs::write(
        &config,
        format!(
            r#"
security:
  website_blocklist:
    enabled: true
    domains:
      - example.com
      - https://www.evil.test/path
    shared_files:
      - {}
"#,
            shared.display()
        ),
    )
    .unwrap();

    let policy = load_website_blocklist(Some(&config)).unwrap();
    assert!(policy.enabled);
    let rules = policy
        .rules
        .iter()
        .map(|rule| rule.pattern.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        rules,
        ["evil.test", "example.com", "example.org", "sub.bad.net"]
            .into_iter()
            .collect()
    );
}

#[test]
fn check_website_access_matches_parent_domain_subdomains() {
    let policy = WebsiteBlocklistPolicy {
        enabled: true,
        rules: vec![WebsiteBlockRule {
            pattern: "example.com".to_string(),
        }],
    };
    let blocked =
        check_website_access_with_policy("https://docs.example.com/page", &policy).unwrap();
    assert_eq!(blocked.host, "docs.example.com");
    assert_eq!(blocked.rule, "example.com");
}

#[test]
fn check_website_access_supports_wildcard_subdomains_only() {
    let policy = WebsiteBlocklistPolicy {
        enabled: true,
        rules: vec![WebsiteBlockRule {
            pattern: "*.tracking.example".to_string(),
        }],
    };
    assert!(check_website_access_with_policy("https://a.tracking.example", &policy).is_some());
    assert!(check_website_access_with_policy("https://www.tracking.example", &policy).is_some());
    assert!(check_website_access_with_policy("https://tracking.example", &policy).is_none());
}

#[test]
fn load_website_blocklist_uses_disabled_default_when_section_missing() {
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.yaml");
    std::fs::write(&config, "display:\n  tool_progress: all\n").unwrap();
    let policy = load_website_blocklist(Some(&config)).unwrap();
    assert!(!policy.enabled);
    assert!(policy.rules.is_empty());
}

#[test]
fn load_website_blocklist_rejects_invalid_shapes_cleanly() {
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().unwrap();
    let cases = [
        ("[]", "config root must be a mapping"),
        ("security: []\n", "security must be a mapping"),
        (
            "security:\n  website_blocklist: block everything\n",
            "security.website_blocklist must be a mapping",
        ),
        (
            "security:\n  website_blocklist:\n    enabled: \"false\"\n",
            "security.website_blocklist.enabled must be a boolean",
        ),
        (
            "security:\n  website_blocklist:\n    domains: example.com\n",
            "security.website_blocklist.domains must be a list",
        ),
        (
            "security:\n  website_blocklist:\n    shared_files: community.txt\n",
            "security.website_blocklist.shared_files must be a list",
        ),
    ];
    for (idx, (yaml, message)) in cases.iter().enumerate() {
        let config = tmp.path().join(format!("case-{idx}.yaml"));
        std::fs::write(&config, yaml).unwrap();
        let err = load_website_blocklist(Some(&config)).unwrap_err();
        assert!(err.to_string().contains(message), "{yaml:?} produced {err}");
    }
}

#[test]
fn load_website_blocklist_rejects_malformed_yaml() {
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.yaml");
    std::fs::write(&config, "security: [oops\n").unwrap();
    let err = load_website_blocklist(Some(&config)).unwrap_err();
    assert!(err.to_string().contains("Invalid config YAML"));
}

/// Points `HERMES_MANAGED_DIR` at a folder until dropped. Holders keep `test_lock`.
struct ManagedDir(Option<std::ffi::OsString>);

impl ManagedDir {
    fn set(dir: &Path) -> Self {
        let original = std::env::var_os("HERMES_MANAGED_DIR");
        std::env::set_var("HERMES_MANAGED_DIR", dir);
        Self(original)
    }
}

impl Drop for ManagedDir {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => std::env::set_var("HERMES_MANAGED_DIR", value),
            None => std::env::remove_var("HERMES_MANAGED_DIR"),
        }
    }
}

#[test]
fn load_website_blocklist_honours_the_managed_scope() {
    let _env = test_lock::lock();
    let home = tempfile::tempdir().unwrap();
    let managed = tempfile::tempdir().unwrap();
    std::fs::write(
            managed.path().join("config.yaml"),
            "security:\n  website_blocklist:\n    enabled: true\n    domains:\n      - managed-only.invalid\n",
        )
        .unwrap();
    let _managed = ManagedDir::set(managed.path());
    let config = home.path().join("config.yaml");

    // A blocklist only the administrator sets applies with no profile config.
    let policy = load_website_blocklist(Some(&config)).unwrap();
    assert!(policy.enabled);
    assert!(check_website_access_with_policy("https://managed-only.invalid/", &policy).is_some());

    // The profile cannot switch it off.
    std::fs::write(
        &config,
        "\u{feff}name: x\nsecurity:\n  website_blocklist:\n    enabled: false\n    domains: []\n",
    )
    .unwrap();
    let policy = load_website_blocklist(Some(&config)).unwrap();
    assert!(policy.enabled);
    assert!(check_website_access_with_policy("https://managed-only.invalid/", &policy).is_some());
}

#[test]
fn load_website_blocklist_refuses_a_managed_config_it_cannot_use() {
    let _env = test_lock::lock();
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.yaml");
    std::fs::write(
        &config,
        "security:\n  website_blocklist:\n    enabled: false\n",
    )
    .unwrap();
    for managed_config in ["security: [unclosed\n", "- a list\n"] {
        let managed = tempfile::tempdir().unwrap();
        std::fs::write(managed.path().join("config.yaml"), managed_config).unwrap();
        let _managed = ManagedDir::set(managed.path());
        assert!(
            load_website_blocklist(Some(&config)).is_err(),
            "{managed_config:?} was used"
        );
    }
    let managed = tempfile::tempdir().unwrap();
    std::fs::create_dir(managed.path().join("config.yaml")).unwrap();
    let _managed = ManagedDir::set(managed.path());
    assert!(load_website_blocklist(Some(&config)).is_err());

    // One holding only comments names nothing, as the shared loader reads it.
    let managed = tempfile::tempdir().unwrap();
    std::fs::write(managed.path().join("config.yaml"), "# none yet\n").unwrap();
    let _managed = ManagedDir::set(managed.path());
    assert!(!load_website_blocklist(Some(&config)).unwrap().enabled);
}

#[test]
fn load_website_blocklist_never_drops_profile_rules_under_a_managed_scope() {
    let _env = test_lock::lock();
    let home = tempfile::tempdir().unwrap();
    let managed = tempfile::tempdir().unwrap();
    std::fs::write(
        managed.path().join("config.yaml"),
        "display:\n  tool_progress: all\n",
    )
    .unwrap();
    let config = home.path().join("config.yaml");
    // A sequence key parses as YAML but cannot be read as JSON.
    std::fs::write(
            &config,
            "? [a, b]\n: x\nsecurity:\n  website_blocklist:\n    enabled: true\n    domains: [profile-only.invalid]\n",
        )
        .unwrap();
    let policy = load_website_blocklist(Some(&config)).unwrap();
    assert!(
        policy.enabled,
        "the profile's rules apply without a managed scope"
    );

    let _managed = ManagedDir::set(managed.path());
    assert!(load_website_blocklist(Some(&config)).is_err());
}

#[test]
fn website_access_policy_enforces_https_allowlist_and_blocklist_precedence() {
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().unwrap();
    let allow_file = tmp.path().join("allow.txt");
    std::fs::write(&allow_file, "# allowed\n*.trusted.org\n").unwrap();
    let missing_file = tmp.path().join("missing-allow.txt");
    let config = tmp.path().join("config.yaml");
    std::fs::write(
            &config,
            format!(
                "security:\n  website_policy:\n    require_https: true\n  website_allowlist:\n    enabled: true\n    domains:\n      - HTTPS://docs.example.com/path\n    shared_files:\n      - {}\n      - {}\n  website_blocklist:\n    enabled: true\n    domains:\n      - bad.trusted.org\n",
                allow_file.display(),
                missing_file.display()
            ),
        )
        .unwrap();

    let absent = load_website_access_policy(Some(&tmp.path().join("absent.yaml"))).unwrap();
    assert!(!absent.is_active());

    let policy = load_website_access_policy(Some(&config)).unwrap();
    assert!(policy.is_active());
    assert_eq!(policy.to_json()["require_https"], json!(true));
    assert!(
        check_website_policy("https://docs.example.com/guide", Some(&config))
            .unwrap()
            .is_none()
    );
    assert!(check_website_access_policy("https://api.trusted.org/v1", &policy).is_none());

    let http_block = check_website_access_policy("http://docs.example.com/guide", &policy).unwrap();
    assert_eq!(http_block.rule, "require_https");

    let denied_override =
        check_website_access_policy("https://bad.trusted.org/x", &policy).unwrap();
    assert_eq!(denied_override.rule, "bad.trusted.org");

    let unlisted = check_website_access_policy("https://other.example.net/x", &policy).unwrap();
    assert_eq!(unlisted.rule, "not_in_allowlist");

    let invalid_url = check_website_access_policy("not a url", &policy).unwrap();
    assert_eq!(invalid_url.rule, "require_https");
}

#[test]
fn website_access_policy_rejects_invalid_website_policy_and_empty_allowlist_fails_closed() {
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.yaml");
    for bad in [
        "security:\n  website_policy: bad\n",
        "security:\n  website_policy:\n    require_https: yes_str\n",
        "security:\n  website_allowlist: bad\n",
    ] {
        std::fs::write(&config, bad).unwrap();
        assert!(load_website_access_policy(Some(&config)).is_err());
    }

    std::fs::write(
            &config,
            "security:\n  website_policy: {}\n  website_allowlist:\n    enabled: true\n    domains: []\n",
        )
        .unwrap();
    let policy = load_website_access_policy(Some(&config)).unwrap();
    assert!(!policy.require_https);
    assert!(policy.is_active());
    assert_eq!(
        check_website_access_policy("https://example.com/", &policy)
            .unwrap()
            .rule,
        "not_in_allowlist"
    );
    assert_eq!(
        check_website_access_policy("not a url", &policy)
            .unwrap()
            .rule,
        "not_in_allowlist"
    );
}

#[test]
fn legacy_blocklist_loader_ignores_invalid_new_policy_sections() {
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.yaml");
    std::fs::write(
            &config,
            "security:\n  website_blocklist:\n    enabled: true\n    domains:\n      - blocked.example\n  website_allowlist: invalid\n  website_policy: bad\n",
        )
        .unwrap();
    let blocklist = load_website_blocklist(Some(&config)).unwrap();
    assert!(blocklist.enabled);
    assert!(
        check_website_access("https://blocked.example/x", Some(&config))
            .unwrap()
            .is_some()
    );
    assert!(load_website_access_policy(Some(&config)).is_err());
}

#[test]
fn managed_scope_pins_require_https_and_allowlist_over_profile() {
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().unwrap();
    let managed = tmp.path().join("managed");
    std::fs::create_dir_all(&managed).unwrap();
    let shared = managed.join("allow.txt");
    std::fs::write(&shared, "*.managed.example\n").unwrap();
    std::fs::write(
            managed.join("config.yaml"),
            format!(
                "security:\n  website_policy:\n    require_https: true\n  website_allowlist:\n    enabled: true\n    domains:\n      - pinned.example\n    shared_files:\n      - {}\n",
                shared.display()
            ),
        )
        .unwrap();
    let profile = tmp.path().join("profile.yaml");
    std::fs::write(
            &profile,
            "security:\n  website_policy:\n    require_https: false\n  website_allowlist:\n    enabled: false\n    domains:\n      - other.example\n",
        )
        .unwrap();

    let _managed = ManagedDir::set(&managed);
    let policy = load_website_access_policy(Some(&profile)).unwrap();
    assert!(policy.require_https);
    assert!(policy.allowlist.enabled);
    assert!(check_website_access_policy("https://pinned.example/", &policy).is_none());
    assert!(check_website_access_policy("https://sub.managed.example/", &policy).is_none());
    assert_eq!(
        check_website_access_policy("http://pinned.example/", &policy)
            .unwrap()
            .rule,
        "require_https"
    );
    assert_eq!(
        check_website_access_policy("https://other.example/", &policy)
            .unwrap()
            .rule,
        "not_in_allowlist"
    );
    let block = check_website_access_policy("https://other.example/", &policy).unwrap();
    assert_eq!(block.to_json()["rule"], "not_in_allowlist");
    assert_eq!(normalize_domain_rule("..."), None);

    let non_str_shared = tmp.path().join("non_str.yaml");
    std::fs::write(
        &non_str_shared,
        "security:\n  website_blocklist:\n    enabled: true\n    shared_files:\n      - 123\n",
    )
    .unwrap();
    let bl = load_website_blocklist(Some(&non_str_shared)).unwrap();
    assert!(bl.rules.is_empty());
}
