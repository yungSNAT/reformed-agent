//! What holds only whilst a home's processes run: the databases they have open, the logs they
//! add to and the files that mark them as running.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use hermes_core::AgentError;
use rusqlite::{Connection, OpenFlags};

use super::CLI_BACKUP_HERMES_PREFIX;
use crate::commands::backup_command::{copy_db_file, gateway_owns, gateway_refusal};
use crate::commands::INTERACTIVE_SESSION_LOCK_FILE;

/// What SQLite adds to a database's name for the files it keeps beside it.
const SIDE_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Whether `path` is named like a file that marks a running process of this machine.
pub(super) fn is_run_file(path: &Path) -> bool {
    let marks = [
        "gateway.pid",
        "gateway.lock",
        "cron.pid",
        INTERACTIVE_SESSION_LOCK_FILE,
    ];
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| marks.contains(&name))
}

/// Whether `content` starts as every SQLite 3 database does.
pub(super) fn is_database(mut content: impl Read) -> io::Result<bool> {
    let mut start = [0; 16];
    match content.read_exact(&mut start) {
        Ok(()) => Ok(start == *b"SQLite format 3\0"),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(err) => Err(err),
    }
}

/// Whether `path` is a file SQLite keeps beside a database, which a copy of that database
/// already takes in.
fn is_side_file(path: &Path) -> io::Result<bool> {
    let path = path.to_string_lossy();
    let database = SIDE_SUFFIXES
        .iter()
        .find_map(|suffix| path.strip_suffix(suffix))
        .map(Path::new);
    match database {
        Some(file) if file.is_file() => is_database(File::open(file)?),
        _ => Ok(false),
    }
}

/// Archives `hermes_dir` as `hermes/`, leaving out the files that mark a running process and
/// `state-snapshots`: up to 20 local copies of the home's state that `/backup snapshot` keeps,
/// which would make each archive about 20 times larger, and the archive is itself a copy of that
/// state.
pub(in crate::commands) fn append_home<W: Write>(
    tar: &mut tar::Builder<W>,
    hermes_dir: &Path,
) -> io::Result<()> {
    append_folder(tar, Path::new(CLI_BACKUP_HERMES_PREFIX), hermes_dir)
}

fn append_folder<W: Write>(tar: &mut tar::Builder<W>, name: &Path, dir: &Path) -> io::Result<()> {
    tar.append_dir(name, dir)?;
    let at_root = name == Path::new(CLI_BACKUP_HERMES_PREFIX);
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let leaf = entry.file_name();
        if is_run_file(Path::new(&leaf)) || (at_root && leaf == "state-snapshots") {
            continue;
        }
        let (name, path) = (name.join(leaf), entry.path());
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                eprintln!("Skipping link or junction {path:?}");
                continue;
            }
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            append_folder(tar, &name, &path)?;
        } else if kind.is_file() {
            append_file(tar, &name, &path)?;
        } else {
            eprintln!("Skipping link or special file {path:?}");
        }
    }
    Ok(())
}

/// Archives the file at `path` as `name`, a database as SQLite copies it, so that the copy holds
/// what its open log adds and no page is caught half written.
pub(in crate::commands) fn append_file<W: Write>(
    tar: &mut tar::Builder<W>,
    name: &Path,
    path: &Path,
) -> io::Result<()> {
    if is_side_file(path)? {
        return Ok(());
    }
    let kind = std::fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        return tar.append_dir(name, path);
    }
    if !kind.is_file() {
        return Err(io::Error::other(format!("Not a regular file: {path:?}")));
    }
    let mut file = File::open(path)?;
    if !is_database(&mut file)? {
        file.rewind()?;
        return append_regular_file(tar, name, file);
    }
    drop(file);
    let folder = tempfile::tempdir()?;
    let copy = folder.path().join("copy.db");
    copy_db_file(path, &copy)
        .map_err(|err| io::Error::other(format!("{}: {err}", path.display())))?;
    append_regular_file(tar, name, File::open(copy)?)
}

/// Archives exactly the bytes the entry's header counts. A log that grew meanwhile would
/// otherwise push every later entry out of place.
fn append_regular_file<W: Write>(
    tar: &mut tar::Builder<W>,
    name: &Path,
    file: File,
) -> io::Result<()> {
    let meta = file.metadata()?;
    let mut header = tar::Header::new_gnu();
    header.set_metadata(&meta);
    append_exact(tar, name, header, file)
}

fn append_exact<W: Write>(
    tar: &mut tar::Builder<W>,
    name: &Path,
    mut header: tar::Header,
    file: impl Read,
) -> io::Result<()> {
    let mut content = file.take(header.size()?);
    tar.append_data(&mut header, name, &mut content)?;
    if content.limit() != 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "File shrank during backup",
        ));
    }
    Ok(())
}

/// Refuses an import whilst a gateway runs in `hermes_dir` or one of its profiles, as it would
/// go on writing to the files being replaced.
pub(in crate::commands) fn refuse_running_gateway(hermes_dir: &Path) -> Result<(), AgentError> {
    let check = |home: &Path| {
        if !gateway_owns(home) {
            return Ok(());
        }
        Err(AgentError::Config(format!(
            "{}: {}",
            home.display(),
            gateway_refusal(cfg!(unix))
        )))
    };
    check(hermes_dir)?;
    let profiles = match std::fs::read_dir(hermes_dir.join("profiles")) {
        Ok(profiles) => profiles,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(AgentError::Io(e.to_string())),
    };
    for entry in profiles {
        let path = entry.map_err(|e| AgentError::Io(e.to_string()))?.path();
        if path.is_dir() {
            check(&path)?;
        }
    }
    Ok(())
}

/// Clears the files a stopped process left beside the database at `target`, folding its log in,
/// so that none is replayed into the database an import writes there. Refuses one that is open.
pub(super) fn settle_database(target: &Path) -> Result<(), AgentError> {
    let left = || -> Vec<PathBuf> {
        let path = target.as_os_str().to_owned();
        SIDE_SUFFIXES
            .iter()
            .map(|suffix| {
                let mut path = path.clone();
                path.push(suffix);
                PathBuf::from(path)
            })
            .filter(|path| path.exists())
            .collect()
    };
    if left().is_empty() {
        return Ok(());
    }
    // Whether either step worked shows in what is left.
    if target.exists() {
        // The last connection to close folds the log in and removes it.
        let _ = Connection::open_with_flags(target, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .and_then(|db| db.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(())));
    } else {
        for file in left() {
            let _ = std::fs::remove_file(file);
        }
    }
    if left().is_empty() {
        return Ok(());
    }
    Err(AgentError::Config(format!(
        "{} is open in another process, or damaged. Nothing was restored. Close every session \
         that uses this home and import again. If the database is damaged, move it and the files \
         beside it away first.",
        target.display()
    )))
}

#[cfg(test)]
mod backup_live_file_tests {
    use super::*;

    #[test]
    fn a_header_read_error_does_not_turn_a_database_into_a_plain_file() {
        let home = tempfile::tempdir().unwrap();
        let write_only = File::create(home.path().join("unreadable")).unwrap();
        assert!(is_database(write_only).is_err());
    }

    #[test]
    fn backup_keeps_every_byte_after_checking_the_header() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("notes");
        for bytes in [b"".as_slice(), b"short", b"SQLite format 3!\0more"] {
            std::fs::write(&path, bytes).unwrap();
            let mut tar = tar::Builder::new(Vec::new());
            append_file(&mut tar, Path::new("notes"), &path).unwrap();
            let data = tar.into_inner().unwrap();
            let mut archive = tar::Archive::new(&data[..]);
            let mut entry = archive.entries().unwrap().next().unwrap().unwrap();
            let mut saved = Vec::new();
            entry.read_to_end(&mut saved).unwrap();
            assert_eq!(saved, bytes);
        }
    }

    #[test]
    fn a_shrinking_file_cannot_be_saved_with_invented_bytes() {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(4);
        let error = append_exact(&mut tar, Path::new("entry"), header, &b"abc"[..]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn import_refuses_an_unreadable_profiles_directory() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("profiles"), "not a directory").unwrap();
        assert!(refuse_running_gateway(home.path()).is_err());
    }

    #[test]
    fn an_idle_profile_allows_restore_and_non_profiles_are_ignored() {
        let home = tempfile::tempdir().unwrap();
        let profiles = home.path().join("profiles");
        std::fs::create_dir_all(profiles.join("idle")).unwrap();
        std::fs::write(profiles.join("notes"), "not a profile").unwrap();
        refuse_running_gateway(home.path()).unwrap();
    }

    #[test]
    fn an_external_directory_entry_does_not_copy_its_contents() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("outside"), "excluded").unwrap();
        let mut tar = tar::Builder::new(Vec::new());
        append_file(&mut tar, Path::new("folder"), dir.path()).unwrap();
        let bytes = tar.into_inner().unwrap();
        let mut archive = tar::Archive::new(&bytes[..]);
        let mut entries = archive.entries().unwrap();
        assert!(entries.next().unwrap().unwrap().header().entry_type().is_dir());
        assert!(entries.next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_a_collected_file_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "private").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let mut tar = tar::Builder::new(Vec::new());
        assert!(append_file(&mut tar, Path::new("link"), &link).is_err());
        assert!(tar.get_ref().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn backup_does_not_descend_into_a_directory_link() {
        let home = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(home.path(), home.path().join("loop")).unwrap();
        std::fs::write(home.path().join("keep"), "saved").unwrap();
        let _socket =
            std::os::unix::net::UnixListener::bind(home.path().join("gateway.sock")).unwrap();
        let mut tar = tar::Builder::new(Vec::new());
        append_home(&mut tar, home.path()).unwrap();
        let bytes = tar.into_inner().unwrap();
        let mut archive = tar::Archive::new(&bytes[..]);
        let names: Vec<_> = archive
            .entries()
            .unwrap()
            .map(|entry| entry.unwrap().path().unwrap().into_owned())
            .collect();
        assert_eq!(names, [Path::new("hermes"), Path::new("hermes/keep")]);
    }

    #[cfg(windows)]
    #[test]
    fn backup_skips_a_junction_to_another_directory() {
        use hermes_core::subprocess::CommandNoWindowExt;

        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let link = home.path().join("junction");
        let status = std::process::Command::new("cmd")
            .suppress_windows_console()
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(outside.path())
            .status()
            .unwrap();
        assert!(status.success());
        let mut tar = tar::Builder::new(Vec::new());
        append_home(&mut tar, home.path()).unwrap();
        let bytes = tar.into_inner().unwrap();
        assert_eq!(tar::Archive::new(&bytes[..]).entries().unwrap().count(), 1);
    }
}
