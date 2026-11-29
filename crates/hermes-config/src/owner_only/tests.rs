use super::*;

fn icacls(path: &Path, args: &[&str]) {
    let status = std::process::Command::new("icacls")
        .arg(path)
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "icacls {args:?}");
}

/// Makes the account `sid` own `path`. That needs an elevated run, as hosted
/// CI is; elsewhere the caller's test is skipped.
fn give_to(path: &Path, sid: &str) -> bool {
    let status = std::process::Command::new("icacls")
        .arg(path)
        .args(["/setowner", &format!("*{sid}")])
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(
        status.success() || std::env::var_os("CI").is_none(),
        "icacls /setowner"
    );
    status.success()
}

/// Runs `f` on this thread with every privilege disabled, as an ordinary
/// account runs: hosted CI's runs hold privileges that open and take files
/// whatever their DACL says.
fn without_privileges<T>(f: impl FnOnce() -> T) -> T {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, ImpersonateSelf, RevertToSelf, SecurityImpersonation,
        TOKEN_ADJUST_PRIVILEGES,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
    let mut token: windows_sys::Win32::Foundation::HANDLE = std::ptr::null_mut();
    // SAFETY: the calls act on this thread's own token; `token` is a live
    // out pointer, and the handle it receives is closed once.
    unsafe {
        assert_ne!(ImpersonateSelf(SecurityImpersonation), 0, "ImpersonateSelf");
        assert_ne!(
            OpenThreadToken(GetCurrentThread(), TOKEN_ADJUST_PRIVILEGES, 1, &mut token),
            0,
            "OpenThreadToken"
        );
        let disabled = AdjustTokenPrivileges(
            token,
            1,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        CloseHandle(token);
        assert_ne!(disabled, 0, "AdjustTokenPrivileges");
    }
    let out = f();
    // SAFETY: ends the impersonation begun above.
    unsafe { RevertToSelf() };
    out
}

fn junction(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd")
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(made.success(), "mklink /J");
}

#[test]
fn a_new_file_is_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token.json");

    drop(create_new(&path).unwrap());

    assert_owner_only(&path);
}

#[test]
fn a_file_whose_protection_is_refused_is_not_created() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token.json");

    // An owner the process may not assign makes CreateFileW refuse the descriptor.
    let refused = windows::create_new_as(&path, "S-1-5-21-1-2-3-500");

    assert!(refused.is_err(), "the file was created");
    assert!(!path.exists(), "a file was left at the path");
}

#[test]
fn a_volume_without_acls_is_refused() {
    use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
    let refused = windows::keeps_acls(0).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::Unsupported);
    assert!(windows::keeps_acls(FILE_PERSISTENT_ACLS).is_ok());
}

#[test]
fn a_new_folder_is_owner_only_and_passes_it_on() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("sessions").join("logs");

    create_dir_owner_only(&folder).unwrap();
    std::fs::write(folder.join("log.md"), "x").unwrap();

    assert_owner_only(&folder);
    let child = sddl_of(&folder.join("log.md"));
    assert!(
        !child.contains(";;;BU)") && !child.contains(";;;AU)"),
        "{child}"
    );
}

#[test]
fn an_existing_open_folder_is_narrowed() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("subagents");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("old.json"), "{}").unwrap();
    // Builtin Guests, by SID, inherited by what the folder holds.
    icacls(&folder, &["/grant", "*S-1-5-32-546:(OI)(CI)(R)"]);
    assert!(sddl_of(&folder.join("old.json")).contains(";;;BG)"));

    create_dir_owner_only(&folder).unwrap();

    assert_owner_only(&folder);
    let child = sddl_of(&folder.join("old.json"));
    assert!(
        !child.contains(";;;BG)"),
        "the held file kept the grant: {child}"
    );
}

#[test]
fn an_existing_folder_another_account_owns_is_taken() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("sessions");
    std::fs::create_dir(&folder).unwrap();
    // Administrators as owner could rewrite the DACL whenever it liked.
    if !give_to(&folder, "S-1-5-32-544") {
        return;
    }

    create_dir_owner_only(&folder).unwrap();

    assert_owner_only(&folder);
}

#[test]
fn a_folder_whose_owner_cannot_be_replaced_is_an_error_naming_the_owner() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("sessions");
    std::fs::create_dir(&folder).unwrap();
    let user = windows::current_user().unwrap();
    // SYSTEM, not Administrators: an elevated run is in Administrators.
    if !give_to(&folder, "S-1-5-18") {
        return;
    }
    // The current user may list and rewrite the DACL but not take ownership,
    // so only the owner request can be refused.
    let only = format!("*{user}:(RC,RA,WDAC,RD)");
    icacls(&folder, &["/inheritance:r", "/grant:r", &only]);
    let before = sddl_of(&folder);

    let refused = without_privileges(|| {
        let can_take = windows::open(
            &folder,
            windows_sys::Win32::Storage::FileSystem::WRITE_OWNER,
        )
        .is_ok();
        (!can_take).then(|| create_dir_owner_only(&folder))
    });

    let unchanged = sddl_of(&folder);
    icacls(&folder, &["/grant", &format!("*{user}:(F)")]);
    let Some(refused) = refused else {
        assert!(
            std::env::var_os("CI").is_none(),
            "the run may take the folder even with its privileges disabled"
        );
        return;
    };
    let err = refused.expect_err("reported success whilst SYSTEM owns the folder");
    let text = err.to_string();
    assert!(text.contains("S-1-5-18"), "{text}");
    assert!(text.contains(&folder.display().to_string()), "{text}");
    assert_eq!(unchanged, before, "the DACL was narrowed without the owner");
}

#[test]
fn files_and_folders_an_existing_folder_holds_lose_their_own_grants() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("subagents");
    let deeper = folder.join("pending").join("old");
    std::fs::create_dir_all(&deeper).unwrap();
    let held = [
        folder.join("old.json"),
        deeper.join("marker"),
        folder.join("pending"),
    ];
    for path in &held {
        if !path.is_dir() {
            std::fs::write(path, "{}").unwrap();
        }
        // An explicit Guests grant on an entry that no longer inherits.
        icacls(path, &["/inheritance:d"]);
        icacls(path, &["/grant", "*S-1-5-32-546:(R)"]);
        assert!(sddl_of(path).contains(";;;BG)"));
    }

    create_dir_owner_only(&folder).unwrap();

    assert_owner_only(&folder);
    for path in held.iter().chain([&deeper]) {
        assert_owner_only(path);
    }
}

#[test]
fn links_inside_a_narrowed_folder_are_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("elsewhere");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("notes.md"), "x").unwrap();
    let folder = dir.path().join("sessions");
    std::fs::create_dir(&folder).unwrap();
    junction(&folder.join("out"), &outside);
    // A file link needs Developer Mode or an elevated run; hosted CI has both.
    if let Err(err) =
        std::os::windows::fs::symlink_file(outside.join("notes.md"), folder.join("notes.md"))
    {
        assert!(std::env::var_os("CI").is_none(), "symlink_file: {err}");
    }
    let before = (sddl_of(&outside), sddl_of(&outside.join("notes.md")));

    create_dir_owner_only(&folder).unwrap();

    assert_owner_only(&folder);
    assert_eq!(
        (sddl_of(&outside), sddl_of(&outside.join("notes.md"))),
        before,
        "a link inside the folder was followed"
    );
}

#[test]
fn a_folder_nested_deeper_than_the_walk_goes_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("s");
    // 17 folders below the one narrowed.
    let deepest = (0..17).fold(folder.clone(), |path, _| path.join("d"));
    std::fs::create_dir_all(&deepest).unwrap();

    let err = create_dir_owner_only(&folder).unwrap_err();

    assert!(err.to_string().contains("deep"), "{err}");
}

/// Whether `folder` already has the owner-only DACL, so a call skips it.
fn already_owner_only(folder: &Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::READ_CONTROL;
    let user = windows::current_user().unwrap();
    let ours = windows::Descriptor::parse(&windows::sddl(&user, true)).unwrap();
    let opened = windows::open(folder, READ_CONTROL).unwrap();
    windows::Current::read(&opened)
        .unwrap()
        .matches(&ours)
        .unwrap()
}

#[test]
fn a_folder_made_or_narrowed_owner_only_is_left_alone_after() {
    let dir = tempfile::tempdir().unwrap();
    let made = dir.path().join("made");
    let narrowed = dir.path().join("narrowed");
    std::fs::create_dir(&narrowed).unwrap();
    assert!(!already_owner_only(&narrowed));

    create_dir_owner_only(&made).unwrap();
    create_dir_owner_only(&narrowed).unwrap();

    assert!(already_owner_only(&made));
    assert!(already_owner_only(&narrowed));
}

#[test]
fn a_walk_over_its_entry_bound_is_refused_and_walked_again_next_time() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("sessions");
    std::fs::create_dir(&folder).unwrap();
    for name in ["a.md", "b.md"] {
        let path = folder.join(name);
        std::fs::write(&path, "x").unwrap();
        icacls(&path, &["/grant", "*S-1-5-32-546:(R)"]);
    }
    let user = windows::current_user().unwrap();
    let small = windows::Walk {
        depth: 16,
        entries: 1,
    };

    let err = windows::dir_as(&folder, &user, small).unwrap_err();

    assert!(err.to_string().contains("larger than 1 entries"), "{err}");
    assert!(!already_owner_only(&folder));
    for name in ["a.md", "b.md"] {
        let held = sddl_of(&folder.join(name));
        assert!(
            held.contains(";;;BG)"),
            "changed before the bound was met: {held}"
        );
    }
    create_dir_owner_only(&folder).unwrap();
    for name in ["a.md", "b.md"] {
        assert_owner_only(&folder.join(name));
    }
}

#[test]
fn a_junction_is_refused_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("elsewhere");
    std::fs::create_dir(&target).unwrap();
    let link = dir.path().join("sessions");
    junction(&link, &target);
    let before = sddl_of(&target);

    assert!(create_dir_owner_only(&link).is_err());

    assert_eq!(
        sddl_of(&target),
        before,
        "the junction's target was changed"
    );
}

#[test]
fn a_folder_nested_as_deep_as_the_walk_goes_is_narrowed() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("s");
    // 16 folders below the one narrowed.
    let deepest = (0..16).fold(folder.clone(), |path, _| path.join("d"));
    std::fs::create_dir_all(&deepest).unwrap();

    create_dir_owner_only(&folder).unwrap();

    assert_owner_only(&deepest);
}

#[test]
fn a_junction_swapped_in_after_its_folder_was_opened_is_not_followed() {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, READ_CONTROL,
    };
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("elsewhere");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("notes.md"), "x").unwrap();
    let folder = dir.path().join("sessions");
    let held = folder.join("a");
    std::fs::create_dir_all(&held).unwrap();
    std::fs::write(held.join("old.json"), "{}").unwrap();
    let opened = windows::open(
        &held,
        READ_CONTROL | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
    )
    .unwrap();
    // Another account moves the folder away and puts a junction in its place.
    std::fs::rename(&held, folder.join("moved")).unwrap();
    junction(&held, &outside);
    let before = (sddl_of(&outside), sddl_of(&outside.join("notes.md")));
    let user = windows::current_user().unwrap();

    windows::narrow_held(&opened, &held, &user, windows::WALK).unwrap();

    assert_eq!(
        (sddl_of(&outside), sddl_of(&outside.join("notes.md"))),
        before,
        "the junction swapped in was followed"
    );
    assert_owner_only(&folder.join("moved").join("old.json"));
}

#[test]
fn a_file_inside_with_another_hard_link_is_refused_and_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("elsewhere.json");
    std::fs::write(&outside, "{}").unwrap();
    icacls(&outside, &["/grant", "*S-1-5-32-546:(R)"]);
    let folder = dir.path().join("sessions");
    std::fs::create_dir(&folder).unwrap();
    std::fs::hard_link(&outside, folder.join("linked.json")).unwrap();
    let before = sddl_of(&outside);

    let err = create_dir_owner_only(&folder).unwrap_err();

    assert!(err.to_string().contains("2 hard links"), "{err}");
    assert_eq!(sddl_of(&outside), before, "the shared file was narrowed");
}

#[test]
fn a_folder_and_file_past_the_old_path_limit_are_made_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    // Past MAX_PATH (260) whatever the temp folder's length.
    let folder = dir
        .path()
        .join("p".repeat(120))
        .join("q".repeat(120))
        .join("sessions");
    assert!(folder.as_os_str().len() > 260);

    create_dir_owner_only(&folder).unwrap();
    drop(create_new(&folder.join("auth.json")).unwrap());

    assert!(already_owner_only(&folder));
    assert!(folder.join("auth.json").is_file());
}

#[test]
fn an_entry_deleted_after_the_listing_counts_as_gone_and_one_still_there_does_not() {
    use windows_sys::Win32::Storage::FileSystem::{FILE_LIST_DIRECTORY, READ_CONTROL};
    let dir = tempfile::tempdir().unwrap();
    let (gone, kept) = (dir.path().join("gone.tmp"), dir.path().join("kept.json"));
    std::fs::write(&gone, "x").unwrap();
    std::fs::write(&kept, "x").unwrap();
    let id = |path: &Path| crate::file_identity(path).unwrap().file as i64;
    let (gone_id, kept_id) = (id(&gone), id(&kept));
    let folder = windows::open(dir.path(), FILE_LIST_DIRECTORY).unwrap();
    std::fs::remove_file(&gone).unwrap();

    let err = windows::open_by_id(&folder, gone_id, READ_CONTROL).unwrap_err();

    let room = windows::WALK.entries;
    assert!(
        windows::vanished(&folder, gone_id, &err, room).unwrap(),
        "{err}"
    );
    let denied = std::io::Error::from_raw_os_error(5);
    assert!(!windows::vanished(&folder, kept_id, &denied, room).unwrap());
    let missing = std::io::Error::from_raw_os_error(2);
    assert!(!windows::vanished(&folder, kept_id, &missing, room).unwrap());
    // A listing cut short at the bound cannot show the entry has gone.
    assert!(!windows::vanished(&folder, gone_id, &err, 0).unwrap());
}

#[test]
fn win32_paths_carry_the_long_path_prefix() {
    let text = |path: &str| {
        let name = windows::wide(Path::new(path)).unwrap();
        String::from_utf16(name.strip_suffix(&[0]).unwrap()).unwrap()
    };
    assert_eq!(text(r"C:\a\b"), r"\\?\C:\a\b");
    assert_eq!(text(r"\\server\share\a"), r"\\?\UNC\server\share\a");
    assert_eq!(text(r"\\?\C:\a"), r"\\?\C:\a");
}

#[test]
fn an_entry_inside_this_account_may_not_open_fails_the_call() {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, READ_CONTROL,
    };
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("sessions");
    let denied = folder.join("x.md");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(&denied, "x").unwrap();
    let id = crate::file_identity(&denied).unwrap().file as i64;
    // Another account's entry that grants this one nothing.
    if !give_to(&denied, "S-1-5-18") {
        return;
    }
    icacls(&denied, &["/inheritance:r", "/grant:r", "*S-1-5-18:(F)"]);

    let refused = without_privileges(|| {
        let listing = windows::open(&folder, FILE_LIST_DIRECTORY).unwrap();
        let opens = windows::open_by_id(&listing, id, READ_CONTROL | FILE_READ_ATTRIBUTES).is_ok();
        (!opens).then(|| create_dir_owner_only(&folder))
    });

    let Some(refused) = refused else {
        assert!(
            std::env::var_os("CI").is_none(),
            "the run opens the entry even with its privileges disabled"
        );
        return;
    };
    let err = refused.expect_err("reported success with an entry inside it may not open");
    assert!(err.to_string().contains("x.md"), "{err}");
    assert!(!already_owner_only(&folder));
}

/// Makes `path` owner-only through its own handle, as the walk's last step
/// does, without walking what it holds.
fn narrow_alone(path: &Path) {
    use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, READ_CONTROL};
    let user = windows::current_user().unwrap();
    let ours = windows::Descriptor::parse(&windows::sddl(&user, true)).unwrap();
    let opened = windows::open(path, READ_CONTROL | FILE_READ_ATTRIBUTES).unwrap();
    windows::Narrowing::start(path, &opened, &user, |access| windows::open(path, access))
        .unwrap()
        .finish(&ours)
        .unwrap();
}

#[test]
fn narrowing_a_folder_leaves_what_it_holds_to_the_walk() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("sessions");
    std::fs::create_dir(&folder).unwrap();
    icacls(&folder, &["/grant", "*S-1-5-32-546:(OI)(CI)(R)"]);
    std::fs::write(folder.join("old.md"), "x").unwrap();
    let before = sddl_of(&folder.join("old.md"));
    assert!(before.contains(";;;BG)"), "{before}");

    narrow_alone(&folder);

    assert_owner_only(&folder);
    assert_eq!(
        sddl_of(&folder.join("old.md")),
        before,
        "the folder's new entries were propagated to what it holds"
    );
}

#[test]
fn narrowing_a_folder_handle_that_is_a_junction_leaves_its_target_alone() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("elsewhere");
    std::fs::create_dir(&target).unwrap();
    icacls(&target, &["/grant", "*S-1-5-32-546:(OI)(CI)(R)"]);
    std::fs::write(target.join("notes.md"), "x").unwrap();
    std::fs::create_dir(target.join("inner")).unwrap();
    let link = dir.path().join("sessions");
    junction(&link, &target);
    let watched = [
        target.clone(),
        target.join("notes.md"),
        target.join("inner"),
    ];
    let before: Vec<String> = watched.iter().map(|path| sddl_of(path)).collect();

    narrow_alone(&link);

    let after: Vec<String> = watched.iter().map(|path| sddl_of(path)).collect();
    assert_eq!(after, before, "the junction's target was changed");
}

#[test]
fn a_folder_longer_than_one_listing_call_is_narrowed_throughout() {
    use windows_sys::Win32::Storage::FileSystem::READ_CONTROL;
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("sessions");
    std::fs::create_dir(&folder).unwrap();
    // Inherited by each file made after it.
    icacls(&folder, &["/grant", "*S-1-5-32-546:(OI)(CI)(R)"]);
    // A record for `0000.md` takes 120 bytes, so 546 fill one 64 KiB call.
    let files: Vec<_> = (0..1000)
        .map(|i| folder.join(format!("{i:04}.md")))
        .collect();
    for file in &files {
        std::fs::write(file, "x").unwrap();
    }

    create_dir_owner_only(&folder).unwrap();

    let user = windows::current_user().unwrap();
    let ours = windows::Descriptor::parse(&windows::sddl(&user, false)).unwrap();
    let left_open: Vec<_> = files
        .iter()
        .filter(|file| {
            let opened = windows::open(file, READ_CONTROL).unwrap();
            !windows::Current::read(&opened)
                .unwrap()
                .matches(&ours)
                .unwrap()
        })
        .collect();
    assert!(left_open.is_empty(), "not narrowed: {left_open:?}");
}

#[test]
fn a_listing_record_is_read_only_from_within_its_buffer() {
    use std::mem::offset_of;
    use windows_sys::Win32::Storage::FileSystem::FILE_ID_BOTH_DIR_INFO as Info;
    let set = |bytes: &mut [u8], at: usize, value: &[u8]| {
        bytes[at..at + value.len()].copy_from_slice(value);
    };
    // One record named `a` that ends where the buffer ends, 106 bytes in,
    // short of the 112 bytes the whole structure takes.
    let name_at = offset_of!(Info, FileName);
    let mut bytes = vec![0u8; name_at + 2];
    set(
        &mut bytes,
        offset_of!(Info, FileNameLength),
        &2u32.to_ne_bytes(),
    );
    set(&mut bytes, offset_of!(Info, FileId), &7i64.to_ne_bytes());
    set(&mut bytes, name_at, &u16::from(b'a').to_ne_bytes());
    let mut entries = Vec::new();

    windows::records(&bytes, &mut entries).unwrap();

    assert_eq!(entries.len(), 1);
    assert_eq!((entries[0].name.to_str(), entries[0].id), (Some("a"), 7));
    // A name said to run past the buffer, or a next record that would.
    set(
        &mut bytes,
        offset_of!(Info, FileNameLength),
        &4u32.to_ne_bytes(),
    );
    assert!(windows::records(&bytes, &mut Vec::new()).is_err());
    set(
        &mut bytes,
        offset_of!(Info, FileNameLength),
        &2u32.to_ne_bytes(),
    );
    set(
        &mut bytes,
        offset_of!(Info, NextEntryOffset),
        &8u32.to_ne_bytes(),
    );
    assert!(windows::records(&bytes, &mut Vec::new()).is_err());
}

#[test]
fn a_listing_stops_once_it_passes_the_room_left() {
    use windows_sys::Win32::Storage::FileSystem::FILE_LIST_DIRECTORY;
    let dir = tempfile::tempdir().unwrap();
    for i in 0..1000 {
        std::fs::write(dir.path().join(format!("{i:04}.md")), "x").unwrap();
    }
    let folder = windows::open(dir.path(), FILE_LIST_DIRECTORY).unwrap();

    let short = windows::list(&folder, 10).unwrap().len();
    let whole = windows::list(&folder, usize::MAX).unwrap().len();

    // One listing call returns at most 546 entries named like these.
    assert!((11..=546).contains(&short), "{short} listed");
    assert_eq!(whole, 1000);
}
