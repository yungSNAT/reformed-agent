// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Returns `true` when `home` is safe for Windows test discovery to read,
/// rejecting the real OS profile and any path whose canonical target cannot be verified.
pub(crate) fn is_non_profile_home(home: &Path, real_raw: Option<&Path>) -> bool {
    let Some(real_raw) = real_raw else {
        return true;
    };
    let Ok(real) = real_raw.canonicalize() else {
        return false;
    };
    match home.canonicalize() {
        Ok(canonical) => canonical != real,
        Err(_) => matches!(
            home.symlink_metadata(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound
        ),
    }
}

pub(crate) fn non_profile_home(var: Option<&OsStr>, real_raw: Option<&Path>) -> Option<PathBuf> {
    var.filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .filter(|home| is_non_profile_home(home, real_raw))
}

pub(crate) fn non_profile_homes(var: Option<&OsStr>, real_raw: Option<&Path>) -> Vec<PathBuf> {
    non_profile_home(var, real_raw).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::{is_non_profile_home, non_profile_home, non_profile_homes};

    #[test]
    fn rejects_the_real_profile_empty_values_and_unverified_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let real = tmp.path().join("real");
        let fixture = tmp.path().join("fixture");
        let missing = tmp.path().join("missing");
        std::fs::create_dir(&real).expect("create real dir");
        std::fs::create_dir(&fixture).expect("create fixture dir");

        assert!(is_non_profile_home(&fixture, None));
        assert!(!is_non_profile_home(&fixture, Some(&missing)));
        assert!(!is_non_profile_home(&real, Some(&real)));
        assert!(is_non_profile_home(&fixture, Some(&real)));
        assert!(is_non_profile_home(&missing, Some(&real)));

        #[cfg(unix)]
        {
            let dangling = tmp.path().join("dangling");
            std::os::unix::fs::symlink(&missing, &dangling).expect("create dangling link");
            assert!(!is_non_profile_home(&dangling, Some(&real)));
        }

        assert!(non_profile_home(None, Some(&real)).is_none());
        assert!(non_profile_home(Some("".as_ref()), Some(&real)).is_none());
        assert!(non_profile_home(Some(real.as_os_str()), Some(&real)).is_none());
        assert_eq!(
            non_profile_home(Some(fixture.as_os_str()), Some(&real)).as_deref(),
            Some(fixture.as_path())
        );
        assert!(non_profile_homes(Some(real.as_os_str()), Some(&real)).is_empty());
        assert_eq!(
            non_profile_homes(Some(fixture.as_os_str()), Some(&real)),
            vec![fixture]
        );
    }
}
