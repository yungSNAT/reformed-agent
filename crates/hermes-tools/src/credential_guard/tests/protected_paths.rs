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
