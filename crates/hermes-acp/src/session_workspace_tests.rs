use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::*;

struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("hermes-acp-{label}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp workspace");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn bind_rejects_invalid_session_ids_and_non_directory_roots() {
    let ws = TempWorkspace::new("ws-bind");
    let file = ws.path().join("plain.txt");
    fs::write(&file, "content").expect("write fixture file");

    for bad_id in ["", "   ", " padded", "sid\0x", "sid\nx"] {
        assert_eq!(
            WorkspaceBoundary::bind(bad_id, ws.path()),
            Err(WorkspaceBoundaryError::InvalidSessionId)
        );
    }
    assert!(matches!(
        WorkspaceBoundary::bind("sess-1", &file),
        Err(WorkspaceBoundaryError::NotADirectory { .. })
    ));
    assert!(matches!(
        WorkspaceBoundary::bind("sess-1", ws.path().join("missing")),
        Err(WorkspaceBoundaryError::IoFailure { .. })
    ));
}

#[test]
fn resolve_path_accepts_workspace_files_and_nonexistent_children() {
    let ws = TempWorkspace::new("ws-ok");
    let sub = ws.path().join("src");
    fs::create_dir_all(&sub).expect("create src dir");
    let existing = sub.join("lib.rs");
    fs::write(&existing, "pub fn ok() {}").expect("write lib.rs");

    let boundary = WorkspaceBoundary::bind("sess-ok", ws.path()).expect("bind workspace");
    assert_eq!(boundary.session_id(), "sess-ok");
    assert_eq!(boundary.resolve_path(".").expect("dot"), boundary.root());

    let canonical = fs::canonicalize(&existing).expect("canonical lib.rs");
    assert_eq!(
        boundary.resolve_path("./src/lib.rs").expect("rel"),
        canonical
    );
    assert_eq!(
        boundary
            .validate_for_session("sess-ok", &existing)
            .expect("abs"),
        canonical
    );
    let child = boundary
        .resolve_path("src/new_mod/file.rs")
        .expect("new child");
    assert_eq!(
        child,
        boundary.root().join("src").join("new_mod").join("file.rs")
    );
}

#[test]
fn resolve_path_rejects_traversal_control_chars_and_cross_session_leaks() {
    let ws_a = TempWorkspace::new("ws-a");
    let ws_b = TempWorkspace::new("ws-b");
    let secret_b = ws_b.path().join("secret.txt");
    fs::write(&secret_b, "other session data").expect("write session b file");

    let boundary_a = WorkspaceBoundary::bind("sess-a", ws_a.path()).expect("bind a");
    for (raw, expected) in [
        ("", PathRejection::Empty),
        ("   ", PathRejection::Empty),
        ("a\0b.txt", PathRejection::ControlCharacter),
        ("line\nbreak.txt", PathRejection::ControlCharacter),
        ("..", PathRejection::ParentTraversal),
        ("../secret.txt", PathRejection::ParentTraversal),
        ("src/../../outside.txt", PathRejection::ParentTraversal),
    ] {
        assert_eq!(
            boundary_a.resolve_path(raw),
            Err(WorkspaceBoundaryError::InvalidPath {
                path: raw.to_string(),
                reason: expected,
            })
        );
    }
    assert!(matches!(
        boundary_a.resolve_path(&secret_b),
        Err(WorkspaceBoundaryError::OutsideWorkspace { .. })
    ));
    assert_eq!(
        boundary_a.validate_for_session("sess-b", "notes.txt"),
        Err(WorkspaceBoundaryError::CrossSessionAccess {
            expected_session: "sess-a".to_string(),
            actual_session: "sess-b".to_string(),
        })
    );
}

#[test]
fn raw_path_and_windows_namespace_guards_reject_unsafe_forms() {
    for raw in [
        r"\??\C:\Windows\System32",
        r"\\.\PhysicalDrive0",
        r"\Device\HarddiskVolume1\a",
        r"\GLOBAL??\C:\a",
        r"\\?\UNC\evil\share\a",
        r"\\?\Volume{1234}\a",
        r"\\evil\share\a",
    ] {
        assert!(
            is_unsafe_namespace_for(raw, false),
            "expected unsafe: {raw}"
        );
        assert_eq!(
            validate_raw_path_str(raw, true),
            Err(WorkspaceBoundaryError::InvalidPath {
                path: raw.to_string(),
                reason: PathRejection::UnsafeNamespace,
            })
        );
    }
    assert!(is_unsafe_namespace_for("//evil/share/a", true));
    assert!(!is_unsafe_namespace_for("//tmp/a", false));
    assert!(!is_unsafe_namespace_for(r"\\?\C:\Users\demo", true));

    for bad in ["C:relative.txt", "notes.txt:ads"] {
        assert_eq!(
            validate_raw_path_str(bad, true),
            Err(WorkspaceBoundaryError::InvalidPath {
                path: bad.to_string(),
                reason: PathRejection::InvalidPlatformForm,
            })
        );
    }
    assert!(validate_raw_path_str("C:relative.txt", false).is_ok());
    assert!(validate_raw_path_str("notes.txt:tag", false).is_ok());
    assert!(validate_raw_path_str(r"C:\workspace\ok.txt", true).is_ok());
}

#[test]
fn windows_path_validation_and_root_containment_are_os_independent() {
    for ok in [
        r"C:\workspace\ok.txt",
        "C:/workspace/ok.txt",
        r"\\?\C:\workspace\ok.txt",
    ] {
        assert!(validate_raw_path_str(ok, true).is_ok(), "expected ok: {ok}");
    }
    assert_eq!(
        validate_raw_path_str(r"C:\workspace\file.txt:ads", true),
        Err(invalid_path(
            r"C:\workspace\file.txt:ads",
            PathRejection::InvalidPlatformForm
        ))
    );
    for (bad, windows) in [
        (r"C:\workspace\..\outside.txt", true),
        ("../outside.txt", false),
    ] {
        assert_eq!(
            validate_raw_path_str(bad, windows),
            Err(invalid_path(bad, PathRejection::ParentTraversal))
        );
    }

    assert!(path_is_within_root_for(
        Path::new(r"C:\Work\.\Repo\src\lib.rs"),
        Path::new("\\\\?\\c:\\work\\repo\\"),
        true
    ));
    for (cand, root) in [
        (r"C:\Work\Repo2\src\lib.rs", r"\\?\C:\Work\Repo"),
        (r"D:\Work\Repo\src\lib.rs", r"C:\Work\Repo"),
        (r"C:\Work\Repo\src\lib.rs", ""),
    ] {
        assert!(
            !path_is_within_root_for(Path::new(cand), Path::new(root), true),
            "expected outside: {cand} vs {root}"
        );
    }
}

#[test]
fn windows_compare_and_probe_error_helpers_cover_edge_branches() {
    assert!(path_is_within_root_for(
        Path::new(r"C:\Work\Repo\src\lib.rs"),
        Path::new(r"\\?\c:\work\repo"),
        true
    ));
    assert!(!path_is_within_root_for(
        Path::new(r"C:\Work\Repo-Other\lib.rs"),
        Path::new(r"\\?\C:\Work\Repo"),
        true
    ));
    assert!(path_is_within_root_for(
        Path::new("/work/repo/src"),
        Path::new("/work/repo"),
        false
    ));
    assert!(!path_is_within_root_for(
        Path::new("/work/repo-other/src"),
        Path::new("/work/repo"),
        false
    ));
    assert_eq!(
        strip_root_prefix(Path::new("/a/b/sub/file.rs"), Path::new("/x/y")),
        PathBuf::from("sub/file.rs")
    );

    let mut root_only = PathBuf::from("/");
    let mut tail = Vec::<OsString>::new();
    assert!(matches!(
        pop_or_outside(&mut root_only, &mut tail, "/missing"),
        Err(WorkspaceBoundaryError::OutsideWorkspace { .. })
    ));
    assert!(matches!(
        map_probe_canonicalize_error(true, "link", true, io::Error::other("broken")),
        WorkspaceBoundaryError::SymlinkEscape { .. }
    ));
    assert!(matches!(
        map_probe_canonicalize_error(false, "a/b", true, io::Error::other("denied")),
        WorkspaceBoundaryError::IoFailure { .. }
    ));
    assert!(matches!(
        classify_probe_io_error("/other/x", false, io::Error::other("denied")),
        WorkspaceBoundaryError::OutsideWorkspace { .. }
    ));
}

#[test]
fn non_directory_ancestor_and_invalid_encoding_fail_closed() {
    let ws = TempWorkspace::new("ws-io");
    let file = ws.path().join("regular.txt");
    fs::write(&file, "data").expect("write regular file");

    let boundary = WorkspaceBoundary::bind("sess-io", ws.path()).expect("bind");
    assert!(matches!(
        boundary.resolve_path("regular.txt/child.txt"),
        Err(WorkspaceBoundaryError::IoFailure { .. })
    ));
    assert!(matches!(
        append_tail_if_dir(
            file.clone(),
            vec![OsString::from("child.txt")],
            "regular.txt/child.txt"
        ),
        Err(WorkspaceBoundaryError::IoFailure { .. })
    ));

    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let bad_os = OsStr::from_bytes(&[0xff, 0xfe]);
        assert!(matches!(
            boundary.resolve_path(Path::new(bad_os)),
            Err(WorkspaceBoundaryError::InvalidPath {
                reason: PathRejection::InvalidEncoding,
                ..
            })
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        assert!(matches!(
            boundary.resolve_path("bad*name"),
            Err(WorkspaceBoundaryError::IoFailure { .. })
        ));
        let bad_os = OsString::from_wide(&[0xd800]);
        assert!(matches!(
            boundary.resolve_path(Path::new(&bad_os)),
            Err(WorkspaceBoundaryError::InvalidPath {
                reason: PathRejection::InvalidEncoding,
                ..
            })
        ));
    }
}

#[cfg(unix)]
#[test]
fn unix_internal_symlink_resolves_and_workspace_escapes_fail_closed() {
    let ws = TempWorkspace::new("ws-sym");
    let outside = TempWorkspace::new("ws-out");
    let outside_file = outside.path().join("secret.txt");
    fs::write(&outside_file, "secret").expect("write outside");
    let inside_file = ws.path().join("ok.txt");
    fs::write(&inside_file, "ok").expect("write inside");

    std::os::unix::fs::symlink(&outside_file, ws.path().join("escape_file")).expect("link file");
    std::os::unix::fs::symlink(outside.path(), ws.path().join("escape_dir")).expect("link dir");
    std::os::unix::fs::symlink(
        outside.path().join("missing.txt"),
        ws.path().join("dangling"),
    )
    .expect("link dangling");
    std::os::unix::fs::symlink(&inside_file, ws.path().join("internal")).expect("link internal");

    let boundary = WorkspaceBoundary::bind("sess-sym", ws.path()).expect("bind");
    assert_eq!(
        boundary.resolve_path("internal").expect("internal link"),
        fs::canonicalize(&inside_file).expect("canon inside")
    );
    for escape in [
        "escape_file",
        "escape_dir/secret.txt",
        "escape_dir/new.txt",
        "dangling",
    ] {
        assert!(matches!(
            boundary.resolve_path(escape),
            Err(WorkspaceBoundaryError::SymlinkEscape { .. })
        ));
    }
}

#[cfg(unix)]
#[test]
fn unix_outside_live_and_dangling_symlinks_are_rejected() {
    let ws = TempWorkspace::new("ws-sym-out-a");
    let outside = TempWorkspace::new("ws-sym-out-b");
    let target = outside.path().join("real.txt");
    fs::write(&target, "secret").expect("write real");

    let live = outside.path().join("live_link");
    let dangling = outside.path().join("dangling_link");
    std::os::unix::fs::symlink(&target, &live).expect("link live");
    std::os::unix::fs::symlink(outside.path().join("gone.txt"), &dangling).expect("link dangling");

    let boundary = WorkspaceBoundary::bind("sess-sym-out", ws.path()).expect("bind");
    assert!(matches!(
        boundary.resolve_path(&live),
        Err(WorkspaceBoundaryError::SymlinkEscape { .. })
    ));
    assert!(matches!(
        boundary.resolve_path(&dangling),
        Err(WorkspaceBoundaryError::SymlinkEscape { .. })
    ));
}

#[cfg(windows)]
fn make_windows_junction(link: &Path, target: &Path) {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .status()
        .expect("spawn mklink");
    assert!(status.success(), "mklink /J should succeed");
}

#[cfg(windows)]
#[test]
fn windows_junction_escape_and_dangling_junctions_are_rejected() {
    let ws = TempWorkspace::new("ws-junc");
    let outside = TempWorkspace::new("ws-junc-out");
    let target = TempWorkspace::new("ws-junc-target");
    let gone = TempWorkspace::new("ws-junc-gone");
    let inside = ws.path().join("real_sub");
    fs::create_dir_all(&inside).expect("create inside sub");
    fs::write(outside.path().join("secret.txt"), "secret").expect("write outside");

    make_windows_junction(&ws.path().join("escape_dir"), outside.path());
    make_windows_junction(&ws.path().join("internal_dir"), &inside);
    make_windows_junction(&ws.path().join("dangling_dir"), gone.path());
    make_windows_junction(&outside.path().join("ext_live"), target.path());
    make_windows_junction(&outside.path().join("ext_dangling"), gone.path());
    fs::remove_dir(gone.path()).expect("remove gone target");

    let boundary = WorkspaceBoundary::bind("sess-junc", ws.path()).expect("bind");
    assert_eq!(
        boundary.resolve_path("internal_dir").expect("internal"),
        fs::canonicalize(&inside).expect("canon inside")
    );
    for escape in [
        "escape_dir\\secret.txt",
        "escape_dir\\new.txt",
        "dangling_dir",
    ] {
        assert!(matches!(
            boundary.resolve_path(escape),
            Err(WorkspaceBoundaryError::SymlinkEscape { .. })
        ));
    }
    assert!(matches!(
        boundary.resolve_path(outside.path().join("ext_live")),
        Err(WorkspaceBoundaryError::SymlinkEscape { .. })
    ));
    assert!(matches!(
        boundary.resolve_path(outside.path().join("ext_dangling")),
        Err(WorkspaceBoundaryError::SymlinkEscape { .. })
    ));
}

#[test]
fn workspace_boundary_error_display_covers_all_variants() {
    let errors = [
        WorkspaceBoundaryError::InvalidSessionId,
        invalid_path("", PathRejection::Empty),
        invalid_path("<non-utf8>", PathRejection::InvalidEncoding),
        invalid_path("a\0b", PathRejection::ControlCharacter),
        invalid_path(r"\\.\x", PathRejection::UnsafeNamespace),
        invalid_path("../x", PathRejection::ParentTraversal),
        invalid_path("C:x", PathRejection::InvalidPlatformForm),
        WorkspaceBoundaryError::NotADirectory {
            path: "/file".into(),
        },
        WorkspaceBoundaryError::OutsideWorkspace {
            path: "/etc".into(),
        },
        WorkspaceBoundaryError::SymlinkEscape {
            path: "link".into(),
        },
        WorkspaceBoundaryError::CrossSessionAccess {
            expected_session: "s1".into(),
            actual_session: "s2".into(),
        },
        WorkspaceBoundaryError::UnboundSession {
            session_id: "s1".into(),
            reason: "unbound".into(),
        },
        WorkspaceBoundaryError::IoFailure {
            path: "a/b".into(),
            reason: "err".into(),
        },
    ];
    for err in errors {
        assert!(!err.to_string().is_empty(), "empty display for {err:?}");
    }
}
