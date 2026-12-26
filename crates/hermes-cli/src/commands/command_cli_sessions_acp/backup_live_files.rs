// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What holds only whilst a home's processes run: the databases they have open, the logs they
//! add to and the files that mark them as running.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::Path;

use hermes_core::AgentError;
use rusqlite::{Connection, OpenFlags};

use super::CLI_BACKUP_HERMES_PREFIX;
use crate::commands::backup_command::{copy_db_file, gateway_owns, gateway_refusal};
use crate::commands::INTERACTIVE_SESSION_LOCK_FILE;

/// What SQLite adds to a database's name for the files it keeps beside it.
const SIDE_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Only the home and its direct profile roots hold runtime markers.
pub(super) fn is_run_file(path: &Path) -> bool {
    let marks = [
        "gateway.pid",
        "gateway.lock",
        "cron.pid",
        INTERACTIVE_SESSION_LOCK_FILE,
    ];
    let parent = path.parent().unwrap_or(Path::new(""));
    (parent.as_os_str().is_empty() || parent.parent() == Some(Path::new("profiles")))
        && path
            .file_name()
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

/// Strip only an exact SQLite suffix, without changing the native filename.
pub(super) fn side_file_owner(path: &Path) -> io::Result<Option<(&Path, &'static str)>> {
    let bytes = path.as_os_str().as_encoded_bytes();
    let Some((base, suffix)) = SIDE_SUFFIXES.into_iter().find_map(|suffix| {
        bytes
            .strip_suffix(suffix.as_bytes())
            .map(|base| (base, suffix))
    }) else {
        return Ok(None);
    };
    let name = std::str::from_utf8(base);
    #[cfg(unix)]
    if name.is_err() {
        use std::os::unix::ffi::OsStrExt;
        return Ok(Some((Path::new(OsStr::from_bytes(base)), suffix)));
    }
    Ok(Some((Path::new(name.map_err(io::Error::other)?), suffix)))
}

pub(super) fn is_database_file(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => is_database(File::open(path)?),
        Ok(_) => Ok(false),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// An orphan log must not travel to a different database as an ordinary file.
fn is_side_file(path: &Path) -> io::Result<bool> {
    let Some((file, suffix)) = side_file_owner(path)? else {
        return Ok(false);
    };
    if !is_database_file(file)? {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.is_file()
            && meta.len() >= 8
            && recovery_header(path.as_os_str(), suffix, meta.len())?
        {
            return Err(io::Error::other(format!(
                "Recovery file {path:?} has no matching database. Preserve it before retrying."
            )));
        }
        return Ok(false);
    }
    check_side_files(file)?;
    Ok(true)
}

/// SQLite can leave an empty file. Otherwise require its header and minimum size.
/// See sqlite.org/fileformat2.html and sqlite.org/walformat.html (native-endian WAL index).
fn recovery_header(path: &OsStr, suffix: &str, len: u64) -> io::Result<bool> {
    if len == 0 {
        return Ok(true);
    }
    let mut header = [0; 8];
    File::open(path)?.read_exact(&mut header)?;
    Ok(match suffix {
        "-wal" => {
            len >= 32
                && matches!(header, [0x37, 0x7f, 0x06, 0x82 | 0x83, ..])
                && header[4..] == 3_007_000_u32.to_be_bytes()
        }
        "-shm" => len.is_multiple_of(32_768) && header[..4] == 3_007_000_u32.to_ne_bytes(),
        _ => len >= 28 && header == [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7],
    })
}

/// Reject ambiguous siblings. Only active files need settling before a restore.
fn check_side_files(database: &Path) -> io::Result<bool> {
    let mut present = false;
    for suffix in SIDE_SUFFIXES {
        let mut path = database.as_os_str().to_owned();
        path.push(suffix);
        let meta = match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        // TRUNCATE leaves an empty journal. PERSIST clears its 28-byte header at commit.
        if suffix == "-journal" && meta.is_file() && database.is_file() {
            if meta.len() == 0 {
                continue;
            }
            let mut header = [0; 28];
            File::open(&path)?.read_exact(&mut header)?;
            if header == [0; 28] {
                continue;
            }
        }
        if !meta.is_file() || !recovery_header(&path, suffix, meta.len())? {
            return Err(io::Error::other(format!(
                "Cannot identify {path:?} as a SQLite recovery file. Check it before retrying."
            )));
        }
        present = true;
    }
    Ok(present)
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
        if at_root && leaf == "state-snapshots" {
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
            let relative = name
                .strip_prefix(CLI_BACKUP_HERMES_PREFIX)
                .expect("home entry");
            if !is_run_file(relative) {
                append_file(tar, &name, &path)?;
            }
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
    check_side_files(path)?;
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
    if !check_side_files(target)? {
        return Ok(());
    }
    if is_database_file(target)? {
        // The last connection to close folds the log in and removes it.
        let _ = Connection::open_with_flags(target, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .and_then(|db| db.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(())));
        if !check_side_files(target)? {
            return Ok(());
        }
    }
    Err(AgentError::Config(format!(
        "{} is open in another process, missing or damaged. Nothing was restored. Close every \
         session using this home. Preserve the database and recovery files before retrying.",
        target.display()
    )))
}

#[cfg(test)]
mod backup_live_file_tests {
    use super::*;

    #[test]
    fn a_directory_is_not_a_gateway_pid_file() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("gateway.pid")).unwrap();
        assert!(!gateway_owns(home.path()));
        assert!(!is_database_file(home.path()).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_gateway_marker_that_cannot_be_inspected_blocks_import() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("file");
        std::fs::write(&home, b"").unwrap();
        assert_eq!(
            std::fs::symlink_metadata(home.join("gateway.pid"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotADirectory
        );
        assert!(gateway_owns(&home));
        assert_eq!(
            is_database_file(&home.join("data")).unwrap_err().kind(),
            io::ErrorKind::NotADirectory
        );
    }

    #[test]
    fn an_inactive_persistent_journal_does_not_block_backup_or_restore() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("notes.db");
        let journal = home.path().join("notes.db-journal");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=PERSIST; CREATE TABLE notes(x); INSERT INTO notes VALUES (42);",
        )
        .unwrap();
        drop(conn);
        assert!(journal.metadata().unwrap().len() > 0);
        assert!(is_side_file(&journal).unwrap());
        settle_database(&db).unwrap();
        let mut tar = tar::Builder::new(Vec::new());
        append_home(&mut tar, home.path()).unwrap();
        let data = tar.into_inner().unwrap();
        let mut archive = tar::Archive::new(&data[..]);
        let names: Vec<_> = archive
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().into_owned())
            .collect();
        assert!(names.contains(&Path::new("hermes/notes.db").to_owned()));
        assert!(!names.contains(&Path::new("hermes/notes.db-journal").to_owned()));
        std::fs::write(&journal, b"").unwrap();
        settle_database(&db).unwrap();
        std::fs::write(&journal, [1; 28]).unwrap();
        assert!(settle_database(&db).is_err());
    }

    #[test]
    fn backup_includes_a_read_only_database() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("notes.db");
        Connection::open(&db)
            .unwrap()
            .execute_batch("CREATE TABLE notes(x); INSERT INTO notes VALUES (42);")
            .unwrap();
        let original = db.metadata().unwrap().permissions();
        let mut read_only = original.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&db, read_only).unwrap();
        let mut tar = tar::Builder::new(Vec::new());
        append_file(&mut tar, Path::new("notes.db"), &db).unwrap();
        std::fs::set_permissions(&db, original).unwrap();
        let data = tar.into_inner().unwrap();
        let copy = home.path().join("copy");
        tar::Archive::new(&data[..]).unpack(&copy).unwrap();
        let conn = Connection::open(copy.join("notes.db")).unwrap();
        assert_eq!(
            conn.query_row("SELECT x FROM notes", [], |row| row.get::<_, i32>(0))
                .unwrap(),
            42
        );
    }

    #[test]
    fn sqlite_recovery_headers_need_their_format_and_size() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("candidate");
        let mut wal = [0x37, 0x7f, 0x06, 0x83, 0, 0, 0, 0];
        wal[4..].copy_from_slice(&3_007_000_u32.to_be_bytes());
        let mut shm = [0; 8];
        shm[..4].copy_from_slice(&3_007_000_u32.to_ne_bytes());
        let journal = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];
        for (suffix, mut bytes, size) in [
            ("-wal", wal, 32),
            ("-shm", shm, 32_768),
            ("-journal", journal, 28),
        ] {
            std::fs::write(&file, bytes).unwrap();
            let valid = |len| recovery_header(file.as_os_str(), suffix, len).unwrap();
            assert!(valid(size));
            assert!(!valid(size - 1));
            bytes[0] ^= 1;
            std::fs::write(&file, bytes).unwrap();
            assert!(!valid(size));
        }
    }

    #[test]
    fn ambiguous_database_siblings_stop_backup_and_import_without_changing_them() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("notes.db");
        Connection::open(&db)
            .unwrap()
            .execute_batch("CREATE TABLE n(x)")
            .unwrap();
        for suffix in SIDE_SUFFIXES {
            let sibling = dir.path().join(format!("notes.db{suffix}"));
            std::fs::write(&sibling, b"ordinary notes").unwrap();
            let mut tar = tar::Builder::new(Vec::new());
            assert!(append_home(&mut tar, dir.path()).is_err());
            assert!(settle_database(&db).is_err());
            assert_eq!(std::fs::read(&sibling).unwrap(), b"ordinary notes");
            std::fs::remove_file(sibling).unwrap();
        }
        let wal = dir.path().join("notes.db-wal");
        std::fs::write(&wal, b"").unwrap();
        assert!(check_side_files(&db).unwrap());
        std::fs::remove_file(&wal).unwrap();
        std::fs::create_dir(&wal).unwrap();
        assert!(check_side_files(&db).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn side_files_use_native_names_even_when_lossy_names_collide() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join(OsStr::from_bytes(b"notes\xff"));
        let side = dir.path().join(OsStr::from_bytes(b"notes\xff-wal"));
        std::fs::write(dir.path().join("notes\u{fffd}"), b"SQLite format 3\0").unwrap();
        std::fs::write(&side, b"notes").unwrap();
        assert!(!is_side_file(&side).unwrap());
        std::fs::write(database, b"SQLite format 3\0").unwrap();
        std::fs::write(&side, b"").unwrap();
        assert!(is_side_file(&side).unwrap());
    }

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
        let folder = entries.next().unwrap().unwrap();
        assert!(folder.header().entry_type().is_dir());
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
        let check = || {
            let mut tar = tar::Builder::new(Vec::new());
            append_home(&mut tar, home.path()).unwrap();
            let bytes = tar.into_inner().unwrap();
            assert_eq!(tar::Archive::new(&bytes[..]).entries().unwrap().count(), 1);
        };
        check();
        outside.close().unwrap();
        check();
    }
}
