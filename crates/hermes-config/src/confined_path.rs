//! Joining a relative path below a folder without leaving it.

use std::fs;
use std::path::{Component, Path, PathBuf};

/// `base/rel` for a `rel` of plain names. A root, prefix, `.` or `..` component, an empty `rel`
/// or a symlink at any step below `base` is refused: links are never followed.
pub fn join_confined(base: &Path, rel: &str) -> Option<PathBuf> {
    let mut path = base.to_path_buf();
    for part in Path::new(rel).components() {
        let Component::Normal(name) = part else {
            return None;
        };
        path.push(name);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            return None;
        }
    }
    (path != base).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_names_stay_below_the_base() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        assert_eq!(
            join_confined(base, "cron/job.json"),
            Some(base.join("cron").join("job.json"))
        );
        for rel in [
            "",
            ".",
            "./x",
            "..",
            "../x",
            "a/../../x",
            "/abs",
            "a//../..",
        ] {
            assert_eq!(join_confined(base, rel), None, "{rel}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_below_the_base_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, outside) = (tmp.path().join("base"), tmp.path().join("outside"));
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, base.join("link")).unwrap();
        assert_eq!(join_confined(&base, "link"), None);
        assert_eq!(join_confined(&base, "link/x"), None);
    }

    /// A drive or device name in any component would replace or leave the path on Windows.
    #[cfg(windows)]
    #[test]
    fn drive_stream_device_and_trimmed_names_are_refused_on_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        for rel in [
            "C:",
            "C:name",
            "pairing/C:x.json",
            "state-snapshots/C:",
            r"\\?\C:\x",
            r"\\server\share\x",
            "//server/share/x",
            "NUL",
            "a/nul.txt",
            "COM1",
            "name.",
            "name ",
            "a:stream",
        ] {
            assert_eq!(join_confined(base, rel), None, "{rel}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_below_the_base_is_refused_on_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, outside) = (tmp.path().join("base"), tmp.path().join("outside"));
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(base.join("link"))
            .arg(&outside)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert_eq!(join_confined(&base, "link"), None);
        assert_eq!(join_confined(&base, "link/x"), None);
    }
}
