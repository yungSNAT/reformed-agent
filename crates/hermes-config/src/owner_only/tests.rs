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
    // The current user may rewrite the DACL but not take ownership.
    let only = format!("*{user}:(RC,RA,WDAC)");
    icacls(&folder, &["/inheritance:r", "/grant:r", &only]);
    // A run holding the restore privilege, as hosted CI does, may replace
    // any owner (windows-test at da1fc2aa and 834870f7), so the case cannot
    // be built there.
    if windows::open(
        &folder,
        windows_sys::Win32::Storage::FileSystem::WRITE_OWNER,
    )
    .is_ok()
    {
        icacls(&folder, &["/grant", &format!("*{user}:(F)")]);
        return;
    }
    let before = sddl_of(&folder);

    let refused = create_dir_owner_only(&folder);

    let unchanged = sddl_of(&folder);
    icacls(&folder, &["/grant", &format!("*{user}:(F)")]);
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

    assert!(windows::vanished(&folder, gone_id, &err).unwrap(), "{err}");
    let denied = std::io::Error::from_raw_os_error(5);
    assert!(!windows::vanished(&folder, kept_id, &denied).unwrap());
    let missing = std::io::Error::from_raw_os_error(2);
    assert!(!windows::vanished(&folder, kept_id, &missing).unwrap());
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
