use super::*;

#[test]
fn test_protected_env_files() {
    assert!(is_protected_file(Path::new(".env")));
    assert!(is_protected_file(Path::new("/home/user/project/.env")));
    assert!(is_protected_file(Path::new(".env.local")));
    assert!(is_protected_file(Path::new(".env.production")));
}

#[test]
fn test_protected_key_files() {
    assert!(is_protected_file(Path::new("id_rsa")));
    assert!(is_protected_file(Path::new("/home/user/.ssh/id_rsa")));
    assert!(is_protected_file(Path::new("server.key")));
    assert!(is_protected_file(Path::new("cert.pem")));
    assert!(is_protected_file(Path::new("keystore.p12")));
    assert!(is_protected_file(Path::new("keystore.jks")));
}

#[test]
fn test_protected_directory() {
    assert!(is_protected_file(Path::new("/home/user/.ssh/config")));
    assert!(is_protected_file(Path::new(
        "/home/user/.gnupg/pubring.gpg"
    )));
    assert!(is_protected_file(Path::new("/home/user/.aws/credentials")));
}

#[test]
fn test_protected_name_patterns() {
    assert!(is_protected_file(Path::new("credentials.json")));
    assert!(is_protected_file(Path::new("secrets.yaml")));
    assert!(is_protected_file(Path::new("service-account.json")));
    assert!(is_protected_file(Path::new("my_credentials")));
    assert!(is_protected_file(Path::new("app_secrets")));
}

#[test]
fn test_not_protected() {
    assert!(!is_protected_file(Path::new("main.rs")));
    assert!(!is_protected_file(Path::new("Cargo.toml")));
    assert!(!is_protected_file(Path::new("README.md")));
    assert!(!is_protected_file(Path::new("src/app.rs")));
    assert!(!is_protected_file(Path::new("config.yaml")));
}

#[test]
fn test_check_read_access_blocked() {
    let guard = CredentialGuard::new();
    assert!(guard.check_read_access(Path::new(".env")).is_err());
    assert!(guard
        .check_read_access(Path::new("/home/.ssh/id_rsa"))
        .is_err());
}

#[test]
fn test_check_read_access_allowed() {
    let guard = CredentialGuard::new();
    assert!(guard.check_read_access(Path::new("main.rs")).is_ok());
    assert!(guard.check_read_access(Path::new("config.yaml")).is_ok());
}

#[test]
fn test_check_write_access_blocked_path() {
    let guard = CredentialGuard::new();
    assert!(guard
        .check_write_access(Path::new(".env"), "hello")
        .is_err());
    assert!(guard
        .check_write_access(Path::new("/etc/passwd"), "root:x:0:0")
        .is_err());
}

#[test]
fn test_check_write_access_blocked_content() {
    let guard = CredentialGuard::new();
    // Contains an API key pattern
    assert!(guard
        .check_write_access(
            Path::new("config.txt"),
            "OPENAI_API_KEY=sk-abc123def456ghi789jkl012mno345"
        )
        .is_err());
    // Contains a private key
    assert!(guard
        .check_write_access(
            Path::new("notes.txt"),
            "-----BEGIN PRIVATE KEY-----\nMIIEvgABCD\n-----END PRIVATE KEY-----"
        )
        .is_err());
}

#[test]
fn test_check_write_access_allowed() {
    let guard = CredentialGuard::new();
    assert!(guard
        .check_write_access(Path::new("output.txt"), "Hello world")
        .is_ok());
    assert!(guard
        .check_write_access(Path::new("main.rs"), "fn main() {}")
        .is_ok());
}

#[test]
fn test_path_only_guard() {
    let guard = CredentialGuard::path_only();
    // Path check still works
    assert!(guard.check_read_access(Path::new(".env")).is_err());
    // But content scanning is disabled
    assert!(guard
        .check_write_access(
            Path::new("output.txt"),
            "OPENAI_API_KEY=sk-abc123def456ghi789jkl012mno345"
        )
        .is_ok());
}

#[test]
fn test_detect_secrets() {
    assert!(detect_secrets("sk-abc123def456ghi789jkl012mno345").is_some());
    assert!(detect_secrets("-----BEGIN PRIVATE KEY-----\nMIIEvg").is_some());
    assert!(detect_secrets("password = hunter2").is_some());
    assert!(detect_secrets("api_key = 1234567890abcdef").is_some());
    assert!(detect_secrets("AKIA1234567890ABCDEF").is_some());
    assert!(detect_secrets("123456789:ABCDEFGHIJKLMNOPQRSTUVWXYZabcd1234").is_some());
    assert!(detect_secrets("Hello, world!").is_none());
    assert!(detect_secrets("fn main() { println!(\"hello\"); }").is_none());
}

#[test]
fn test_extra_protected_names() {
    let guard = CredentialGuard::new().with_extra_protected_name("my_custom_secret");
    assert!(guard.is_protected_file(Path::new("my_custom_secret")));
    assert!(guard.is_protected_file(Path::new(".env"))); // still works
}

#[test]
fn test_case_insensitive() {
    assert!(is_protected_file(Path::new(".ENV")));
    assert!(is_protected_file(Path::new("Credentials.JSON")));
    assert!(is_protected_file(Path::new("ID_RSA")));
    assert!(is_protected_file(Path::new("Server.KEY")));
}

#[test]
fn write_deny_covers_the_import_credential_sources() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("hermes");
    // Read as tokens by claw migrate, import-agent and auth discovery.
    for rel in [
        ".claude/.credentials.json",
        ".codex/auth.json",
        ".pi/agent/auth.json",
        ".hermes/auth.json",
        ".reformed-agent/auth.json",
        ".hermes/.anthropic_oauth.json",
        ".hermes/.nous_oauth.json",
        ".qwen/oauth_creds.json",
    ] {
        assert!(
            is_write_denied_with_roots(&home.join(rel), Some(&home), Some(&hermes_home)),
            "{rel} is writable"
        );
    }
    // Other files in those folders, and the same names outside the home.
    for path in [
        home.join(".codex/config.toml"),
        home.join(".pi/agent/settings.json"),
        home.join(".reformed-agent/config.yaml"),
        home.join(".qwen/settings.json"),
        tmp.path().join("project/.codex/auth.json"),
        tmp.path().join("project/.qwen/oauth_creds.json"),
    ] {
        let display = path.display();
        assert!(
            !is_write_denied_with_roots(&path, Some(&home), Some(&hermes_home)),
            "{display} is refused"
        );
    }
    // A case-insensitive file system opens AUTH.JSON as auth.json.
    assert!(is_write_denied_with_roots(
        &home.join(".codex/AUTH.JSON"),
        Some(&home),
        Some(&hermes_home)
    ));
}

#[test]
fn write_deny_covers_the_memory_plugin_configs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    let denied = |path: &Path| is_write_denied_with_roots(path, Some(&home), Some(&hermes_home));
    // Each holds a memory provider's API key (Honcho's also OAuth tokens)
    // and the endpoint the plugin sends it and the memory traffic to.
    for path in [
        home.join(".honcho/config.json"),
        home.join(".hermes/honcho.json"),
        home.join(".hindsight/config.json"),
        hermes_home.join("honcho.json"),
        hermes_home.join("hindsight/config.json"),
        hermes_home.join("openviking.json"),
        hermes_home.join("mem0.json"),
        hermes_home.join("supermemory.json"),
        hermes_home.join("contextlattice.json"),
        // A case-insensitive file system opens these as the configs.
        home.join(".Honcho/CONFIG.json"),
        hermes_home.join("Mem0.JSON"),
        hermes_home.join("HindSight/config.json"),
        // An NTFS stream suffix opens the file itself.
        hermes_home.join("mem0.json::$DATA"),
        // The Hindsight plugin's env for its local daemon: the LLM key
        // and the base URL it is sent to.
        home.join(".hindsight/profiles/hermes.env"),
        home.join(".hindsight/profiles/work.env"),
    ] {
        assert!(denied(&path), "{} is writable", path.display());
    }
    // Their neighbours, and the same names outside both homes.
    for path in [
        home.join(".honcho/notes.json"),
        home.join(".hermes/config.yaml"),
        home.join(".hindsight/banks.json"),
        hermes_home.join("honcho.json.bak"),
        hermes_home.join("hindsight/data.json"),
        hermes_home.join("openviking.yaml"),
        hermes_home.join("memory.json"),
        // A token source is one file, not a folder.
        hermes_home.join("mem0.json/notes.txt"),
        hermes_home.join("supermemory.yaml"),
        hermes_home.join("contextlattice/notes.json"),
        tmp.path().join("project/honcho.json"),
        tmp.path().join("project/.honcho/config.json"),
        tmp.path().join("project/mem0.json"),
    ] {
        assert!(!denied(&path), "{} is refused", path.display());
    }
}

#[cfg(unix)]
#[test]
fn write_deny_follows_linked_memory_plugin_config_folders() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    let vault = tmp.path().join("vault");
    let banks = tmp.path().join("banks");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&hermes_home).unwrap();
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::create_dir_all(&banks).unwrap();
    std::os::unix::fs::symlink(&vault, home.join(".honcho")).unwrap();
    std::os::unix::fs::symlink(&banks, hermes_home.join("hindsight")).unwrap();
    std::os::unix::fs::symlink(tmp.path().join("m0"), hermes_home.join("mem0.json")).unwrap();
    let denied = |path: &Path| is_write_denied_with_roots(path, Some(&home), Some(&hermes_home));

    assert!(denied(&vault.join("config.json")));
    assert!(denied(&banks.join("config.json")));
    assert!(denied(&tmp.path().join("m0")));
    assert!(!denied(&vault.join("notes.json")));
    assert!(!denied(&banks.join("data.json")));
    assert!(!denied(&tmp.path().join("m1")));
}

#[test]
fn unavailable_profile_inventory_keeps_path_protection_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let invalid = tmp.path().join("not-a-directory");
    std::fs::write(&invalid, "fixture").unwrap();
    let protected = ProtectedPaths::with_roots(Some(&invalid), Some(tmp.path()));
    let candidate = tmp.path().join("notes");
    assert!(protected.contains(&candidate));
    assert!(protected.removed_by(&candidate).is_some());
}

#[cfg(unix)]
#[test]
fn historical_profile_link_requires_a_local_target() {
    let tmp = tempfile::tempdir().unwrap();
    let notes = tmp.path().join("notes.txt");
    let profile = tmp.path().join(".reformed-agent");
    assert!(!is_write_denied_with_roots(
        &notes,
        Some(tmp.path()),
        Some(&profile)
    ));
    let link = tmp.path().join(".hermes-previous");
    std::os::unix::fs::symlink(r"\\reference.invalid\profile", link).unwrap();
    assert!(hermes_config::paths::protected_agent_homes(tmp.path()).is_err());
    // Without a complete list of installations, writes stay closed.
    assert!(is_write_denied_with_roots(
        &notes,
        Some(tmp.path()),
        Some(&profile)
    ));
}

#[test]
fn protected_paths_name_what_a_delete_would_remove() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    let previous_home = home.join(".hermes-previous");
    std::fs::create_dir_all(previous_home.join("auth")).unwrap();
    let sibling = home.join(".reformed-agent-work");
    std::fs::create_dir_all(sibling.join("mcp-tokens")).unwrap();
    std::fs::create_dir_all(&hermes_home).unwrap();
    let unrelated_file = home.join(".hermes-backup.tar");
    std::fs::write(&unrelated_file, "fixture").unwrap();
    let backup = home.join(".hermes-backup");
    std::fs::create_dir(&backup).unwrap();
    std::fs::write(backup.join("config.yaml"), "description: ordinary backup").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&backup, home.join(".hermes-backup-link")).unwrap();
    let protected = ProtectedPaths::with_roots(Some(&home), Some(&hermes_home));

    // A store, a folder holding one, and a file inside a store.
    assert!(protected.removed_by(&hermes_home.join("auth")).is_some());
    assert!(protected.removed_by(&hermes_home).is_some());
    assert!(protected.removed_by(&home).is_some());
    assert!(protected
        .removed_by(&hermes_home.join("auth/tokens.json"))
        .is_some());
    assert!(protected
        .removed_by(&home.join(".ssh/id_ed25519"))
        .is_some());
    assert!(protected.contains(&hermes_home.join("Mem0.json")));
    assert!(protected.contains(&home.join(".ssh/config")));
    assert!(protected.contains(&previous_home.join("Auth.json")));
    assert!(protected.contains(&sibling.join("mcp-tokens/key.json")));
    assert!(protected.removed_by(&sibling).is_some());
    assert!(protected.contains(&previous_home.join("auth/tokens.json")));
    assert!(protected.contains(&previous_home.join("Mem0.json")));
    assert!(protected.removed_by(&previous_home).is_some());
    assert!(!protected.contains(&previous_home.join("config.yaml")));
    assert_eq!(protected.removed_by(&unrelated_file), None);
    assert_eq!(protected.removed_by(&backup), None);
    assert!(!protected.contains(&home.join(".hermes-backup-link/auth.json")));
    assert!(protected.contains(&home.join(".reformed-agent/mcp-tokens/token.json")));
    // Neither, nor below a one-file source.
    assert_eq!(protected.removed_by(&tmp.path().join("project")), None);
    assert_eq!(protected.removed_by(&hermes_home.join("cache")), None);
    assert_eq!(
        protected.removed_by(&hermes_home.join("mem0.json/notes")),
        None
    );
    assert!(!protected.contains(&hermes_home.join("cache/a.png")));
}

#[cfg(unix)]
#[test]
fn protected_paths_find_a_linked_target_without_reading_the_folder() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&hermes_home).unwrap();
    std::fs::create_dir_all(workspace.join("nested")).unwrap();
    std::fs::write(workspace.join("nested/kept.json"), "{}").unwrap();
    let protected = || ProtectedPaths::with_roots(Some(&home), Some(&hermes_home));
    assert_eq!(protected().removed_by(&workspace), None);

    std::os::unix::fs::symlink(
        workspace.join("nested/kept.json"),
        hermes_home.join("honcho.json"),
    )
    .unwrap();
    let protected = protected();
    let found = protected.removed_by(&workspace).expect("the linked file");
    assert!(found.ends_with("kept.json"), "{}", found.display());
    assert!(protected.contains(&workspace.join("nested/kept.json")));
    assert!(!protected.contains(&workspace.join("nested")));
    // Decided from the paths: an unreadable folder gives the same answer.
    let nested = workspace.join("nested");
    std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = protected.removed_by(&workspace);
    std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(unreadable.is_some());

    // Deleting a link to a store removes the link, not the store.
    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::os::unix::fs::symlink(hermes_home.join(".env"), other.join("env")).unwrap();
    std::os::unix::fs::symlink(&hermes_home, other.join("profile")).unwrap();
    assert_eq!(protected.removed_by(&other), None);
}

#[test]
fn write_deny_covers_every_profile_home_beside_the_active_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let root = tmp.path().join("root");
    let work = root.join("profiles/work");
    let play = root.join("profiles/play");
    // Not a name `--profile` can select.
    let backup = root.join("profiles/Work.bak");
    for dir in [&home, &work, &play, &backup] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(root.join("profiles/default.yaml"), "").unwrap();

    for active in [&root, &work] {
        let denied = |path: &Path| is_write_denied_with_roots(path, Some(&home), Some(active));
        assert!(!denied(&backup.join(".env")));
        for profile in [&root, &work, &play] {
            for store in [
                ".env",
                "auth.json",
                "auth/tokens.json",
                "mem0.json",
                "honcho.json",
            ] {
                let path = profile.join(store);
                let (p_disp, a_disp) = (path.display(), active.display());
                assert!(denied(&path), "{p_disp} writable from {a_disp}");
            }
            assert!(!denied(&profile.join("notes.txt")));
        }
        assert!(!denied(&root.join("profiles/default.yaml")));

        let protected = ProtectedPaths::with_roots(Some(&home), Some(active));
        assert!(protected.removed_by(&root.join("profiles")).is_some());
        assert!(protected.contains(&play.join(".env")));
        assert_eq!(protected.removed_by(&play.join("cache")), None);
    }
}

#[cfg(unix)]
#[test]
fn write_deny_covers_profiles_it_cannot_list() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let root = tmp.path().join("root");
    let profiles = root.join("profiles");
    let work = profiles.join("work");
    for dir in [&home, &work] {
        std::fs::create_dir_all(dir).unwrap();
    }
    // Searchable but not readable: `--profile work` still finds the
    // folder, but it cannot be listed.
    let set_mode =
        |mode| std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(mode)).unwrap();
    set_mode(0o100);
    let listed = std::fs::read_dir(&profiles).is_ok();
    let denied = is_write_denied_with_roots(&work.join(".env"), Some(&home), Some(&root));
    let removed = ProtectedPaths::with_roots(Some(&home), Some(&root)).removed_by(&work);
    set_mode(0o700);

    // Root can list any folder, so the case cannot arise.
    assert!(
        listed || (denied && removed.is_some()),
        "an unlisted profile's .env is writable"
    );
}

#[test]
fn write_deny_refuses_an_import_credential_source_but_not_what_is_below_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("hermes");
    // Not a token file: a folder that happens to have the name.
    std::fs::create_dir_all(home.join(".codex/auth.json")).unwrap();

    assert!(is_write_denied_with_roots(
        &home.join(".codex/auth.json"),
        Some(&home),
        Some(&hermes_home)
    ));
    assert!(!is_write_denied_with_roots(
        &home.join(".codex/auth.json/notes.txt"),
        Some(&home),
        Some(&hermes_home)
    ));
}

#[cfg(unix)]
#[test]
fn write_deny_follows_an_import_credential_source_linked_to_a_missing_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::create_dir_all(home.join(".qwen")).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(elsewhere.join("creds"), home.join(".qwen/oauth_creds.json"))
        .unwrap();
    let hermes_home = tmp.path().join("hermes");

    assert!(is_write_denied_with_roots(
        &elsewhere.join("creds"),
        Some(&home),
        Some(&hermes_home)
    ));
    assert!(!is_write_denied_with_roots(
        &elsewhere.join("notes.txt"),
        Some(&home),
        Some(&hermes_home)
    ));
}

#[cfg(unix)]
#[test]
fn write_deny_follows_a_linked_import_credential_folder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&vault).unwrap();
    std::os::unix::fs::symlink(&vault, home.join(".codex")).unwrap();
    let hermes_home = tmp.path().join("hermes");

    assert!(is_write_denied_with_roots(
        &vault.join("auth.json"),
        Some(&home),
        Some(&hermes_home)
    ));
    assert!(!is_write_denied_with_roots(
        &vault.join("config.toml"),
        Some(&home),
        Some(&hermes_home)
    ));
}

#[test]
fn write_deny_covers_the_global_git_config() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    std::fs::create_dir_all(home.join(".config/git")).expect("git config folder");
    std::fs::create_dir_all(&hermes_home).expect("profile");
    let denied = |path: &Path| is_write_denied_with_roots(path, Some(&home), Some(&hermes_home));

    // Each steers every clone (url.*.insteadOf) and can run a command (core.sshCommand).
    for rel in [".gitconfig", ".config/git/config"] {
        assert!(denied(&home.join(rel)), "{rel} is writable");
    }
    // A case-insensitive file system opens these as the same files.
    assert!(denied(&home.join(".GitConfig")));
    assert!(denied(&home.join(".config/Git/CONFIG")));
    // Git's other files there, and a repository's own config, stay writable.
    for path in [
        home.join(".config/git/ignore"),
        home.join(".gitconfig.local"),
        tmp.path().join("project/.gitconfig"),
    ] {
        assert!(!denied(&path), "{} is refused", path.display());
    }

    let protected = ProtectedPaths::with_roots(Some(&home), Some(&hermes_home));
    assert!(protected.contains(&home.join(".gitconfig")));
    assert!(protected.contains(&home.join(".config/git/config")));
    assert!(protected.removed_by(&home.join(".config/git")).is_some());
    assert_eq!(protected.removed_by(&home.join(".config/git/ignore")), None);
}

#[test]
fn write_deny_folds_dots_and_separators_before_judging_the_global_git_config() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    std::fs::create_dir_all(home.join(".config/git")).expect("git config folder");
    std::fs::create_dir_all(&hermes_home).expect("profile");
    let denied = |path: &Path| is_write_denied_with_roots(path, Some(&home), Some(&hermes_home));

    for path in [
        home.join("missing/../.gitconfig"),
        home.join(".config/git/../git/./config"),
        tmp.path().join("profile/../home/.gitconfig"),
        PathBuf::from(format!("{}/.gitconfig/", home.display())),
        PathBuf::from(format!("{}//.config//git//config", home.display())),
        PathBuf::from("~/.config/../.gitconfig"),
    ] {
        assert!(denied(&path), "{} is writable", path.display());
    }
}

#[cfg(unix)]
#[test]
fn write_deny_follows_links_to_and_from_the_global_git_config() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    let dotfiles = tmp.path().join("dotfiles");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&hermes_home).expect("profile");
    std::fs::create_dir_all(&dotfiles).expect("dotfiles");
    std::fs::write(dotfiles.join("gitconfig"), "[user]\n").expect("config");
    // A dotfiles checkout: the home's file links to the one Git really reads.
    std::os::unix::fs::symlink(dotfiles.join("gitconfig"), home.join(".gitconfig")).expect("link");
    std::os::unix::fs::symlink(home.join(".gitconfig"), tmp.path().join("notes.txt"))
        .expect("link");
    let denied = |path: &Path| is_write_denied_with_roots(path, Some(&home), Some(&hermes_home));

    assert!(denied(&dotfiles.join("gitconfig")));
    assert!(denied(&tmp.path().join("notes.txt")));
    assert!(!denied(&dotfiles.join("vimrc")));
    // A second name for the same file is refused too.
    std::fs::hard_link(dotfiles.join("gitconfig"), tmp.path().join("hard.txt")).expect("hard link");
    assert!(denied(&tmp.path().join("hard.txt")));
}

#[test]
fn write_deny_matches_upstream_sensitive_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&hermes_home).expect("profile");

    for path in ["/etc/shadow", "/etc/passwd", "/etc/sudoers"] {
        assert!(is_write_denied_with_roots(
            Path::new(path),
            Some(&home),
            Some(&hermes_home)
        ));
    }
    for path in [
        "/etc/hosts",
        "/private/etc/hosts",
        "/private/etc/passwd",
        "/private/etc/shadow",
        "/private/etc/sudoers",
    ] {
        assert!(is_write_denied_with_roots(
            Path::new(path),
            Some(&home),
            Some(&hermes_home)
        ));
    }
    assert!(is_write_denied_with_roots(
        Path::new("/etc/sudoers.d/custom"),
        Some(&home),
        Some(&hermes_home)
    ));
    assert!(is_write_denied_with_roots(
        Path::new("/etc/systemd/system/evil.service"),
        Some(&home),
        Some(&hermes_home)
    ));
    for path in [
        "/private/etc/ssh/sshd_config",
        "/private/etc/sudoers.d/custom",
        "/private/var/db/something",
        "/boot/grub/grub.cfg",
    ] {
        assert!(is_write_denied_with_roots(
            Path::new(path),
            Some(&home),
            Some(&hermes_home)
        ));
    }

    for rel in [
        ".ssh/authorized_keys",
        ".ssh/id_ed25519",
        ".aws/credentials",
        ".gnupg/secring.gpg",
        ".kube/config",
        ".docker/config.json",
        ".azure/config",
        ".config/gh/hosts.yml",
        ".netrc",
        ".bashrc",
        ".zshrc",
        ".profile",
        ".bash_profile",
        ".zprofile",
        ".npmrc",
        ".pypirc",
        ".pgpass",
    ] {
        assert!(is_write_denied_with_roots(
            &home.join(rel),
            Some(&home),
            Some(&hermes_home)
        ));
    }

    assert!(is_write_denied_with_roots(
        &hermes_home.join(".env"),
        Some(&home),
        Some(&hermes_home)
    ));
    assert!(!is_write_denied_with_roots(
        &hermes_home.join("config.yaml"),
        Some(&home),
        Some(&hermes_home)
    ));
    assert!(!is_write_denied_with_roots(
        Path::new("/tmp/safe_file.txt"),
        Some(&home),
        Some(&hermes_home)
    ));
    assert!(!is_write_denied_with_roots(
        Path::new("/home/user/project/main.py"),
        Some(&home),
        Some(&hermes_home)
    ));
}

#[test]
fn write_deny_matches_home_files_and_folders_in_any_spelling_of_their_names() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&hermes_home).expect("profile");
    let denied = |path: &Path| is_write_denied_with_roots(path, Some(&home), Some(&hermes_home));

    // A case-insensitive file system (macOS, Windows) opens each as the protected file,
    // and NTFS opens a name with a stream suffix as the file itself.
    for rel in [
        ".BASHRC",
        ".Netrc",
        ".ZshRC",
        ".PGPASS",
        ".bashrc::$DATA",
        ".DOCKER/config.json",
        ".Azure/config",
        ".config/GH/hosts.yml",
        ".Config/gh/hosts.yml",
        ".SSH/authorized_keys",
    ] {
        assert!(denied(&home.join(rel)), "{rel} is writable");
    }
    // Names that only begin like one stay writable.
    for rel in [
        ".bashrc.bak",
        ".dockerfile",
        ".config/ghostty/config",
        "notes/.Netrc.md",
    ] {
        assert!(!denied(&home.join(rel)), "{rel} is refused");
    }
}

#[test]
fn write_deny_protects_the_credential_stores_under_the_hermes_home() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    std::fs::create_dir_all(hermes_home.join("auth")).expect("auth dir");
    let denied = |path: &Path| is_write_denied_with_roots(path, Some(&home), Some(&hermes_home));

    for rel in [
        "auth",
        "auth/tokens.json",
        "auth/pool.json",
        "auth/provenance.key",
        "auth/google_oauth.json",
        "auth/new-store.json",
        "mcp_auth.json",
        "hub_token",
        "auth.json",
        "plugin-provenance.json",
        "plugin-provenance.json.lock",
    ] {
        assert!(denied(&hermes_home.join(rel)), "{rel} was writable");
    }
    // Control files stay writable, as upstream keeps them (#45947).
    for rel in ["config.yaml", "mcp_servers.json", "authority.md"] {
        assert!(!denied(&hermes_home.join(rel)), "{rel} was denied");
    }
}

#[cfg(unix)]
#[test]
fn write_deny_follows_a_link_into_the_hermes_auth_store() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let hermes_home = tmp.path().join("profile");
    std::fs::create_dir_all(hermes_home.join("auth")).expect("auth dir");
    let link = tmp.path().join("innocent");
    std::os::unix::fs::symlink(hermes_home.join("auth"), &link).expect("link");

    assert!(is_write_denied_with_roots(
        &link.join("tokens.json"),
        None,
        Some(&hermes_home)
    ));
    // `..` after a linked folder is taken where the link leads.
    std::fs::create_dir_all(hermes_home.join("skills")).expect("skills dir");
    let into_home = tmp.path().join("shortcut");
    std::os::unix::fs::symlink(hermes_home.join("skills"), &into_home).expect("link");
    assert!(is_write_denied_with_roots(
        &into_home.join("../auth/tokens.json"),
        None,
        Some(&hermes_home)
    ));
    assert!(!is_write_denied_with_roots(
        &into_home.join("../authority.md"),
        None,
        Some(&hermes_home)
    ));
}

#[test]
fn write_deny_matches_the_stores_whatever_their_case_or_stream_suffix() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let hermes_home = tmp.path().join("profile");
    std::fs::create_dir_all(&hermes_home).expect("home");
    let denied =
        |rel: &str| is_write_denied_with_roots(&hermes_home.join(rel), None, Some(&hermes_home));

    for rel in [
        "AUTH/pool.json",
        "Auth/tokens.json",
        "MCP_AUTH.JSON",
        "Auth.Json",
        ".ENV",
        "mcp_auth.json::$DATA",
        "hub_token:alt",
        "auth.jſon",
        "mcp_auth.jſon",
    ] {
        assert!(denied(rel), "{rel} was writable");
    }
    for rel in ["AUTHORITY.md", "Config.yaml", "notes:auth"] {
        assert!(!denied(rel), "{rel} was denied");
    }
}

#[cfg(unix)]
#[test]
fn write_deny_follows_a_store_link_to_a_target_not_yet_created() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let hermes_home = tmp.path().join("profile");
    std::fs::create_dir_all(hermes_home.join("auth")).expect("auth dir");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&vault).expect("vault");
    std::os::unix::fs::symlink(
        vault.join("custom.dat"),
        hermes_home.join("auth/tokens.json"),
    )
    .expect("link");

    assert!(is_write_denied_with_roots(
        &vault.join("custom.dat"),
        None,
        Some(&hermes_home)
    ));
    assert!(!is_write_denied_with_roots(
        &vault.join("notes.md"),
        None,
        Some(&hermes_home)
    ));
}

#[cfg(unix)]
#[test]
fn write_deny_follows_a_known_store_link_in_an_auth_folder_it_cannot_list() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().expect("tempdir");
    let hermes_home = tmp.path().join("profile");
    let auth = hermes_home.join("auth");
    std::fs::create_dir_all(&auth).expect("auth dir");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&vault).expect("vault");
    std::fs::write(vault.join("pool.dat"), "{}").expect("store");
    std::os::unix::fs::symlink(vault.join("pool.dat"), auth.join("pool.json")).expect("link");
    std::fs::set_permissions(&auth, std::fs::Permissions::from_mode(0o111)).expect("chmod");

    let pool_denied = is_write_denied_with_roots(&vault.join("pool.dat"), None, Some(&hermes_home));
    let notes_denied =
        is_write_denied_with_roots(&vault.join("notes.md"), None, Some(&hermes_home));
    std::fs::set_permissions(&auth, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    assert!(pool_denied, "the pool's link target was writable");
    assert!(!notes_denied);
}

#[cfg(unix)]
#[test]
fn write_deny_follows_a_store_file_linked_out_of_the_auth_folder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let hermes_home = tmp.path().join("profile");
    std::fs::create_dir_all(hermes_home.join("auth")).expect("auth dir");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&vault).expect("vault");
    std::fs::write(vault.join("custom.dat"), "{}").expect("store");
    std::os::unix::fs::symlink(
        vault.join("custom.dat"),
        hermes_home.join("auth/tokens.json"),
    )
    .expect("link");

    assert!(is_write_denied_with_roots(
        &vault.join("custom.dat"),
        None,
        Some(&hermes_home)
    ));
    assert!(!is_write_denied_with_roots(
        &vault.join("notes.md"),
        None,
        Some(&hermes_home)
    ));
}

#[cfg(unix)]
#[test]
fn write_deny_follows_a_dangling_link_at_a_top_level_store() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let hermes_home = tmp.path().join("profile");
    std::fs::create_dir_all(&hermes_home).expect("home");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&vault).expect("vault");
    for store in [".env", "auth.json", "mcp_auth.json", "hub_token"] {
        let target = vault.join(format!("new-{store}"));
        std::os::unix::fs::symlink(&target, hermes_home.join(store)).expect("link");
        assert!(
            is_write_denied_with_roots(&target, None, Some(&hermes_home)),
            "{store}"
        );
    }
    std::os::unix::fs::symlink(vault.join("new-auth"), hermes_home.join("auth"))
        .expect("auth link");

    assert!(is_write_denied_with_roots(
        &vault.join("new-auth").join("tokens.json"),
        None,
        Some(&hermes_home)
    ));
    assert!(!is_write_denied_with_roots(
        &vault.join("notes.md"),
        None,
        Some(&hermes_home)
    ));
}

#[test]
fn write_deny_refuses_a_hard_link_to_a_file_deep_in_a_protected_folder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let keys = home.join(".gnupg").join("private-keys-v1.d");
    std::fs::create_dir_all(&keys).expect("keys dir");
    let key = keys.join("ABCD.key");
    std::fs::write(&key, "x").expect("key");
    let alias = tmp.path().join("notes.txt");
    std::fs::hard_link(&key, &alias).expect("hard link");

    assert!(is_write_denied_with_roots(&alias, Some(&home), None));

    // 5-level deep subtree (past old depth-4 cap) stays protected too.
    let deep = home.join(".ssh").join("a/b/c/d/e");
    std::fs::create_dir_all(&deep).expect("deep dir");
    let deep_key = deep.join("id_deep");
    std::fs::write(&deep_key, "x").expect("deep key");
    let deep_alias = tmp.path().join("deep-notes.txt");
    std::fs::hard_link(&deep_key, &deep_alias).expect("deep hard link");
    assert!(is_write_denied_with_roots(&deep_alias, Some(&home), None));
}

#[test]
fn write_deny_allows_unrelated_multiply_linked_file_past_4096_protected_entries() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let many = home.join(".ssh").join("many");
    let elsewhere = tmp.path().join("work");
    std::fs::create_dir_all(&many).expect("many");
    std::fs::create_dir_all(&elsewhere).expect("work");
    for i in 0..4_100 {
        std::fs::write(many.join(format!("entry-{i}")), "x").expect("entry");
    }
    let plain = elsewhere.join("plain.txt");
    std::fs::write(&plain, "x").expect("plain");
    std::fs::hard_link(&plain, elsewhere.join("plain-2.txt")).expect("plain link");
    assert!(
        !is_write_denied_with_roots(&plain, Some(&home), None),
        "unrelated multiply-linked file denied due to protected entry count"
    );
    let protected_alias = elsewhere.join("leak-4099.txt");
    std::fs::hard_link(many.join("entry-4099"), &protected_alias).expect("protected alias");
    assert!(is_write_denied_with_roots(
        &protected_alias,
        Some(&home),
        None
    ));
}

#[test]
fn ordinary_single_link_write_skips_protected_subtrees_and_seen_dedups_auth_subfolders() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    let auth_sub = hermes_home.join("auth").join("nested");
    let ssh_sub = home.join(".ssh").join("cache");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&auth_sub).expect("auth_sub");
    std::fs::create_dir_all(&ssh_sub).expect("ssh_sub");
    std::fs::create_dir_all(&work).expect("work");
    let token = auth_sub.join("token.json");
    std::fs::write(&token, "{}").expect("token");
    std::fs::write(ssh_sub.join("id_ed25519"), "k").expect("key");
    let plain = work.join("note.txt");
    std::fs::write(&plain, "ok").expect("plain");

    SUBTREE_DIRS_READ.with(|r| r.set(0));
    assert!(!is_write_denied_with_roots(
        &plain,
        Some(&home),
        Some(&hermes_home)
    ));
    assert_eq!(SUBTREE_DIRS_READ.with(std::cell::Cell::get), 0);

    let token_alias = work.join("token_alias.json");
    std::fs::hard_link(&token, &token_alias).expect("hard link");
    let unrelated_link = work.join("other_a.txt");
    std::fs::write(&unrelated_link, "x").expect("unrelated");
    std::fs::hard_link(&unrelated_link, work.join("other_b.txt")).expect("other link");
    SUBTREE_DIRS_READ.with(|r| r.set(0));
    assert!(!is_write_denied_with_roots(
        &unrelated_link,
        Some(&home),
        Some(&hermes_home)
    ));
    // 4 unique dirs: auth, auth/nested, .ssh, .ssh/cache -> auth/nested visited once.
    assert_eq!(SUBTREE_DIRS_READ.with(std::cell::Cell::get), 4);
    assert!(is_write_denied_with_roots(
        &token_alias,
        Some(&home),
        Some(&hermes_home)
    ));

    #[cfg(unix)]
    {
        let vault = tmp.path().join("vault");
        std::fs::create_dir_all(vault.join("kube/sub")).expect("vault kube");
        let linked_cfg = vault.join("kube/sub/config");
        std::fs::write(&linked_cfg, "k").expect("cfg");
        std::os::unix::fs::symlink(vault.join("kube"), home.join(".kube")).expect("kube link");
        assert!(is_write_denied_with_roots(&linked_cfg, Some(&home), None));
    }
}

#[test]
fn linux_mountinfo_escapes_are_decoded_and_trigger_bind_mount_subtree_scan() {
    let parsed = parse_linux_mounts(
            "10 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw\n\
             20 10 8:1 /home/u/.ssh /mnt/tab\\011nl\\012bs\\134sp\\040lit\\134040 rw - ext4 /dev/sda1 rw\n",
        )
        .expect("mounts");
    assert_eq!(parsed[0], PathBuf::from("/mnt/tab\tnl\nbs\\sp lit\\040"));
    assert_eq!(parsed[1], PathBuf::from("/"));

    #[cfg(target_os = "linux")]
    {
        struct ResetMountinfo;
        impl Drop for ResetMountinfo {
            fn drop(&mut self) {
                TEST_LINUX_MOUNTINFO.with(|cell| *cell.borrow_mut() = None);
            }
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".ssh")).expect("ssh");
        std::fs::write(home.join(".ssh/id_ed25519"), "k").expect("key");
        let mnt = tmp.path().join("mnt\t\n\\ sp");
        std::fs::create_dir_all(&mnt).expect("mnt");
        let alias = mnt.join("id_ed25519");
        std::fs::write(&alias, "x").expect("alias");
        let canon_mnt = std::fs::canonicalize(&mnt).expect("canon mnt");
        let escaped = canon_mnt
            .to_string_lossy()
            .replace('\\', r"\134")
            .replace(' ', r"\040")
            .replace('\t', r"\011")
            .replace('\n', r"\012");
        let table = format!(
            "10 1 8:1 / / rw - ext4 /dev/sda1 rw\n20 10 8:1 /x {escaped} rw - ext4 /dev/sda1 rw\n"
        );
        let _reset = ResetMountinfo;
        TEST_LINUX_MOUNTINFO.with(|cell| *cell.borrow_mut() = Some(table));
        SUBTREE_DIRS_READ.with(|r| r.set(0));
        assert!(!is_write_denied_with_roots(&alias, Some(&home), None));
        assert!(
            SUBTREE_DIRS_READ.with(std::cell::Cell::get) > 0,
            "escaped bind mountpoint skipped protected subtree scan"
        );
    }
}

/// The loopback share names a local file under a path the path rules do
/// not know; it is the same file, with one link. Skipped where the
/// administrative share cannot be reached.
#[cfg(windows)]
#[test]
fn write_deny_refuses_a_protected_file_through_the_loopback_share() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    let deep = home.join(".ssh").join("a/b/c/d/e");
    std::fs::create_dir_all(&deep).expect("ssh deep");
    std::fs::create_dir_all(&hermes_home).expect("profile");
    std::fs::write(hermes_home.join(".env"), "x").expect("env");
    std::fs::write(home.join(".ssh").join("authorized_keys"), "x").expect("keys");
    std::fs::write(deep.join("id_ed25519"), "x").expect("deep key");
    for local in [
        hermes_home.join(".env"),
        home.join(".ssh").join("authorized_keys"),
        deep.join("id_ed25519"),
    ] {
        let local = local.to_string_lossy().to_string();
        let (drive, rest) = local.split_once(":\\").expect("tempdir has a drive letter");
        let share = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
        if std::fs::metadata(&share).is_ok() {
            assert!(is_write_denied_with_roots(
                &share,
                Some(&home),
                Some(&hermes_home),
            ));
        }
    }
}

#[test]
fn write_deny_refuses_a_hard_link_to_a_protected_file_under_another_name() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = home.join(".hermes");
    let elsewhere = tmp.path().join("work");
    for dir in [
        hermes_home.join("auth"),
        home.join(".ssh"),
        home.join(".claude"),
        elsewhere.clone(),
    ] {
        std::fs::create_dir_all(dir).expect("dir");
    }
    for (index, protected) in [
        hermes_home.join(".env"),
        hermes_home.join("auth").join("tokens.json"),
        home.join(".ssh").join("id_ed25519"),
        home.join(".bashrc"),
        home.join(".claude").join(".credentials.json"),
    ]
    .iter()
    .enumerate()
    {
        std::fs::write(protected, "x").expect("protected file");
        let alias = elsewhere.join(format!("notes-{index}.txt"));
        std::fs::hard_link(protected, &alias).expect("hard link");
        let p_disp = protected.display();
        assert!(
            is_write_denied_with_roots(&alias, Some(&home), Some(&hermes_home)),
            "a hard link to {p_disp} was writable"
        );
    }

    // A multiply-linked file that is no protected file stays writable.
    let plain = elsewhere.join("plain.txt");
    std::fs::write(&plain, "x").expect("plain");
    std::fs::hard_link(&plain, elsewhere.join("plain-2.txt")).expect("plain link");
    assert!(!is_write_denied_with_roots(
        &plain,
        Some(&home),
        Some(&hermes_home)
    ));
}

#[test]
fn write_deny_expands_tilde_against_home_root() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("home");

    assert!(is_write_denied_with_roots(
        Path::new("~/.ssh/id_rsa"),
        Some(&home),
        None
    ));
    assert!(is_write_denied_with_roots(
        Path::new("~/.netrc"),
        Some(&home),
        None
    ));
}

#[test]
fn write_safe_root_sandboxes_non_static_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let safe_root = tmp.path().join("workspace");
    let outside = tmp.path().join("other/file.txt");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&safe_root).expect("safe root");

    assert!(!is_write_denied_with_roots_and_safe_root(
        &safe_root,
        Some(&home),
        None,
        Some(&safe_root)
    ));
    assert!(!is_write_denied_with_roots_and_safe_root(
        &safe_root.join("subdir/file.txt"),
        Some(&home),
        None,
        Some(&safe_root)
    ));
    assert!(is_write_denied_with_roots_and_safe_root(
        &outside,
        Some(&home),
        None,
        Some(&safe_root)
    ));
    assert!(is_write_denied_with_roots_and_safe_root(
        &home.join(".ssh/id_rsa"),
        Some(&home),
        None,
        Some(&home)
    ));
}

#[test]
fn write_deny_judges_the_path_after_folding_dots_and_separators() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("home");

    for path in [
        "//etc/passwd",
        "/etc/./shadow",
        "/etc/../etc/sudoers.d/x",
        "/tmp/../etc/systemd/system/evil.service",
        "/etc/nonexistent/../hosts",
    ] {
        assert!(
            is_write_denied_with_roots(Path::new(path), Some(&home), None),
            "{path} should be denied"
        );
    }
    assert!(is_write_denied_with_roots(
        &home.join("project/../.ssh/authorized_keys"),
        Some(&home),
        None
    ));
    assert!(is_write_denied_with_roots(
        Path::new("~/project/../.netrc"),
        Some(&home),
        None
    ));
    assert!(!is_write_denied_with_roots(
        &home.join("project/./src/../main.rs"),
        Some(&home),
        None
    ));
}

#[cfg(unix)]
#[test]
fn write_deny_refuses_device_and_kernel_pseudo_filesystems() {
    let denied = |path: &str| is_write_denied_with_roots(Path::new(path), None, None);
    for path in [
        "/dev/null",
        "/dev/zero",
        "/proc/sysrq-trigger",
        "/proc/sys/vm/drop_caches",
        "/sys/kernel/debug",
        "/dev",
        "/DEV/sda",
        // The `/dev/shm` exemption covers nothing else.
        "/dev/shmx",
        "/dev/shm/../null",
        "//dev/shm/../../dev/sda",
        "/dev/mqueue/q",
    ] {
        assert!(denied(path), "{path} should be denied");
    }
    // A relative path that climbs from the working folder into `/proc`.
    assert!(denied(
        format!("{}proc/sysrq-trigger", "../".repeat(64)).as_str()
    ));
    for path in ["/dev/shm/hermes-scratch.txt", "/devices/x", "/sysroot/x"] {
        assert!(!denied(path), "{path} should be allowed");
    }
}

#[test]
fn windows_device_namespaces_and_dos_device_names_are_detected() {
    for path in [
        r"\\.\PhysicalDrive0",
        r"\\.\NUL",
        r"\\.\pipe\hermes",
        "//./NUL",
        r"\\.",
        r"\\?",
        r"\\?\abé",
        r"\\?\🦀x",
        r"\\?\GLOBALROOT\Device\Harddisk0\Partition1",
        r"\\?\globalroot\Device\Null",
        "//?/GLOBALROOT/Device/Null",
        r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\file.txt",
        r"\\?\NUL",
        r"C:\tmp\NUL",
        r"C:\tmp\nul.txt",
        r"C:\tmp\CON",
        r"C:\tmp\con .log",
        r"C:\tmp\CONIN$",
        r"C:\tmp\conout$.txt",
        r"C:\tmp\PRN",
        r"C:\tmp\AUX:stream",
        r"C:\tmp\COM1",
        r"C:\tmp\com9.txt",
        r"C:\tmp\COM¹.txt",
        r"C:\tmp\com³",
        r"C:\tmp\LPT1",
        r"C:\tmp\lpt9.log",
        r"C:\tmp\LPT².txt",
        r"C:\tmp\NUL\child.txt",
        r"\\?\C:\tmp\NUL.txt",
    ] {
        assert!(
            is_windows_device_form(Path::new(path)),
            "{path} should be detected as a Windows device path"
        );
    }
    for path in [
        r"C:\tmp\notes.txt",
        r"C:\tmp\null.txt",
        r"C:\tmp\console.rs",
        r"C:\tmp\com0.txt",
        r"C:\tmp\com10.txt",
        r"C:\tmp\lpt0.txt",
        r"C:\tmp\éa1",
        r"\\?\C:\Users\demo\notes.txt",
        r"\\?\UNC\server\share\notes.txt",
    ] {
        assert!(
            !is_windows_device_form(Path::new(path)),
            "{path} should be allowed"
        );
    }
    #[cfg(windows)]
    {
        for path in [
            r"\\.\NUL",
            r"\\?\GLOBALROOT\Device\Null",
            r"C:\tmp\NUL",
            r"C:\tmp\COM1.txt",
        ] {
            assert!(
                is_write_denied_with_roots(Path::new(path), None, None),
                "{path} should be write-denied on Windows"
            );
            let err = CredentialGuard::path_only()
                .check_write_access(Path::new(path), "")
                .expect_err(path);
            assert!(
                err.to_string()
                    .contains("device or kernel pseudo-filesystem"),
                "{err}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn write_deny_follows_links_into_pseudo_filesystems() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for (name, target) in [
        ("alias", "/dev/null"),
        ("devdir", "/dev"),
        ("pts", "/dev/pts"),
    ] {
        std::os::unix::fs::symlink(target, tmp.path().join(name)).expect("symlink");
    }
    // `pts` dangles where there is no `/dev/pts` (macOS), and is refused as unjudgeable.
    assert!(is_write_denied_with_roots(
        &tmp.path().join("pts/../null"),
        None,
        None
    ));
    // `devdir/new` is a move or write into `/dev` through a linked folder.
    for name in ["alias", "devdir/new"] {
        let path = tmp.path().join(name);
        assert!(is_write_denied_with_roots(&path, None, None), "{name}");
        let err = CredentialGuard::path_only()
            .check_write_access(&path, "")
            .expect_err(name);
        assert!(
            err.to_string()
                .contains("device or kernel pseudo-filesystem"),
            "{err}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn write_deny_keeps_dev_shm_writable_but_not_its_links_to_devices() {
    let scratch = tempfile::tempdir_in("/dev/shm").expect("/dev/shm scratch");
    std::os::unix::fs::symlink("/dev/null", scratch.path().join("nl")).expect("symlink");
    std::os::unix::fs::symlink("/dev/pts", scratch.path().join("pts")).expect("symlink");
    let denied = |name: &str| is_write_denied_with_roots(&scratch.path().join(name), None, None);
    assert!(!denied("notes.txt"));
    assert!(denied("nl"));
    assert!(denied("pts/../null"));
}

#[cfg(unix)]
#[test]
fn write_deny_follows_symlinked_parents() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let workspace = tmp.path().join("workspace");
    let outside = tmp.path().join("outside");
    for dir in [home.join(".ssh"), workspace.clone(), outside.clone()] {
        std::fs::create_dir_all(dir).expect("dir");
    }
    std::os::unix::fs::symlink(home.join(".ssh"), workspace.join("keys")).expect("symlink");
    std::os::unix::fs::symlink(&outside, workspace.join("escape")).expect("symlink");

    assert!(is_write_denied_with_roots(
        &workspace.join("keys/authorized_keys"),
        Some(&home),
        None
    ));
    // The write creates `missing`, so `missing/..` is the workspace and
    // `keys` is followed.
    assert!(is_write_denied_with_roots(
        &workspace.join("missing/../keys/config"),
        Some(&home),
        None
    ));
    // A link out of the safe root does not keep its writes inside it.
    assert!(is_write_denied_with_roots_and_safe_root(
        &workspace.join("escape/file.txt"),
        Some(&home),
        None,
        Some(&workspace)
    ));
    assert!(!is_write_denied_with_roots_and_safe_root(
        &workspace.join("src/new/file.txt"),
        Some(&home),
        None,
        Some(&workspace)
    ));
}

#[cfg(unix)]
#[test]
fn write_deny_refuses_a_dangling_symlink_whose_target_it_cannot_judge() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    let link = tmp.path().join("notes.txt");
    // Writing through the link would create the missing target.
    std::os::unix::fs::symlink(home.join(".ssh/authorized_keys"), &link).expect("symlink");
    assert!(is_write_denied_with_roots(&link, Some(&home), None));
}

#[cfg(unix)]
#[test]
fn write_deny_refuses_a_symlink_that_resolves_only_once_the_write_creates_a_directory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let workspace = tmp.path().join("work");
    std::fs::create_dir_all(home.join(".ssh")).expect("home");
    std::fs::create_dir_all(&workspace).expect("workspace");
    // `keys` resolves to the home's `.ssh` once the write has created
    // `missing` on its way through `missing/..`.
    std::os::unix::fs::symlink(
        workspace.join("missing/../../home/.ssh"),
        workspace.join("keys"),
    )
    .expect("symlink");
    assert!(is_write_denied_with_roots(
        &workspace.join("missing/../keys/config"),
        Some(&home),
        None
    ));
}

#[test]
fn write_deny_refuses_tilde_user_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    // The local backend expands `~user` to that account's home.
    assert!(is_write_denied_with_roots(
        Path::new("~someone/.ssh/authorized_keys"),
        Some(&home),
        None
    ));
    assert!(!is_write_denied_with_roots(
        &home.join("~draft.txt"),
        Some(&home),
        None
    ));
    // Not a user name, so the backend writes it as written.
    assert!(!is_write_denied_with_roots(
        Path::new("~draft!.txt"),
        Some(&home),
        None
    ));
}

#[test]
fn write_deny_expands_tilde_as_the_local_backend_does() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    // `~//` is the home itself.
    let denied = with_env(
        &[
            ("HOME", Some(&home)),
            ("TERMINAL_CWD", None),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || is_write_denied(Path::new("~//.ssh/authorized_keys")),
    );
    assert!(denied);
    // With `HOME` empty the backend writes `~/x` to `x` under the process
    // directory, not under the account's home.
    let cwd = std::env::current_dir().expect("cwd");
    let denied = with_env(
        &[
            ("HOME", Some(Path::new(""))),
            ("TERMINAL_CWD", None),
            ("HERMES_WRITE_SAFE_ROOT", Some(&cwd)),
        ],
        || is_write_denied(Path::new("~/notes.txt")),
    );
    assert!(!denied);
}

#[test]
fn write_deny_does_not_take_an_expanded_tilde_path_for_a_user_name() {
    // With `HOME` empty the backend writes `~/~draft/notes.txt` to
    // `~draft/notes.txt` under the process directory: not a `~user` path.
    let denied = with_env(
        &[
            ("HOME", Some(Path::new(""))),
            ("TERMINAL_CWD", None),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || is_write_denied(Path::new("~/~draft/notes.txt")),
    );
    assert!(!denied);
}

#[test]
fn write_deny_expands_tilde_only_once() {
    // With `HOME` empty the backend writes `~/~/notes.txt` to
    // `~/notes.txt` under the process directory, so a safe root that
    // holds only the account's `~/notes.txt` must not admit it.
    let account_home = with_env(&[("HOME", Some(Path::new("")))], dirs::home_dir)
        .expect("the account's home directory");
    let denied = with_env(
        &[
            ("HOME", Some(Path::new(""))),
            ("TERMINAL_CWD", None),
            (
                "HERMES_WRITE_SAFE_ROOT",
                Some(&account_home.join("notes.txt")),
            ),
        ],
        || is_write_denied(Path::new("~/~/notes.txt")),
    );
    assert!(denied);
}

#[test]
fn write_deny_keeps_home_rules_when_home_is_unset() {
    let _lock = hermes_config::managed_gateway::test_lock::lock();
    let saved = std::env::var_os("HOME");
    std::env::remove_var("HOME");
    let home = std::env::home_dir();
    let denied = home
        .as_ref()
        .map(|home| is_write_denied(&home.join(".ssh/authorized_keys")));
    if let Some(saved) = saved {
        std::env::set_var("HOME", saved);
    }
    let home = home.expect("the account's home directory");
    assert_eq!(denied, Some(true), "{}", home.display());
}

/// Runs `check` with the given variables set (`None` removes one), under
/// the shared env lock, and restores them afterwards.
fn with_env<T>(vars: &[(&str, Option<&Path>)], check: impl FnOnce() -> T) -> T {
    let _lock = hermes_config::managed_gateway::test_lock::lock();
    let saved: Vec<_> = vars
        .iter()
        .map(|(key, _)| (*key, std::env::var_os(key)))
        .collect();
    for (key, value) in vars {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(check));
    for (key, value) in saved {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

#[test]
fn write_deny_judges_relative_paths_from_the_terminal_directory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let project = home.join("project");
    std::fs::create_dir_all(&project).expect("project");
    let denied = with_env(
        &[
            ("HOME", Some(&home)),
            ("TERMINAL_CWD", Some(&project)),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || {
            (
                is_write_denied(Path::new("../.ssh/authorized_keys")),
                is_write_denied(Path::new("src/main.rs")),
            )
        },
    );
    assert_eq!(denied, (true, false));
}

#[test]
fn write_deny_protects_the_default_home_env_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    let denied = with_env(
        &[
            ("HOME", Some(&home)),
            ("HERMES_HOME", None),
            ("REFORMED_AGENT_HOME", None),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || is_write_denied(&hermes_config::hermes_home().join(".env")),
    );
    assert!(denied);
}

#[test]
fn write_deny_protects_the_configured_auth_store() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("profile");
    let store = tmp.path().join("provider-state.json");
    let configured = PathBuf::from(format!("  {}  ", store.display()));

    with_env(
        &[
            ("HERMES_HOME", Some(&home)),
            ("HERMES_AUTH_FILE", Some(&configured)),
            ("HERMES_WRITE_SAFE_ROOT", Some(tmp.path())),
        ],
        || {
            assert!(is_write_denied(&store));
            assert!(is_link_target_write_denied(&store));
            // The safe root confines the file tools only.
            let outside = tmp
                .path()
                .with_file_name("hermes-outside-the-safe-root.txt");
            assert!(is_write_denied(&outside));
            assert!(!is_link_target_write_denied(&outside));
            assert!(is_write_denied(&home.join("auth.json")));
            assert!(!is_write_denied(
                &tmp.path().join("provider-state-notes.json")
            ));
            #[cfg(unix)]
            {
                let target = Path::new("linked-provider-state.json");
                std::os::unix::fs::symlink(target, &store).expect("store symlink");
                assert!(is_write_denied(&tmp.path().join(target)));
            }
        },
    );
}

#[test]
fn write_deny_resolves_relative_auth_override_from_the_process_directory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let relative_store = Path::new("relative-provider-state.json");
    let process_dir = std::env::current_dir().expect("process directory");
    let store = process_dir.join(relative_store);

    with_env(
        &[
            ("HERMES_AUTH_FILE", Some(relative_store)),
            ("TERMINAL_CWD", Some(tmp.path())),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || {
            assert!(is_write_denied(&store));
            assert!(is_link_target_write_denied(&store));
            assert!(!is_write_denied(relative_store));
        },
    );
}

#[test]
fn write_deny_allows_the_temporary_directory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    // On macOS this resolves into /private/var/folders.
    assert!(!is_write_denied_with_roots(
        &std::env::temp_dir().join("scratch.txt"),
        Some(&home),
        None
    ));
}

#[test]
fn write_deny_allows_the_shared_temporary_directory_on_macos() {
    // macOS `/var/tmp` resolves to `/private/var/tmp`.
    assert!(!is_write_denied_with_roots(
        Path::new("/private/var/tmp/scratch.txt"),
        None,
        None
    ));
}

#[test]
fn write_deny_keeps_home_rules_when_home_is_empty() {
    let denied = with_env(&[("HOME", Some(Path::new("")))], || {
        dirs::home_dir().map(|home| is_write_denied(&home.join(".ssh/authorized_keys")))
    });
    assert_eq!(denied, Some(true));
}

#[test]
fn write_safe_root_expands_tilde_and_ignores_absent_root() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");

    assert!(!is_write_denied_with_roots_and_safe_root(
        &workspace.join("file.txt"),
        Some(&home),
        None,
        Some(Path::new("~/workspace"))
    ));
    assert!(!is_write_denied_with_roots_and_safe_root(
        &tmp.path().join("regular.txt"),
        Some(&home),
        None,
        None
    ));
    assert!(is_write_denied_with_roots_and_safe_root(
        &tmp.path().join("regular.txt"),
        Some(&home),
        None,
        Some(Path::new("~otheruser/safe"))
    ));
}

#[test]
fn covers_credential_guard_edge_helpers() {
    let _ = CredentialGuard::default();
    assert!(is_protected_file_with_extra(
        Path::new("/tmp/custom.key"),
        &["custom.key".to_string()]
    ));
    assert_eq!(store_key(Path::new(":stream")), PathBuf::from(":stream"));
    assert!(judge_write(Path::new("~otheruser/file"), None));
    assert_eq!(
        expand_home(Path::new("~"), Some(Path::new("/home/u"))),
        Some(PathBuf::from("/home/u"))
    );
    assert_eq!(
        expand_home(Path::new("~/x"), None),
        Some(PathBuf::from("~/x"))
    );
    assert_eq!(fold_dots(Path::new("/a/./b")), PathBuf::from("/a/b"));
    assert!(resolve_components(Path::new("./file.txt")).is_some());

    let tmp = tempfile::tempdir().unwrap();
    let (_, unlisted) = collect_profile_homes(
        vec![tmp.path().to_path_buf()],
        tmp.path().join("profiles"),
        [Err(std::io::Error::other("io"))].into_iter(),
    );
    assert!(unlisted.is_some());

    let protected = ProtectedPaths::with_roots(Some(tmp.path()), Some(tmp.path()));
    #[cfg(unix)]
    {
        let dangling = tmp.path().join("dangling");
        std::os::unix::fs::symlink(tmp.path().join("missing-target"), &dangling).unwrap();
        assert!(protected.contains(&dangling));
        assert!(protected.removed_by(&dangling).is_some());
    }
    #[cfg(not(unix))]
    let _ = protected;

    assert_eq!(decode_mountinfo_path(r"\777"), PathBuf::from(r"\777"));
    assert_eq!(decode_mountinfo_path(r"\xyz"), PathBuf::from(r"\xyz"));
    assert_eq!(fold_dots(Path::new("./a/./b")), PathBuf::from("a/b"));
    assert!(is_protected_file_with_extra(
        Path::new("custom.cfg"),
        &["custom.cfg".to_string()]
    ));
    assert!(!is_protected_file_with_extra(
        Path::new("other.txt"),
        &["custom.cfg".to_string()]
    ));
    assert!(parse_linux_mounts("").is_none());
    #[cfg(target_os = "linux")]
    {
        assert!(may_have_single_link_alias(
            tmp.path(),
            &tmp.path().join("missing-store"),
            Some(&[]),
        ));
        assert!(may_have_single_link_alias(
            Path::new("/proc/self/fd/0"),
            tmp.path(),
            Some(&[]),
        ));
        assert!(may_have_single_link_alias(
            Path::new("/tmp/x"),
            tmp.path(),
            None,
        ));
    }
    #[cfg(not(target_os = "linux"))]
    {
        assert!(may_have_single_link_alias(
            tmp.path(),
            &tmp.path().join("missing-store"),
        ));
    }
    #[cfg(windows)]
    {
        assert!(may_have_single_link_alias(
            Path::new(r"\\localhost\C$\foo"),
            tmp.path(),
        ));
        assert!(may_have_single_link_alias(
            Path::new("relative.txt"),
            tmp.path(),
        ));
    }
}
