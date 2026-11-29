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
