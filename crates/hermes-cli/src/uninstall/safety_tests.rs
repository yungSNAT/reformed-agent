use super::*;

#[test]
fn mountinfo_parser_decodes_octal_and_non_utf8_and_fails_closed_on_malformed() {
    let sample = b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
                   45 22 8:1 /srv /home/u/my\\040dir\\377bind rw - ext4 /dev/sda1 rw\n";
    let targets = parse_mountinfo_targets(sample).unwrap();
    assert_eq!(targets.len(), 2);
    assert!(targets.contains(b"/".as_slice()));
    assert!(targets.contains(b"/home/u/my dir\xffbind".as_slice()));

    assert!(parse_mountinfo_targets(b"").is_err());
    assert!(parse_mountinfo_targets(b"1 2 3\n").is_err());
    assert!(parse_mountinfo_targets(b"1 2 8:1 / /missing-sep rw ext4 /dev/sda1 rw\n").is_err());
    assert!(parse_mountinfo_targets(b"1 2 8:1 / /short-tail rw - ext4 /dev/sda1\n").is_err());
    assert!(parse_mountinfo_targets(b"1 2 8:1 / relative/path rw - ext4 /dev/sda1 rw\n").is_err());
    assert!(parse_mountinfo_targets(b"1 2 8:1 / /nul\\000byte rw - ext4 /dev/sda1 rw\n").is_err());
    assert!(parse_mountinfo_targets(b"1 2 8:1 / /bad\\999 rw - ext4 /dev/sda1 rw\n").is_err());
    assert!(parse_mountinfo_targets(b"1 2 8:1 / /trunc\\04 rw - ext4 /dev/sda1 rw\n").is_err());
}

#[test]
fn backing_path_alias_refuses_bind_mounted_protected_subdirs_and_allows_separate_home() {
    let mountinfo = b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
                      30 22 8:2 / /home rw - ext4 /dev/sda2 rw\n\
                      45 22 8:2 /u/.hermes/sub /tmp/alias rw - ext4 /dev/sda2 rw\n\
                      46 22 8:1 /etc/ssl /tmp/etc_alias rw - ext4 /dev/sda1 rw\n";
    let entries = parse_mountinfo_entries(mountinfo).unwrap();
    let prefixes = vec![b"/home/u/.hermes".to_vec(), b"/etc".to_vec()];
    let exacts = vec![b"/home".to_vec(), b"/home/u".to_vec()];

    // Bind-mounted protected subdir and nested targets beneath it are refused.
    assert!(backing_path_aliases_protected(b"/tmp/alias", &prefixes, &exacts, &entries).unwrap());
    assert!(
        backing_path_aliases_protected(b"/tmp/alias/nested", &prefixes, &exacts, &entries).unwrap()
    );
    assert!(
        backing_path_aliases_protected(b"/tmp/etc_alias/certs", &prefixes, &exacts, &entries)
            .unwrap()
    );

    // Normal installation on separately mounted /home filesystem is allowed.
    assert!(!backing_path_aliases_protected(
        b"/home/u/.reformed-agent",
        &prefixes,
        &exacts,
        &entries
    )
    .unwrap());
    // Exact protected root /home itself is still refused.
    assert!(backing_path_aliases_protected(b"/home", &prefixes, &exacts, &entries).unwrap());

    // Protected subtree spanning a separate nested mount (8:3 mounted inside /home/u/.hermes/data)
    // accessed through an alternate mount (/mnt/alt) is refused whilst /home/u/.reformed-agent stays allowed.
    let multi_mount = b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
                        30 22 8:2 / /home rw - ext4 /dev/sda2 rw\n\
                        40 30 8:3 / /home/u/.hermes/data rw - ext4 /dev/sda3 rw\n\
                        41 22 8:3 /sub /mnt/alt rw - ext4 /dev/sda3 rw\n";
    let multi_entries = parse_mountinfo_entries(multi_mount).unwrap();
    assert!(
        backing_path_aliases_protected(b"/mnt/alt/nested", &prefixes, &exacts, &multi_entries)
            .unwrap()
    );
    assert!(!backing_path_aliases_protected(
        b"/home/u/.reformed-agent",
        &prefixes,
        &exacts,
        &multi_entries
    )
    .unwrap());

    // Fail closed if a protected path has no containing mount.
    let no_root = b"30 22 8:2 / /home rw - ext4 /dev/sda2 rw\n";
    let no_root_entries = parse_mountinfo_entries(no_root).unwrap();
    assert!(backing_path_aliases_protected(
        b"/home/u/.reformed-agent",
        &prefixes,
        &exacts,
        &no_root_entries
    )
    .is_err());
}

#[test]
fn preflight_scan_refuses_regular_file_bind_mount_with_zero_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let boundary = fs::canonicalize(dir.path()).unwrap();
    let file = boundary.join("bound.txt");
    fs::write(&file, "secret").unwrap();
    let canon_file = fs::canonicalize(&file).unwrap();
    let mut mounts = HashSet::new();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        mounts.insert(canon_file.as_os_str().as_bytes().to_vec());
    }
    #[cfg(not(unix))]
    {
        mounts.insert(canon_file.as_os_str().as_encoded_bytes().to_vec());
    }
    #[cfg(unix)]
    let root_dev = {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(&boundary).unwrap().dev()
    };
    let err = preflight_scan_tree(
        &boundary,
        &boundary,
        0,
        #[cfg(unix)]
        root_dev,
        &mounts,
    )
    .unwrap_err();
    assert!(err.to_string().contains("bind-mount boundary"));
    assert!(file.is_file());
}

#[test]
fn strip_trailing_curdir_normalises_symlink_spellings() {
    assert_eq!(
        strip_trailing_curdir(Path::new("/tmp/link/./.")),
        Path::new("/tmp/link")
    );
    assert_eq!(
        strip_trailing_curdir(Path::new("/tmp/link/")),
        Path::new("/tmp/link")
    );
}

#[cfg(unix)]
#[test]
fn inode_alias_check_catches_protected_prefix_and_allows_normal_sibling() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("home");
    let upstream = fake_home.join(".hermes");
    let nested = upstream.join("sub");
    let ok_home = fake_home.join(".reformed-agent");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir_all(&ok_home).unwrap();
    assert!(shares_inode_with_protected_prefix(
        &nested,
        std::slice::from_ref(&upstream),
        std::slice::from_ref(&fake_home)
    )
    .unwrap());
    assert!(shares_inode_with_protected_prefix(
        &fake_home,
        std::slice::from_ref(&upstream),
        std::slice::from_ref(&fake_home)
    )
    .unwrap());
    assert!(!shares_inode_with_protected_prefix(
        &ok_home,
        std::slice::from_ref(&upstream),
        std::slice::from_ref(&fake_home)
    )
    .unwrap());
}

#[test]
fn state_db_family_matches_suffixes_including_raw_non_utf8() {
    assert!(is_state_db_family(OsStr::new("state.db")));
    assert!(is_state_db_family(OsStr::new("state.db-wal")));
    assert!(is_state_db_family(OsStr::new("state.db-shm")));
    assert!(is_state_db_family(OsStr::new("state.db-journal")));
    assert!(is_state_db_family(OsStr::new("state.db.bak")));
    assert!(!is_state_db_family(OsStr::new("state.db_other")));
    assert!(!is_state_db_family(OsStr::new("other.db")));
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let raw = OsStr::from_bytes(b"state.db-\xffbak");
        assert!(is_state_db_family(raw));
    }
}
