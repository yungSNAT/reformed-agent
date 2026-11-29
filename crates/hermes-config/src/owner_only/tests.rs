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
    icacls(&folder, &["/setowner", "*S-1-5-32-544"]);

    create_dir_owner_only(&folder).unwrap();

    assert_owner_only(&folder);
}

#[test]
fn a_folder_whose_owner_cannot_be_replaced_is_an_error_naming_the_owner() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("sessions");
    std::fs::create_dir(&folder).unwrap();
    let user = windows::current_user().unwrap();
    icacls(&folder, &["/setowner", "*S-1-5-32-544"]);
    // The current user may rewrite the DACL but not take ownership.
    let only = format!("*{user}:(RC,RA,WDAC)");
    icacls(&folder, &["/inheritance:r", "/grant:r", &only]);
    let before = sddl_of(&folder);

    let refused = create_dir_owner_only(&folder);

    let unchanged = sddl_of(&folder);
    icacls(&folder, &["/grant", &format!("*{user}:(F)")]);
    let err = refused.expect_err("reported success whilst Administrators own the folder");
    let text = err.to_string();
    assert!(text.contains("S-1-5-32-544"), "{text}");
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
    let made = std::process::Command::new("cmd")
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(folder.join("out"))
        .arg(&outside)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(made.success(), "mklink /J");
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
    let made = std::process::Command::new("cmd")
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(&link)
        .arg(&target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(made.success(), "mklink /J");
    let before = sddl_of(&target);

    assert!(create_dir_owner_only(&link).is_err());

    assert_eq!(
        sddl_of(&target),
        before,
        "the junction's target was changed"
    );
}
