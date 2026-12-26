// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

fn make_junction(dir: &Path, link_rel: &str, target_rel: &str) {
    let made = std::process::Command::new("cmd")
        .current_dir(dir)
        .args(["/D", "/C", "mklink", "/J", link_rel, target_rel])
        .output()
        .unwrap();
    assert!(made.status.success());
}

fn open_dir_handle(path: &Path, flags: u32) -> File {
    OpenOptions::new()
        .access_mode(DIR_ACCESS)
        .share_mode(SHARE_ALL)
        .custom_flags(flags)
        .open(path)
        .unwrap()
}

#[test]
fn windows_pinned_dir_rejects_reparse_points_and_os_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let (base, outside) = (tmp.path().join("base"), tmp.path().join("outside"));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(base.join("plain"), b"ok").unwrap();
    let junction = base.join("junc");
    make_junction(tmp.path(), r"base\junc", "outside");

    assert!(PinnedDir::open_existing(Path::new("bad\0path")).is_err());
    assert!(PinnedDir::open_existing(&junction).is_err());
    assert!(matches!(
        PinnedDir::open_existing_checked(&junction),
        PinnedDirOpen::Link
    ));

    std::fs::create_dir(outside.join("home")).unwrap();
    assert!(matches!(
        PinnedDir::open_existing_checked(&junction.join("home")),
        PinnedDirOpen::Link
    ));
    let root = PinnedDir::open_existing(&base).unwrap().unwrap();
    assert!(root.open_child_dir("junc").is_err());
    assert!(matches!(
        root.open_child_dir_checked(OsStr::new("junc")),
        PinnedDirOpen::Link
    ));
    assert!(root.read_regular_file("junc").is_err());
    assert!(root.lock_existing_regular_file("junc").is_err());
    let bad_name = root.open_child_dir("bad*name").err().unwrap();
    assert!(bad_name.to_string().contains("NtCreateFile failed"));

    let entries = root.list_entries_with_stats().unwrap();
    assert!(entries
        .iter()
        .any(|e| e.name == "junc" && e.kind == PinnedEntryKind::Other && e.is_link));
    drop(root);

    let junc_handle = open_dir_handle(
        &junction,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    );
    assert!(ensure_real_file(&junc_handle, false).is_err());
    drop(junc_handle);

    let dir_handle = open_dir_handle(&outside, FILE_FLAG_BACKUP_SEMANTICS);
    assert!(ensure_real_file(&dir_handle, false).is_err());
    drop(dir_handle);

    assert!(nt_open_result(0, null_mut()).is_err());
    assert!(finish_dir_enum(
        Vec::<PinnedDirEntry>::new(),
        io::Error::from_raw_os_error(5)
    )
    .is_err());
    std::fs::remove_dir(&junction).unwrap();
}

/// Make `path` a reparse point that, like a cloud placeholder, names no other file.
fn set_plain_reparse_tag(path: &Path) {
    use windows_sys::Win32::System::IO::DeviceIoControl;
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    // The directory bit lets a folder keep its entries.
    let mut data = 0x1000_0100_u32.to_ne_bytes().to_vec();
    // A data length of 4, 2 reserved bytes, the owner's GUID, then the data.
    data.extend([4, 0, 0, 0]);
    data.extend([7; 20]);
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .unwrap();
    let mut returned = 0;
    // SAFETY: `file` is open, and `data` and `returned` outlive the synchronous call.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let set = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            data.as_ptr().cast(),
            data.len() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    };
    assert_ne!(set, 0, "{}", io::Error::last_os_error());
}

#[test]
fn a_tree_reads_reparse_points_that_name_no_other_file() {
    const ERROR_CANT_ACCESS_FILE: i32 = 1920;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let cloud = root.join("cloud");
    std::fs::create_dir_all(&cloud).unwrap();
    std::fs::write(cloud.join("lib.rs"), b"ok").unwrap();
    std::fs::write(root.join("placeholder"), b"ok").unwrap();
    make_junction(tmp.path(), r"root\junc", r"root\cloud");
    for path in [&root.join("placeholder"), &cloud, &root] {
        set_plain_reparse_tag(path);
    }

    let parent = PinnedDir::open_existing(tmp.path()).unwrap().unwrap();
    assert!(matches!(
        parent.open_child_dir_checked(OsStr::new("root")),
        PinnedDirOpen::Link
    ));
    assert!(PinnedDir::open_existing(&root).is_err());
    assert!(PinnedDir::open_tree(&root.join("junc")).is_err());

    let tree = PinnedDir::open_tree(&root).unwrap().unwrap();
    assert!(matches!(
        tree.open_child_dir_checked(OsStr::new("junc")),
        PinnedDirOpen::Link
    ));
    let mut entries: Vec<_> = tree
        .list_entries_with_stats()
        .unwrap()
        .into_iter()
        .map(|e| (e.name, e.kind, e.is_link, e.len))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        entries,
        [
            (
                OsString::from("cloud"),
                PinnedEntryKind::Directory,
                false,
                0
            ),
            (OsString::from("junc"), PinnedEntryKind::Other, true, 0),
            (
                OsString::from("placeholder"),
                PinnedEntryKind::RegularFile,
                false,
                2
            ),
        ]
    );
    // No filter owns the made-up tag, so Windows refuses the open that would go through one.
    let unowned = tree.open_regular_file(OsStr::new("placeholder"));
    assert_eq!(
        unowned.unwrap_err().raw_os_error(),
        Some(ERROR_CANT_ACCESS_FILE)
    );

    let PinnedDirOpen::Opened(child) = tree.open_child_dir_checked(OsStr::new("cloud")) else {
        panic!("a cloud folder must open");
    };
    assert_eq!(child.read_regular_file("lib.rs").unwrap(), b"ok");
    let file = child.open_regular_file(OsStr::new("lib.rs")).unwrap();
    let access = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    let reopened = reopen_contents(&file, access).unwrap();
    assert_eq!(std::io::read_to_string(reopened).unwrap(), "ok");
}
