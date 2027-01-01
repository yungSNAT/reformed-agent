// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[test]
fn write_deny_matches_upstream_sensitive_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&hermes_home).expect("profile");
    assert_upstream_sensitive_system_paths(&home, &hermes_home);
    assert_upstream_sensitive_home_and_safe_paths(&home, &hermes_home);
}

fn assert_upstream_sensitive_system_paths(home: &Path, hermes_home: &Path) {
    for path in [
        "/etc/shadow",
        "/etc/passwd",
        "/etc/sudoers",
        "/etc/hosts",
        "/private/etc/hosts",
        "/private/etc/passwd",
        "/private/etc/shadow",
        "/private/etc/sudoers",
        "/etc/sudoers.d/custom",
        "/etc/systemd/system/evil.service",
        "/private/etc/ssh/sshd_config",
        "/private/etc/sudoers.d/custom",
        "/private/var/db/something",
        "/boot/grub/grub.cfg",
    ] {
        assert!(is_write_denied_with_roots(
            Path::new(path),
            Some(home),
            Some(hermes_home)
        ));
    }
}

fn assert_upstream_sensitive_home_and_safe_paths(home: &Path, hermes_home: &Path) {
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
            Some(home),
            Some(hermes_home)
        ));
    }

    assert!(is_write_denied_with_roots(
        &hermes_home.join(".env"),
        Some(home),
        Some(hermes_home)
    ));
    for safe in [
        hermes_home.join("config.yaml"),
        PathBuf::from("/tmp/safe_file.txt"),
        PathBuf::from("/home/user/project/main.py"),
    ] {
        assert!(!is_write_denied_with_roots(
            &safe,
            Some(home),
            Some(hermes_home)
        ));
    }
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
fn profile_names_and_windows_device_form_boundaries() {
    for valid in ["a", "0", "a1", "work_1", "work-1", &"a".repeat(64)] {
        assert!(is_profile_name(valid), "{valid}");
    }
    for invalid in ["", "_a", "-a", "a.b", "A", &"a".repeat(65)] {
        assert!(!is_profile_name(invalid), "{invalid}");
    }
    assert!(!is_windows_device_form(Path::new(r"\\?\C:")));
    assert!(is_windows_device_form(Path::new(r"\\?\C:foo")));
    assert!(is_windows_device_form(Path::new(r"\\?\AB\foo")));
    assert!(is_windows_device_form(Path::new(r"\\?\AB")));
}

#[test]
fn strip_windows_disk_prefix_handles_disk_verbatim_and_non_disk_forms() {
    for (input, expected) in [
        (r"C:\etc\passwd", r"\etc\passwd"),
        ("C:", ""),
        (r"\\?\C:\etc\passwd", r"\etc\passwd"),
        (r"\\?\C:", ""),
    ] {
        assert_eq!(
            strip_windows_disk_prefix(Path::new(input)),
            Path::new(expected),
            "{input}"
        );
    }
    for unchanged in [
        r"\\?\C:foo",
        r"\\?\1:\foo",
        r"\\?\AB\foo",
        r"\\?\A",
        r"\\?\UNC\server\share\etc\passwd",
        r"\\server\share\etc\passwd",
        "1:foo",
        "ab",
        "a",
    ] {
        assert_eq!(
            strip_windows_disk_prefix(Path::new(unchanged)),
            Path::new(unchanged),
            "{unchanged}"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let non_utf8 = PathBuf::from(std::ffi::OsString::from_vec(b"C:\\etc\\\xff".to_vec()));
        assert_eq!(strip_windows_disk_prefix(&non_utf8), non_utf8.as_path());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        // C:\boot\<unpaired surrogate> must still strip C: so prefix rules deny it.
        let wide: Vec<u16> = "C:\\boot\\".encode_utf16().chain([0xD800]).collect();
        let expected_wide: Vec<u16> = "\\boot\\".encode_utf16().chain([0xD800]).collect();
        let wtf8 = PathBuf::from(std::ffi::OsString::from_wide(&wide));
        let expected = PathBuf::from(std::ffi::OsString::from_wide(&expected_wide));
        assert_eq!(strip_windows_disk_prefix(&wtf8), expected.as_path());
    }
}

#[test]
fn decode_mountinfo_path_covers_octal_boundaries() {
    for (raw, expected) in [
        (r"/mnt/a\040b", "/mnt/a b"),
        (r"/mnt/a\041b", "/mnt/a!b"),
        ("/mnt/a040b", "/mnt/a040b"),
        (r"/mnt/\04", r"/mnt/\04"),
        (r"/mnt/\400", r"/mnt/\400"),
        (r"/mnt/\089", r"/mnt/\089"),
    ] {
        assert_eq!(decode_mountinfo_path(raw), PathBuf::from(expected), "{raw}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        assert_eq!(
            decode_mountinfo_path(r"/mnt/\377"),
            PathBuf::from(std::ffi::OsString::from_vec(b"/mnt/\xff".to_vec()))
        );
    }
}

#[test]
fn unix_single_link_alias_helpers_cover_boundaries() {
    assert!(macos_single_link_alias(Path::new("/System/Volumes/Data/x")));
    assert!(macos_single_link_alias(Path::new("/Volumes/Ext/x")));
    assert!(macos_single_link_alias(Path::new("/dev/fd/3")));
    assert!(!macos_single_link_alias(Path::new("/Users/a/x")));
    let root = [PathBuf::from("/")];
    assert!(linux_single_link_alias(
        Path::new("/proc/self/fd/1"),
        Path::new("/"),
        Some(&root)
    ));
    assert!(linux_single_link_alias(
        Path::new("/dev/fd/1"),
        Path::new("/"),
        Some(&root)
    ));
    assert!(linux_single_link_alias(
        Path::new("/tmp/x"),
        Path::new("/"),
        None
    ));
    assert!(linux_single_link_alias(
        Path::new("/mnt/x"),
        Path::new("/store"),
        Some(&[PathBuf::from("/mnt"), PathBuf::from("/")])
    ));
    assert!(!linux_single_link_alias(
        Path::new("/tmp/x"),
        Path::new("/"),
        Some(&root)
    ));
    assert!(linux_single_link_alias(
        Path::new("/tmp/x"),
        Path::new("/store"),
        Some(&[PathBuf::from("/store/sub"), PathBuf::from("/")])
    ));
}

#[test]
fn windows_single_link_alias_covers_disk_verbatim_and_non_disk_forms() {
    assert!(!windows_single_link_alias(
        Path::new(r"C:\a"),
        Path::new(r"c:\b"),
        Path::new(r"\\?\C:\c")
    ));
    assert!(!windows_single_link_alias(
        Path::new(r"\\?\C:"),
        Path::new("C:"),
        Path::new(r"C:\c")
    ));
    assert!(windows_single_link_alias(
        Path::new(r"C:\a"),
        Path::new(r"C:\b"),
        Path::new(r"D:\c")
    ));
    assert!(windows_single_link_alias(
        Path::new(r"C:\a"),
        Path::new(r"D:\b"),
        Path::new(r"C:\c")
    ));
    for non_disk in [r"\\127.0.0.1\c$\a", r"\\?\C:foo", r"1:\a", "ab", "a"] {
        assert!(
            windows_single_link_alias(Path::new(non_disk), Path::new(r"C:\b"), Path::new(r"C:\c")),
            "{non_disk}"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let non_utf8 = PathBuf::from(std::ffi::OsString::from_vec(vec![0xff]));
        assert!(windows_single_link_alias(
            &non_utf8,
            Path::new(r"C:\b"),
            Path::new(r"C:\c")
        ));
    }
}

#[test]
fn two_link_hard_link_into_protected_directory_is_denied() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = tmp.path().join("profile");
    let ssh_dir = home.join(".ssh");
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&ssh_dir).expect("ssh");
    std::fs::create_dir_all(&hermes_home).expect("profile");
    std::fs::create_dir_all(&elsewhere).expect("elsewhere");

    let nested = ssh_dir.join("nested_key");
    std::fs::write(&nested, "secret").expect("write");
    let alias = elsewhere.join("two-link-alias.txt");
    std::fs::hard_link(&nested, &alias).expect("hard link");
    assert!(is_write_denied_with_roots(
        &alias,
        Some(&home),
        Some(&hermes_home)
    ));
    let third = elsewhere.join("three-link-alias.txt");
    std::fs::hard_link(&nested, &third).expect("third hard link");
    assert!(is_write_denied_with_roots(
        &third,
        Some(&home),
        Some(&hermes_home)
    ));
}
