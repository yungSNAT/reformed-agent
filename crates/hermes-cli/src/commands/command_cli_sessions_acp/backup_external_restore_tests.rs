// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use std::io::Write;
use tempfile::tempdir;

pub(super) fn write_tar_gz<P: AsRef<Path>>(path: &Path, entries: &[(P, tar::EntryType, &[u8])]) {
    let file = std::fs::File::create(path).expect("create archive");
    let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut builder = tar::Builder::new(enc);
    for (name, kind, body) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(*kind);
        header.set_mode(0o600);
        let data: &[u8] = if kind.is_file() { body } else { &[] };
        header.set_size(data.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, name.as_ref(), data)
            .expect("append");
    }
    builder
        .into_inner()
        .and_then(flate2::write::GzEncoder::finish)
        .expect("finish tar.gz");
}

pub(super) fn open_tar_gz(path: &Path) -> tar::Archive<flate2::read::GzDecoder<std::fs::File>> {
    let file = std::fs::File::open(path).expect("open archive");
    tar::Archive::new(flate2::read::GzDecoder::new(file))
}

#[test]
fn an_obstructed_undeclared_member_does_not_stop_the_import() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let hermes = home.join(".hermes");
    let provider = home.join("provider");
    std::fs::create_dir(&provider).unwrap();
    let roots = ExternalRestoreRoots::from_declared_paths(home, &hermes, [provider]);
    let archive = home.join("members.tar.gz");
    std::fs::write(home.join("notes"), b"keep").unwrap();
    write_tar_gz(
        &archive,
        &[
            ("external/notes/item", tar::EntryType::Regular, b"skip"),
            ("external/notes/sub/item", tar::EntryType::Regular, b"skip"),
            ("hermes/next.txt", tar::EntryType::Regular, b"ok"),
        ],
    );
    let result = restore_backup_archive_with_roots(open_tar_gz(&archive), &hermes, &roots).unwrap();
    assert_eq!(
        result.skipped,
        ["external/notes/item", "external/notes/sub/item"]
    );
    assert_eq!((result.restored, result.restored_external), (1, 0));
    assert_eq!(std::fs::read(hermes.join("next.txt")).unwrap(), b"ok");
    assert_eq!(std::fs::read(home.join("notes")).unwrap(), b"keep");
}

#[cfg(unix)]
#[test]
fn a_provider_resolution_error_is_not_reported_as_an_undeclared_file() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let provider = home.join("provider");
    std::fs::create_dir(&provider).unwrap();
    let roots =
        ExternalRestoreRoots::from_declared_paths(home, &home.join(".hermes"), [provider.clone()]);
    std::os::unix::fs::symlink("loop", provider.join("loop")).unwrap();
    let err = roots
        .resolve_plan(Path::new("provider/loop/item"), false)
        .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
}

#[cfg(unix)]
#[test]
fn an_obstructed_declared_member_still_reports_the_error() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let hermes = home.join(".hermes");
    let provider = home.join("store");
    std::fs::create_dir(&provider).unwrap();
    std::fs::write(provider.join("notes"), b"keep").unwrap();
    std::os::unix::fs::symlink(&provider, home.join("provider")).unwrap();
    let roots = ExternalRestoreRoots::from_declared_paths(home, &hermes, [home.join("provider")]);
    for name in ["store/notes/item", "provider/notes/sub/item"] {
        let err = roots.resolve_plan(Path::new(name), false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotADirectory);
    }
}

#[test]
fn a_file_at_a_declared_directory_is_skipped_before_restoring_its_child() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let hermes = home.join(".hermes");
    let provider = home.join("provider");
    let nested = provider.join("nested");
    let roots = ExternalRestoreRoots::from_declared_paths(
        home,
        &hermes,
        [provider.clone(), nested.clone()],
    );
    assert!(roots.resolve(Path::new("provider"), true).is_some());
    let archive = home.join("provider.tar.gz");
    write_tar_gz(
        &archive,
        &[
            ("external/provider", tar::EntryType::Regular, b"file"),
            ("external/provider/nested", tar::EntryType::Regular, b"file"),
            (
                "external/provider/nested/item",
                tar::EntryType::Regular,
                b"ok",
            ),
        ],
    );
    let report = restore_backup_archive_with_roots(open_tar_gz(&archive), &hermes, &roots).unwrap();
    assert_eq!(
        report.skipped,
        ["external/provider", "external/provider/nested"]
    );
    assert_eq!((report.restored, report.restored_external), (1, 1));
    assert_eq!(std::fs::read(nested.join("item")).unwrap(), b"ok");
}

#[test]
fn undeclared_external_members_are_refused_and_reported() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("malicious.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            ("hermes/config.yaml", tar::EntryType::Regular, b"ok: true\n"),
            ("external/.ssh", tar::EntryType::Directory, b""),
            (
                "external/.ssh/authorized_keys",
                tar::EntryType::Regular,
                b"k1",
            ),
            (
                "external/.ssh/authorized_keys",
                tar::EntryType::Regular,
                b"k2",
            ),
            ("external/.bashrc", tar::EntryType::Regular, b"pwned\n"),
            (
                "external/.openviking/auth.json",
                tar::EntryType::Regular,
                b"{}",
            ),
        ],
    );

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    let archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(archive, &hermes, &roots).unwrap();

    assert_eq!(report.restored, 2);
    assert_eq!(report.restored_external, 1);
    assert_eq!(
        report.skipped,
        vec![
            "external/.ssh/authorized_keys".to_string(),
            "external/.bashrc".to_string(),
        ]
    );
    assert!(!home.join(".ssh").exists());
    assert!(!home.join(".bashrc").exists());
    assert_eq!(
        std::fs::read_to_string(home.join(".openviking/auth.json")).unwrap(),
        "{}"
    );
    assert_eq!(
        std::fs::read_to_string(hermes.join("config.yaml")).unwrap(),
        "ok: true\n"
    );
}

#[test]
fn declared_roots_reject_home_itself_relative_outside_hermes_and_unresolvable() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let (outside, blocker) = (tmp.path().join("outside"), home.join("blocker"));
    std::fs::create_dir_all(&hermes).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(&blocker, b"file").unwrap();
    std::fs::write(home.join("root-secret.txt"), b"secret").unwrap();

    let bad_home = ExternalRestoreRoots::from_declared_paths(
        Path::new(""),
        &hermes,
        [home.join(".openviking")],
    );
    assert!(bad_home
        .resolve(Path::new(".openviking/auth.json"), false)
        .is_none());

    let roots = ExternalRestoreRoots::from_declared_paths(
        &home,
        &hermes,
        [
            home.clone(),
            PathBuf::from(".openviking"),
            outside,
            hermes.join("nested"),
            blocker.join("impossible"),
            home.join(".openviking"),
        ],
    );
    assert!(roots.resolve(Path::new("root-secret.txt"), false).is_none());
    assert!(roots
        .resolve(Path::new(".hermes/nested/a.txt"), false)
        .is_none());
    assert!(roots
        .resolve(Path::new(".openviking/auth.json"), false)
        .is_some());

    let collected = collect_external_backup_files_from_paths(
        [home.clone(), PathBuf::from(".openviking")],
        &hermes,
        &home,
    );
    assert!(collected.is_empty());
}

#[test]
fn duplicate_archive_entries_restore_last_copy_and_count_once() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("dup.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            ("hermes/config.yaml", tar::EntryType::Regular, b"v1"),
            ("hermes/config.yaml", tar::EntryType::Regular, b"v2"),
            (
                "external/.openviking/auth.json",
                tar::EntryType::Regular,
                b"old",
            ),
            (
                "external/.openviking/auth.json",
                tar::EntryType::Regular,
                b"new",
            ),
        ],
    );

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    let archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(archive, &hermes, &roots).unwrap();

    assert_eq!(report.restored, 2);
    assert_eq!(report.restored_external, 1);
    assert!(report.skipped.is_empty());
    assert_eq!(
        std::fs::read_to_string(hermes.join("config.yaml")).unwrap(),
        "v2"
    );
    assert_eq!(
        std::fs::read_to_string(home.join(".openviking/auth.json")).unwrap(),
        "new"
    );
}

#[test]
fn installed_providers_declare_expected_external_backup_roots() {
    let _lock = crate::test_env_lock::lock();
    let _restore = crate::test_env_lock::EnvGuard::capture(&["HOME"]);
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    std::env::set_var("HOME", home);
    let paths = installed_memory_provider_backup_paths();
    for expected in [".openviking", ".honcho", ".hindsight"] {
        assert!(
            paths.iter().any(|p| p == &home.join(expected)),
            "missing expected provider backup root {expected} in {paths:?}"
        );
    }
}

/// The selected home, the profile folder and the paths declared in both.
fn two_homes(root: &Path) -> ([PathBuf; 2], Vec<PathBuf>) {
    let homes = ["selected", "profile"].map(|name| root.join(name));
    let declared: Vec<_> = homes.iter().map(|home| home.join(".honcho")).collect();
    for folder in &declared {
        std::fs::create_dir_all(folder).unwrap();
    }
    (homes, declared)
}

#[test]
fn backup_takes_files_from_both_homes_and_the_selected_copy_of_a_shared_one() {
    let tmp = tempdir().unwrap();
    let (homes, declared) = two_homes(tmp.path());
    std::fs::write(declared[0].join("config.json"), "selected").unwrap();
    std::fs::write(declared[1].join("config.json"), "profile").unwrap();
    std::fs::write(declared[1].join("peers.json"), "profile").unwrap();

    let hermes = homes[0].join(".hermes");
    let collected: Vec<_> = collect_external_backup_files_from_homes(&declared, &hermes, &homes)
        .into_iter()
        .map(|(file, member)| (member, std::fs::read_to_string(file).unwrap()))
        .collect();
    assert_eq!(
        collected,
        [
            ("external/.honcho/config.json", "selected"),
            ("external/.honcho/peers.json", "profile"),
        ]
        .map(|(member, contents)| (PathBuf::from(member), contents.to_string()))
    );
}

#[test]
fn backup_of_a_home_inside_the_selected_one_leaves_its_name_out_of_the_archive() {
    let tmp = tempdir().unwrap();
    let homes = [tmp.path().to_path_buf(), tmp.path().join("profile")];
    let declared: Vec<_> = homes.iter().map(|home| home.join(".honcho")).collect();
    std::fs::create_dir_all(&declared[1]).unwrap();
    std::fs::write(declared[1].join("config.json"), "profile").unwrap();

    let hermes = homes[0].join(".hermes");
    let members: Vec<_> = collect_external_backup_files_from_homes(&declared, &hermes, &homes)
        .into_iter()
        .map(|(_, member)| member)
        .collect();
    assert_eq!(members, [PathBuf::from("external/.honcho/config.json")]);
}

#[test]
fn restore_updates_a_file_that_only_the_profile_folder_has() {
    let tmp = tempdir().unwrap();
    let (homes, declared) = two_homes(tmp.path());
    let [selected, profile] = [&declared[0], &declared[1]];
    std::fs::write(profile.join("config.json"), "old").unwrap();
    std::fs::write(profile.join("peers.json"), "old").unwrap();
    std::fs::write(selected.join("peers.json"), "old").unwrap();
    std::fs::write(homes[1].join(".bashrc"), "old").unwrap();
    let archive = tmp.path().join("backup.tar.gz");
    let members = [
        "external/.honcho/config.json",
        "external/.honcho/peers.json",
        "external/.honcho/new.json",
        "external/.bashrc",
    ];
    write_tar_gz(
        &archive,
        &members.map(|name| (name, tar::EntryType::Regular, b"new".as_slice())),
    );

    let hermes = homes[0].join(".hermes");
    let roots = ExternalRestoreRoots::from_homes(&homes, &hermes, &declared);
    let report = restore_backup_archive_with_roots(open_tar_gz(&archive), &hermes, &roots).unwrap();

    assert_eq!(report.restored_external, 3);
    assert_eq!(report.skipped, ["external/.bashrc"]);
    let read = |path: PathBuf| std::fs::read_to_string(path).ok();
    for (file, in_selected, in_profile) in [
        ("config.json", None, Some("new")),
        ("peers.json", Some("new"), Some("old")),
        ("new.json", Some("new"), None),
    ] {
        assert_eq!(read(selected.join(file)).as_deref(), in_selected, "{file}");
        assert_eq!(read(profile.join(file)).as_deref(), in_profile, "{file}");
    }
    assert_eq!(read(homes[1].join(".bashrc")).as_deref(), Some("old"));
}

#[test]
fn restore_reports_corrupt_archive_and_obstructed_file_extract_errors() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);

    let corrupt_path = tmp.path().join("corrupt.tar.gz");
    std::fs::File::create(&corrupt_path)
        .unwrap()
        .write_all(b"not-a-valid-gzip-stream")
        .unwrap();
    let corrupt = open_tar_gz(&corrupt_path);
    let err = restore_backup_archive_with_roots(corrupt, &hermes, &roots).unwrap_err();
    assert!(
        matches!(err, hermes_core::AgentError::Io(ref msg) if msg.starts_with("Archive entry error: ")),
        "{err}"
    );

    std::fs::create_dir_all(hermes.join("dir_target")).unwrap();
    let conflict_path = tmp.path().join("conflict.tar.gz");
    write_tar_gz(
        &conflict_path,
        &[("hermes/dir_target", tar::EntryType::Regular, b"bytes")],
    );
    let conflict = open_tar_gz(&conflict_path);
    let err = restore_backup_archive_with_roots(conflict, &hermes, &roots).unwrap_err();
    assert!(
        matches!(err, hermes_core::AgentError::Config(ref msg)
            if msg.contains("dir_target is a folder") && msg.contains("Nothing was restored")),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn declared_symlink_root_restores_while_escaping_dangling_and_leaf_links_fail_closed() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let (outside, real_ov, ssh_dir) = (
        tmp.path().join("outside"),
        home.join("real-openviking"),
        home.join(".ssh"),
    );
    for dir in [&hermes, &outside, &real_ov, &ssh_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    symlink(&real_ov, home.join(".openviking")).unwrap();
    symlink(&ssh_dir, real_ov.join("escape_ssh")).unwrap();
    symlink(outside.join("missing-dir"), real_ov.join("dangling")).unwrap();
    symlink(outside.join("secret.txt"), real_ov.join("leaf_link.json")).unwrap();
    symlink(&outside, hermes.join("escape_out")).unwrap();

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    let archive_path = tmp.path().join("links.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            (
                "external/.openviking/auth.json",
                tar::EntryType::Regular,
                b"{\"ok\":1}",
            ),
            (
                "external/.openviking/escape_ssh/authorized_keys",
                tar::EntryType::Regular,
                b"bad",
            ),
            (
                "external/.openviking/dangling/file.txt",
                tar::EntryType::Regular,
                b"bad",
            ),
            (
                "external/.openviking/leaf_link.json",
                tar::EntryType::Regular,
                b"bad",
            ),
            (
                "hermes/escape_out/pwned.txt",
                tar::EntryType::Regular,
                b"bad",
            ),
        ],
    );

    let archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(archive, &hermes, &roots).unwrap();
    assert_eq!((report.restored, report.restored_external), (1, 1));
    assert_eq!(
        report.skipped,
        [
            "external/.openviking/escape_ssh/authorized_keys",
            "external/.openviking/dangling/file.txt",
            "external/.openviking/leaf_link.json",
            "hermes/escape_out/pwned.txt",
        ]
    );
    assert_eq!(
        std::fs::read_to_string(real_ov.join("auth.json")).unwrap(),
        "{\"ok\":1}"
    );
    assert!(!ssh_dir.join("authorized_keys").exists());
    assert!(!outside.join("secret.txt").exists());
    assert!(!outside.join("pwned.txt").exists());
}

#[test]
fn declared_single_file_allows_exact_match_only_even_when_absent() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".honcho.json")]);
    assert!(roots.resolve(Path::new(".honcho.json"), false).is_some());
    assert!(roots.resolve(Path::new(".honcho.json"), true).is_none());
    assert!(roots
        .resolve(Path::new(".honcho.json/subdir/payload"), false)
        .is_none());

    let archive_path = tmp.path().join("single-file.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            (
                "external/.honcho.json/subdir/payload",
                tar::EntryType::Regular,
                b"bad",
            ),
            (
                "external/.honcho.json",
                tar::EntryType::Regular,
                b"{\"ok\":true}",
            ),
        ],
    );
    let archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(archive, &hermes, &roots).unwrap();
    assert_eq!((report.restored, report.restored_external), (1, 1));
    assert_eq!(
        report.skipped,
        vec!["external/.honcho.json/subdir/payload"]
    );
    assert_eq!(
        std::fs::read_to_string(home.join(".honcho.json")).unwrap(),
        "{\"ok\":true}"
    );
}

#[cfg(unix)]
#[test]
fn privileged_mode_bits_are_stripped_on_restore() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);

    let archive_path = tmp.path().join("suid.tar.gz");
    let file = std::fs::File::create(&archive_path).unwrap();
    let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut tar = tar::Builder::new(enc);
    let data = b"#!/bin/sh\necho hi\n";
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(data.len() as u64);
    header.set_mode(0o4755);
    header.set_cksum();
    tar.append_data(&mut header, "hermes/run.sh", &data[..])
        .unwrap();
    tar.into_inner().unwrap().finish().unwrap();

    let archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(archive, &hermes, &roots).unwrap();
    assert_eq!(report.restored, 1);
    let mode = std::fs::metadata(hermes.join("run.sh"))
        .unwrap()
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(mode, 0o755);
}

#[test]
fn each_file_an_import_replaces_is_listed_once_inside_and_outside_the_home() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let (hermes, provider) = (home.join(".hermes"), home.join(".provider"));
    for dir in [&hermes.join("data"), &provider] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let (inside, outside) = (
        hermes.join("data").join("a.json"),
        provider.join("auth.json"),
    );
    for file in [&inside, &outside] {
        std::fs::write(file, b"live").unwrap();
    }
    // `mklink` takes no canonical Windows path.
    let plain = tmp.path().join(".hermes");
    crate::fs_bounded::tests::make_test_link(&plain.join("linked"), &plain.join("data"));
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, [provider]);
    let archive = home.join("members.tar.gz");
    let members = [
        "hermes/linked/a.json",
        "hermes/data/a.json",
        "hermes/new.txt",
        "external/.provider/auth.json",
        "external/undeclared",
    ];
    std::fs::write(home.join("undeclared"), b"keep").unwrap();
    let regular = |name| (name, tar::EntryType::Regular, b"archived".as_slice());
    write_tar_gz(&archive, &members.map(regular));

    let mut listed = Vec::new();
    let result = check_and_restore(
        open_tar_gz(&archive),
        &hermes,
        &roots,
        DEFAULT_RESTORE_LIMITS,
        |replaced| {
            listed = replaced.to_vec();
            Err(hermes_core::AgentError::Io("not copied".into()))
        },
    );

    assert!(result.unwrap_err().to_string().contains("not copied"));
    let expected = [
        (PathBuf::from("hermes/linked/a.json"), inside.clone()),
        (PathBuf::from("external/.provider/auth.json"), outside),
    ];
    assert_eq!(listed, expected);
    assert_eq!(std::fs::read(inside).unwrap(), b"live");
    assert!(!hermes.join("new.txt").exists());
}

fn import_pair(dir: &Path) -> (PathBuf, PathBuf) {
    let home = dir.join("home");
    std::fs::create_dir(&home).unwrap();
    let archive = dir.join("files.tar.gz");
    let member = |name| (name, tar::EntryType::Regular, b"archived".as_slice());
    write_tar_gz(&archive, &["hermes/first", "hermes/last"].map(member));
    (home, archive)
}

#[test]
fn an_import_rechecks_an_initially_empty_home_without_asking() {
    let tmp = tempdir().unwrap();
    let (home, archive) = import_pair(tmp.path());

    let roots = ExternalRestoreRoots::from_declared_paths(tmp.path(), &home, []);
    let last = home.join("last");
    let result = check_and_restore(
        open_tar_gz(&archive),
        &home,
        &roots,
        DEFAULT_RESTORE_LIMITS,
        |files| {
            assert!(files.is_empty());
            std::fs::write(&last, b"live")?;
            Ok(())
        },
    );
    assert!(result.unwrap_err().to_string().contains("changed whilst"));
    assert_eq!(std::fs::read(&last).unwrap(), b"live");
    assert!(!home.join("first").exists());

    std::fs::remove_file(&last).unwrap();
    let report = restore_backup_archive(open_tar_gz(&archive), &home, &[], |_| {
        panic!("an empty home needs no prompt or copy")
    })
    .unwrap();
    assert_eq!(report.restored, 2);
}

#[test]
fn an_import_keeps_an_edit_with_the_same_length_and_timestamp() {
    let tmp = tempdir().unwrap();
    let (home, archive) = import_pair(tmp.path());
    let last = home.join("last");
    std::fs::write(&last, b"live").unwrap();
    let original = std::fs::metadata(&last).unwrap().modified().unwrap();
    let result = restore_backup_archive(open_tar_gz(&archive), &home, &[], |_| {
        std::fs::write(&last, b"edit")?;
        std::fs::File::options()
            .write(true)
            .open(&last)?
            .set_modified(original)?;
        Ok(())
    });

    assert!(result.unwrap_err().to_string().contains("changed whilst"));
    assert_eq!(std::fs::read(last).unwrap(), b"edit");
    assert!(!home.join("first").exists());
}

#[test]
fn an_import_stops_when_a_gateway_or_chat_starts_whilst_files_are_copied() {
    let tmp = tempdir().unwrap();
    let hermes = tmp.path().join(".hermes");
    std::fs::create_dir(&hermes).unwrap();
    let (database, marker) = (hermes.join("sessions.db"), hermes.join("gateway.pid"));
    let chat = || {
        let chat = rusqlite::Connection::open(&database).unwrap();
        chat.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE IF NOT EXISTS chats(id);")
            .unwrap();
        chat
    };
    drop(chat());
    let archive = tmp.path().join("database.tar.gz");
    let member = |name| (name, tar::EntryType::Regular, &b"new"[..]);
    write_tar_gz(&archive, &["hermes/sessions.db", "hermes/new.txt"].map(member));
    let import_whilst = |starts: &mut dyn FnMut()| {
        restore_backup_archive(open_tar_gz(&archive), &hermes, &[], |_| {
            starts();
            Ok(())
        })
        .unwrap_err()
        .to_string()
    };

    let refused = import_whilst(&mut || std::fs::write(&marker, "4242").unwrap());
    assert!(refused.contains("a gateway owns this home"), "{refused}");
    std::fs::remove_file(&marker).unwrap();

    let mut open = None;
    let refused = import_whilst(&mut || {
        let chat = chat();
        chat.execute_batch("INSERT INTO chats VALUES (1);").unwrap();
        open = Some(chat);
    });
    assert!(refused.contains("open in another process"), "{refused}");
    drop(open);

    // A chat that saves and closes leaves no file beside the database. The row adds pages, so the
    // length changes even when both writes share 1 timestamp.
    let refused = import_whilst(&mut || {
        chat()
            .execute_batch("INSERT INTO chats VALUES (zeroblob(8192));")
            .unwrap();
    });
    assert!(refused.contains("changed whilst"), "{refused}");

    let note = hermes.join("new.txt");
    let refused = import_whilst(&mut || std::fs::write(&note, "live").unwrap());
    assert!(refused.contains("changed whilst"), "{refused}");
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "live");
    let refused = import_whilst(&mut || std::fs::remove_file(&note).unwrap());
    assert!(refused.contains("changed whilst"), "{refused}");
    assert!(!note.exists());
    assert!(live_files::is_database_file(&database).unwrap());
}
