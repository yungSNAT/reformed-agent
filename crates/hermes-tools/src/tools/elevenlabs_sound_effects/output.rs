//! Check the destination before a billed request, then create one new audio file.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

/// A checked directory and unused name. There is no file to replace or clean
/// up if a request is cancelled or rejected.
#[derive(Debug)]
pub(super) struct PendingAudio {
    path: PathBuf,
    #[cfg(unix)]
    parent: File,
    #[cfg(windows)]
    _pins: Vec<File>,
}

impl PendingAudio {
    pub(super) async fn save(self, audio: Vec<u8>) -> io::Result<PathBuf> {
        // Finish the bounded write or roll it back even if our caller goes away.
        tokio::task::spawn_blocking(move || {
            let file = self.create()?;
            write_audio(&self.path, file, &audio)?;
            Ok(self.path)
        })
        .await?
    }

    #[cfg(unix)]
    fn create(&self) -> io::Result<File> {
        use rustix::fs::{openat, Mode, OFlags};

        let parent = self.path.parent().ok_or_else(denied)?;
        let name = self.path.file_name().ok_or_else(denied)?;
        if !still_open_at(&self.parent, parent) {
            return Err(denied());
        }
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(openat(&self.parent, name, flags, Mode::RUSR | Mode::WUSR)?.into())
    }

    #[cfg(windows)]
    fn create(&self) -> io::Result<File> {
        hermes_config::owner_only::create_new_or_plain(&self.path)
    }
}

fn still_open_at(file: &File, path: &Path) -> bool {
    hermes_config::file_identity_from_file(file)
        .zip(hermes_config::file_identity(path))
        .is_some_and(|(opened, current)| opened.same_file(&current))
}

fn write_audio(path: &Path, mut file: File, audio: &[u8]) -> io::Result<()> {
    if let Err(err) = file.write_all(audio).and_then(|()| file.sync_data()) {
        // The name may already belong to a different file.
        let _ = hermes_config::loader::remove_created_file_no_follow(path, file);
        return Err(err);
    }
    if !path.symlink_metadata()?.is_file() || !still_open_at(&file, path) {
        return Err(denied());
    }
    Ok(())
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "output directory escapes the configured media root",
    )
}

pub(super) fn create_new_under_root(
    root: &Path,
    output_dir: &Path,
    filename: &str,
) -> io::Result<PendingAudio> {
    let relative = output_dir.strip_prefix(root).map_err(|_| denied())?;
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
        || Path::new(filename).file_name() != Some(filename.as_ref())
    {
        return Err(denied());
    }
    fs::create_dir_all(root)?;
    prepare_audio(root, relative, filename)
}

fn allow_existing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

fn require_absent<T>(result: io::Result<T>) -> io::Result<()> {
    match result {
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn prepare_audio(root: &Path, relative: &Path, filename: &str) -> io::Result<PendingAudio> {
    use rustix::fs::{accessat, mkdirat, open, openat, statat, Access, AtFlags, Mode, OFlags};

    let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = open(root, directory, Mode::empty())?;
    for part in relative {
        allow_existing(mkdirat(&dir, part, Mode::RWXU).map_err(io::Error::from))?;
        dir = openat(&dir, part, directory, Mode::empty())?;
    }
    accessat(
        &dir,
        ".",
        Access::WRITE_OK | Access::EXEC_OK,
        AtFlags::empty(),
    )?;
    require_absent(statat(&dir, filename, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from))?;
    Ok(PendingAudio {
        path: root.join(relative).join(filename),
        parent: dir.into(),
    })
}

#[cfg(windows)]
fn pin_directory(path: &Path, output: bool) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ADD_FILE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    };

    // Deny writes and renames through the save. Check the handle itself so
    // a junction cannot be substituted between a path check and the open.
    let access = FILE_READ_ATTRIBUTES | if output { FILE_ADD_FILE } else { 0 };
    let dir = File::options()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(denied());
    }
    Ok(dir)
}

#[cfg(windows)]
fn prepare_audio(root: &Path, relative: &Path, filename: &str) -> io::Result<PendingAudio> {
    let mut path = root.to_path_buf();
    let mut parts = relative.iter().peekable();
    let mut pins = vec![pin_directory(root, parts.peek().is_none())?];
    while let Some(part) = parts.next() {
        path.push(part);
        allow_existing(fs::create_dir(&path))?;
        pins.push(pin_directory(&path, parts.peek().is_none())?);
    }
    path.push(filename);
    require_absent(path.symlink_metadata())?;
    Ok(PendingAudio { path, _pins: pins })
}

#[test]
fn failed_writes_clean_up_only_the_file_we_opened() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("fixture.mp3");
    fs::write(&path, b"").unwrap();
    let file = File::open(&path).unwrap();
    assert!(write_audio(&path, file, b"sample").is_err());
    assert!(!path.exists());

    fs::write(&path, b"neighbour").unwrap();
    let other = root.path().join("other");
    fs::write(&other, b"fixture").unwrap();
    let file = File::open(&other).unwrap();
    assert!(write_audio(&path, file, b"sample").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"neighbour");
    assert_eq!(fs::read(&other).unwrap(), b"fixture");
}

#[test]
fn a_replacement_cannot_be_reported_as_the_saved_sound() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("fixture.mp3");
    let file = File::create(&path).unwrap();
    let moved = root.path().join("moved");
    fs::rename(&path, &moved).unwrap();
    fs::write(&path, b"neighbour").unwrap();
    assert!(write_audio(&path, file, b"sample").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"neighbour");
    assert_eq!(fs::read(&moved).unwrap(), b"sample");
}

#[test]
fn an_unreadable_destination_is_not_absent() {
    let kind = io::ErrorKind::PermissionDenied;
    assert_eq!(
        require_absent::<()>(Err(kind.into())).unwrap_err().kind(),
        kind
    );
}

#[cfg(unix)]
#[test]
fn preflight_matches_write_access_to_a_read_only_directory() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let original = dir.metadata().unwrap().permissions();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o500)).unwrap();
    // A privileged runner can still create files despite the mode bits.
    let writable = File::create(dir.join("probe")).is_ok();
    let pending = create_new_under_root(dir, dir, "fixture.mp3");
    fs::set_permissions(dir, original).unwrap();
    assert_eq!(pending.is_ok(), writable);
    assert!(!dir.join("fixture.mp3").exists());
}

#[cfg(windows)]
#[test]
fn output_directory_is_pinned_until_the_request_ends() {
    let root = tempfile::tempdir().unwrap();
    let audio = root.path().join("audio");
    let moved = root.path().join("moved");
    let pending = create_new_under_root(root.path(), &audio, "fixture.mp3").unwrap();
    assert!(fs::rename(&audio, &moved).is_err());
    drop(pending);
    fs::rename(audio, &moved).unwrap();
    assert_eq!(fs::read_dir(moved).unwrap().count(), 0);
}
