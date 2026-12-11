#[cfg(unix)]
use super::confined_fs::ConfinedFsError;
use super::tests::{open_tar_gz, write_tar_gz};
use super::*;
use std::collections::HashSet;
use tempfile::tempdir;

#[test]
fn s3_nested_member_under_regular_file_propagates_io_error() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    std::fs::write(hermes.join("a"), b"regular").unwrap();
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);

    for member in ["hermes/a/b/c", "hermes/a/b"] {
        let archive_path = tmp.path().join("notdir.tar.gz");
        write_tar_gz(&archive_path, &[(member, tar::EntryType::Regular, b"x")]);
        let mut archive = open_tar_gz(&archive_path);
        let err = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap_err();
        assert!(
            matches!(err, hermes_core::AgentError::Io(ref msg) if msg.starts_with("Create dir error: ")),
            "{member}: {err}"
        );
    }
    assert_eq!(std::fs::read(hermes.join("a")).unwrap(), b"regular");
}

#[test]
fn i1_unresolvable_hermes_disables_external_roots_and_backup_collection() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    let ov = home.join(".openviking");
    std::fs::create_dir_all(&ov).unwrap();
    std::fs::write(ov.join("auth.json"), b"{}").unwrap();

    let roots = ExternalRestoreRoots::from_declared_paths(&home, Path::new(""), [ov.clone()]);
    assert!(roots.resolve(Path::new(".openviking/auth.json"), false).is_none());
    assert!(collect_external_backup_files_from_paths([ov], Path::new(""), &home).is_empty());
}

#[test]
fn s6_newline_external_names_escape_to_single_line_and_reject_bad_confined_paths() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("escaped.tar.gz");
    write_tar_gz(
        &archive_path,
        &[(
            Path::new("external/.ssh/a\n  - forged"),
            tar::EntryType::Regular,
            b"bad",
        )],
    );

    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!(report.skipped_external, vec!["external/.ssh/a\\n  - forged"]);
    assert!(report
        .skipped_external
        .iter()
        .all(|line| !line.contains('\n') && !line.contains('\r')));

    assert!(ensure_confined_dir(&hermes, Path::new("../bad")).is_err());
    let missing_err = ensure_confined_dir(&tmp.path().join("missing"), Path::new("sub"))
        .expect_err("missing root fails");
    assert!(matches!(
        confined_fs_error_to_agent(missing_err),
        hermes_core::AgentError::Io(ref msg) if msg.starts_with("Create dir error: ")
    ));
    assert!(write_confined_file(&hermes, Path::new(""), &mut &b"x"[..], false).is_err());
    assert!(resolve_confined_target_io(Path::new("/"), Path::new(""))
        .unwrap()
        .is_none());
}

#[test]
fn s4_single_file_and_outside_guards_for_declared_backup_entries() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&hermes).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let single = home.join(".honcho.json");
    let out_file = outside.join("out.txt");
    std::fs::write(&single, b"{}").unwrap();
    std::fs::write(&out_file, b"out").unwrap();

    let collected = collect_external_backup_files_from_paths(
        [
            hermes.join("nested"),
            home.join(".missing-root"),
            single.clone(),
        ],
        &hermes,
        &home,
    );
    assert_eq!(collected.len(), 1);
    assert_eq!(collected[0].1, PathBuf::from("external/.honcho.json"));

    let home_res = home.canonicalize().unwrap();
    let hermes_res = hermes.canonicalize().unwrap();
    let mut seen = HashSet::new();
    assert!(resolve_declared_external_backup_entry(
        &out_file,
        &home_res.join(".honcho.json"),
        Path::new(".honcho.json"),
        &home_res,
        &hermes_res,
        &mut seen,
    )
    .is_none());
}

#[cfg(windows)]
#[test]
fn s5_windows_case_insensitive_duplicate_names_deduplicate_by_file_identity() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("case.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            (Path::new("external/.openviking/data"), tar::EntryType::Regular, b"v1"),
            (Path::new("external/.openviking/DATA"), tar::EntryType::Regular, b"v2"),
        ],
    );

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!((report.restored, report.restored_external), (1, 1));
    assert_eq!(std::fs::read_to_string(home.join(".openviking/data")).unwrap(), "v2");
}

#[cfg(unix)]
#[test]
fn s1_post_resolution_parent_and_leaf_symlink_swaps_fail_closed() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let (ov, sub, outside) = (
        home.join(".openviking"),
        home.join(".openviking/sub"),
        tmp.path().join("outside"),
    );
    for dir in [&hermes, &sub, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, [ov.clone()]);
    let plan = roots
        .resolve_plan(Path::new(".openviking/sub/auth.json"))
        .unwrap()
        .expect("resolved before swap");

    std::fs::remove_dir(&sub).unwrap();
    symlink(&outside, &sub).unwrap();
    let err = write_confined_file(&plan.root, &plan.confined_rel, &mut &b"secret"[..], true)
        .unwrap_err();
    assert!(matches!(err, ConfinedFsError::SymlinkRefused));
    assert!(confined_fs_error_to_agent(err).to_string().contains("refused symlink"));
    assert!(!outside.join("auth.json").exists());

    let dir_err = ensure_confined_dir(&plan.root, Path::new(".openviking/sub/nested")).unwrap_err();
    assert!(matches!(dir_err, ConfinedFsError::SymlinkRefused));

    let leaf_link = ov.join("swapped.json");
    symlink(outside.join("escaped.json"), &leaf_link).unwrap();
    let leaf_err =
        write_confined_file(&plan.root, Path::new(".openviking/swapped.json"), &mut &b"x"[..], true)
            .unwrap_err();
    assert!(matches!(leaf_err, ConfinedFsError::SymlinkRefused));
    assert!(!outside.join("escaped.json").exists());

    let existing_secret = ov.join("auth.json");
    std::fs::write(&existing_secret, b"old").unwrap();
    std::fs::set_permissions(&existing_secret, std::fs::Permissions::from_mode(0o700)).unwrap();
    write_confined_file(&plan.root, Path::new(".openviking/auth.json"), &mut &b"new"[..], true)
        .unwrap();
    let mode = std::fs::metadata(&existing_secret).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert!(confined_fs::ensure_regular_file_mode_for_test(libc::S_IFIFO as _).is_err());
}

#[cfg(unix)]
#[test]
fn s2_directory_member_at_in_root_symlink_is_refused_while_valid_ancestor_link_works() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let (real_ov, sibling) = (home.join("real-openviking"), home.join("real-openviking/real_sub"));
    for dir in [&hermes, &sibling] {
        std::fs::create_dir_all(dir).unwrap();
    }
    symlink(&real_ov, home.join(".openviking")).unwrap();
    symlink(&sibling, real_ov.join("link_sub")).unwrap();

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    assert!(roots.resolve(Path::new(".openviking/link_sub"), true).is_none());
    assert!(roots.resolve(Path::new(".openviking/new_dir"), true).is_some());

    let archive_path = tmp.path().join("dir_link.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            (Path::new("external/.openviking/link_sub"), tar::EntryType::Directory, b""),
            (Path::new("external/.openviking/new_dir"), tar::EntryType::Directory, b""),
        ],
    );
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!(report.restored, 0);
    assert!(real_ov.join("new_dir").is_dir());
}

#[cfg(unix)]
#[test]
fn s4_linked_provider_root_backup_restores_into_clean_home_without_widening_allowlist() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().unwrap();
    let (src_home, src_hermes) = (tmp.path().join("src"), tmp.path().join("src/.hermes"));
    let (real_ov, outside) = (src_home.join("real-openviking"), tmp.path().join("outside"));
    for dir in [&src_hermes, &real_ov, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(real_ov.join("auth.json"), b"{\"ok\":true}").unwrap();
    std::fs::write(outside.join("secret.txt"), b"nope").unwrap();
    symlink(&real_ov, src_home.join(".openviking")).unwrap();
    symlink(&outside, src_home.join(".escape-out")).unwrap();

    let collected = collect_external_backup_files_from_paths(
        [
            src_home.join(".escape-out"),
            src_home.join(".openviking"),
            real_ov.clone(),
        ],
        &src_hermes,
        &src_home,
    );
    assert_eq!(collected.len(), 1);
    assert_eq!(collected[0].1, PathBuf::from("external/.openviking/auth.json"));

    let archive_path = tmp.path().join("roundtrip.tar.gz");
    let body = std::fs::read(&collected[0].0).unwrap();
    write_tar_gz(&archive_path, &[(&collected[0].1, tar::EntryType::Regular, &body)]);

    let (clean_home, clean_hermes) = (tmp.path().join("clean"), tmp.path().join("clean/.hermes"));
    std::fs::create_dir_all(&clean_hermes).unwrap();
    let clean_roots = ExternalRestoreRoots::from_declared_paths(
        &clean_home,
        &clean_hermes,
        [clean_home.join(".openviking")],
    );
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &clean_hermes, &clean_roots)
        .unwrap();
    assert_eq!((report.restored, report.restored_external), (1, 1));
    assert!(report.skipped_external.is_empty());
    assert_eq!(
        std::fs::read_to_string(clean_home.join(".openviking/auth.json")).unwrap(),
        "{\"ok\":true}"
    );
}

#[cfg(unix)]
#[test]
fn s6_non_utf8_and_newline_skipped_external_names_stay_distinct_and_single_line() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("nonutf8.tar.gz");
    let name_fe = Path::new(OsStr::from_bytes(b"external/.ssh/key_\xfe"));
    let name_ff = Path::new(OsStr::from_bytes(b"external/.ssh/key_\xff"));
    let name_nl = Path::new("external/.ssh/a\n  - forged");
    write_tar_gz(
        &archive_path,
        &[
            (name_fe, tar::EntryType::Regular, b"1"),
            (name_ff, tar::EntryType::Regular, b"2"),
            (name_nl, tar::EntryType::Regular, b"3"),
        ],
    );

    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    let unique: HashSet<&str> = report.skipped_external.iter().map(String::as_str).collect();
    assert_eq!(report.skipped_external.len(), 3, "{:?}", report.skipped_external);
    assert_eq!(unique.len(), 3);
    assert!(report
        .skipped_external
        .iter()
        .all(|entry| !entry.contains('\n') && !entry.contains('\r')));
}
