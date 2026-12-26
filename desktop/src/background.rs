// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The legacy desktop's per-profile choice. Only an explicit yes authorises startup.

use std::io;
use std::io::Read;
use std::io::Write;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::open_flag;

const FILE: &str = "desktop-shared-gateway";

/// Saved preference at launch, independent of any fallback during this run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    Ask,
    Keep,
    Stop,
}

pub(crate) fn read(home: &Path) -> Choice {
    read_checked(home).unwrap_or(Choice::Ask)
}

#[cfg(unix)]
fn check_home(home: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let dir = home.metadata()?;
    if dir.uid() != rustix::process::geteuid().as_raw() || dir.mode() & 0o022 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

#[cfg(unix)]
fn open_flag(home: &Path) -> io::Result<std::fs::File> {
    use rustix::fs::Mode;
    use rustix::fs::OFlags;
    check_home(home)?;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(rustix::fs::open(home.join(FILE), flags, Mode::empty())?.into())
}

fn read_checked(home: &Path) -> io::Result<Choice> {
    let file = open_flag(home)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > 16 {
        return Ok(Choice::Ask);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::geteuid().as_raw()
            || meta.nlink() != 1
            || meta.mode() & 0o022 != 0
        {
            return Ok(Choice::Ask);
        }
    }
    let mut value = String::new();
    file.take(17).read_to_string(&mut value)?;
    Ok(match value.trim_end_matches(['\r', '\n']) {
        "yes" => Choice::Keep,
        "no" => Choice::Stop,
        _ => Choice::Ask,
    })
}

pub(crate) fn save(home: &Path, keep: bool) -> io::Result<()> {
    #[cfg(unix)]
    check_home(home)?;
    let mut tmp = tempfile::NamedTempFile::new_in(home)?;
    tmp.write_all(if keep { b"yes\n" } else { b"no\n" })?;
    tmp.persist(home.join(FILE))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hard_link_cannot_transfer_consent_between_profiles() {
        let a = tempfile::tempdir().expect("profile");
        let b = tempfile::tempdir().expect("other profile");
        save(a.path(), true).expect("opt in");
        std::fs::hard_link(a.path().join(FILE), b.path().join(FILE)).expect("link");
        assert_eq!(read(b.path()), Choice::Ask);
        assert_eq!(read(a.path()), Choice::Ask);
        save(b.path(), false).expect("replace link");
        assert_eq!(read(a.path()), Choice::Keep);
        assert_eq!(read(b.path()), Choice::Stop);
    }

    #[test]
    fn only_regular_bounded_profile_choices_are_honoured() {
        let a = tempfile::tempdir().expect("profile");
        let b = tempfile::tempdir().expect("second profile");
        let path = a.path().join(FILE);
        for invalid in ["", "true", "yes please", "yes\nno", &"yes\n".repeat(10)] {
            std::fs::write(&path, invalid).expect("fixture");
            assert_eq!(read(a.path()), Choice::Ask);
        }
        // 16 bytes is the longest file read; one more is refused, whatever it says.
        for (newlines, choice) in [(13, Choice::Keep), (14, Choice::Ask)] {
            std::fs::write(&path, format!("yes{}", "\n".repeat(newlines))).expect("fixture");
            assert_eq!(read(a.path()), choice, "{newlines} newlines");
        }
        save(a.path(), true).expect("opt in");
        assert_eq!(read(a.path()), Choice::Keep);
        assert_eq!(read(b.path()), Choice::Ask);
        save(a.path(), false).expect("opt out");
        assert_eq!(read(a.path()), Choice::Stop);
        std::fs::create_dir(b.path().join(FILE)).expect("blocked");
        assert!(save(b.path(), true).is_err());
        assert_eq!(std::fs::read_dir(b.path()).expect("list").count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_in_place_of_the_choice_cannot_hold_up_the_app() {
        let home = tempfile::tempdir().expect("profile");
        let made = std::process::Command::new("mkfifo")
            .arg(home.path().join(FILE))
            .status()
            .expect("mkfifo");
        assert!(made.success(), "mkfifo failed");
        let path = home.path().to_owned();
        let (send, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || send.send(read(&path)));
        let wait = std::time::Duration::from_secs(10);
        assert_eq!(answer.recv_timeout(wait), Ok(Choice::Ask));
    }

    #[cfg(unix)]
    #[test]
    fn links_and_writable_choices_cannot_grant_consent() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().expect("profile");
        let other = home.path().join("other");
        std::fs::write(&other, "yes").expect("other");
        let path = home.path().join(FILE);
        std::os::unix::fs::symlink(&other, &path).expect("link");
        assert_eq!(read(home.path()), Choice::Ask);
        save(home.path(), false).expect("replace link");
        assert_eq!(std::fs::read_to_string(other).expect("original"), "yes");
        save(home.path(), true).expect("opt in");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666)).expect("mode");
        assert_eq!(read(home.path()), Choice::Ask);
        save(home.path(), true).expect("restore");
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o777))
            .expect("shared");
        assert_eq!(read(home.path()), Choice::Ask);
        assert!(save(home.path(), true).is_err());
    }
}
