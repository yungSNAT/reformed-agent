//! The plugin fingerprint: SHA-256 over a plugin folder's entries.

use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

const FINGERPRINT_TAG: &[u8] = b"reformed-agent plugin fingerprint v1\0";
/// Files a file manager or the system leaves in any folder; they hold no code.
pub(crate) const LITTER: &[&str] = &[".DS_Store", "Thumbs.db", "desktop.ini"];

/// SHA-256 over a plugin folder's entries, independent of creation order,
/// platform path separators and text line endings. A link anywhere in the
/// tree, the folder itself included, is an error: what it leads to would not
/// be in the fingerprint. See the plugin docs for the exact algorithm.
pub fn fingerprint(plugin_dir: &Path) -> io::Result<String> {
    fingerprint_with(plugin_dir, |_, _| {})
}

/// Inspect each regular file from the same buffer used for the fingerprint.
pub(crate) fn fingerprint_with(
    plugin_dir: &Path,
    mut inspect: impl FnMut(&str, Option<&[u8]>),
) -> io::Result<String> {
    if is_link(&std::fs::symlink_metadata(plugin_dir)?) {
        return Err(linked(&format!("{:?}", plugin_dir.to_string_lossy())));
    }
    let mut entries = Vec::new();
    collect(plugin_dir, "", &mut entries)?;
    // Relative paths are unique, so this orders by path bytes.
    entries.sort_unstable();
    let mut hash = Sha256::new();
    hash.update(FINGERPRINT_TAG);
    for (relative, path, tag) in entries {
        hash.update([tag]);
        put(&mut hash, relative.as_bytes());
        match tag {
            b'F' => {
                let bytes = read_entry(&relative, open_metadata(&path)?)?;
                inspect(&relative, Some(&bytes));
                put(&mut hash, &normalise(bytes));
            }
            b'H' => put(&mut hash, head_commit(&path).as_bytes()),
            _ => inspect(&relative, None),
        }
    }
    Ok(hex::encode(hash.finalize()))
}

fn read_entry(relative: &str, mut file: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if matches!(relative, "plugin.json" | "mcp.json") {
        // Reject an incomplete fingerprint before any package commands are parsed.
        let limit = crate::agent_plugins::MAX_JSON_BYTES;
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("{relative} is larger than {limit} bytes"),
            ));
        }
    } else {
        file.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

#[test]
fn only_root_package_json_stops_at_the_first_overflow_byte() {
    let data = vec![0xff; crate::agent_plugins::MAX_JSON_BYTES + 2];
    for name in ["mcp.json", "plugin.json"] {
        let mut input = data.as_slice();
        assert_eq!(
            read_entry(name, &mut input).unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
        assert_eq!(input, &[0xff]);
    }
    assert_eq!(read_entry("assets/plugin.json", &data[..]).unwrap(), data);
}

/// Whether `meta`, read without following links, is a link: a symbolic link,
/// and on Windows any reparse point, a junction for one.
pub(super) fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        meta.file_type().is_symlink() || meta.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// The error for a link at `path`.
pub(super) fn linked(path: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{path} is a link; a plugin with a link cannot be verified"),
    )
}

type Entry = (String, PathBuf, u8);

fn collect(dir: &Path, prefix: &str, out: &mut Vec<Entry>) -> io::Result<()> {
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| not_utf8("file name"))?;
        let top = prefix.is_empty();
        let relative = if top {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        // An entry's own metadata: a link is a link and is never followed.
        let meta = item.metadata()?;
        if is_link(&meta) {
            return Err(linked(&format!("{relative:?}")));
        }
        let kind = meta.file_type();
        if kind.is_file() && (LITTER.contains(&name.as_str()) || (top && name == ".disabled")) {
            continue;
        }
        if top && name == ".git" && kind.is_dir() {
            // Only the commit `HEAD` names: git's own bookkeeping changes on
            // every fetch, and nothing runs git in a plugin folder. Nothing in
            // the folder is a link, so reading `HEAD` and its branch stays inside.
            refuse_links(&item.path(), ".git")?;
            out.push((".git/HEAD".into(), item.path(), b'H'));
            continue;
        }
        let tag = if kind.is_dir() {
            b'D'
        } else if kind.is_file() {
            b'F'
        } else {
            b'O'
        };
        if tag == b'D' {
            collect(&item.path(), &relative, out)?;
        }
        out.push((relative, item.path(), tag));
    }
    Ok(())
}

/// An error naming the first link under `dir`, called `prefix` in messages.
fn refuse_links(dir: &Path, prefix: &str) -> io::Result<()> {
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let relative = format!("{prefix}/{}", item.file_name().to_string_lossy());
        let meta = item.metadata()?;
        if is_link(&meta) {
            return Err(linked(&format!("{relative:?}")));
        }
        if meta.is_dir() {
            refuse_links(&item.path(), &relative)?;
        }
    }
    Ok(())
}

/// The commit `HEAD` names, read without running git: the `HEAD` text itself
/// when it names no readable branch under `refs/`, and empty without `HEAD`.
pub(super) fn head_commit(git_dir: &Path) -> String {
    let head = std::fs::read_to_string(git_dir.join("HEAD")).unwrap_or_default();
    let head = head.trim();
    let Some(branch) = head.strip_prefix("ref: ").filter(|branch| {
        branch.starts_with("refs/")
            && Path::new(branch)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
    }) else {
        return head.to_string();
    };
    let packed = || {
        let refs = std::fs::read_to_string(git_dir.join("packed-refs")).ok()?;
        refs.lines()
            .find_map(|line| Some(line.strip_suffix(branch)?.strip_suffix(' ')?.to_string()))
    };
    std::fs::read_to_string(git_dir.join(branch))
        .ok()
        .map(|commit| commit.trim().to_string())
        .or_else(packed)
        .unwrap_or_else(|| head.to_string())
}

fn put(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

/// UTF-8 text without NUL bytes has CRLF turned into LF; other bytes stay raw.
fn normalise(bytes: Vec<u8>) -> Vec<u8> {
    if bytes.contains(&0) {
        return bytes;
    }
    match String::from_utf8(bytes) {
        Ok(text) => text.replace("\r\n", "\n").into_bytes(),
        Err(error) => error.into_bytes(),
    }
}

/// Whether `path` is a folder, read without following a link.
pub fn plain_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && !is_link(&meta))
}

/// Whether `path` is a regular file, read without following a link.
pub fn plain_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && !is_link(&meta))
}

/// Whether anything is at `path`, a link that leads nowhere included.
pub fn present(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Mark the plugin in `plugin_dir` disabled with a `.disabled` file. A plain
/// file already there is left as it is; a link there is replaced by a new,
/// empty file (the link, not what it leads to), and the plugin folder itself
/// must not be a link: nothing is written through one.
pub fn disable(plugin_dir: &Path) -> io::Result<()> {
    let folder = std::fs::symlink_metadata(plugin_dir)?;
    if !folder.is_dir() || is_link(&folder) {
        return Err(io::Error::other(format!(
            "{} is a link or not a folder",
            plugin_dir.display()
        )));
    }
    let marker = plugin_dir.join(".disabled");
    match std::fs::symlink_metadata(&marker) {
        Ok(found) if found.is_dir() => {
            return Err(io::Error::other(format!(
                "{} is a folder",
                marker.display()
            )))
        }
        // Already disabled: removing it first could leave the plugin enabled
        // if the create below failed.
        Ok(found) if !is_link(&found) => return Ok(()),
        Ok(_) => std::fs::remove_file(&marker)?,
        // Nothing there, or nothing readable: the create below reports it.
        Err(_) => {}
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
        .map(drop)
}

/// Match the plugin security scanner's inclusive per-file limit.
const MAX_METADATA_BYTES: u64 = 1024 * 1024;

/// Accept up to 1 MiB of regular plugin metadata without following a leaf
/// link or waiting for a pipe writer.
pub fn read_text(path: &Path) -> io::Result<String> {
    check_metadata(path, &std::fs::symlink_metadata(path)?)?;
    read_bounded(open_metadata(path)?)
}

fn check_metadata(path: &Path, meta: &std::fs::Metadata) -> io::Result<()> {
    if is_link(meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is a link and is not read", path.display()),
        ));
    }
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a regular file", path.display()),
        ));
    }
    Ok(())
}

fn read_bounded(source: impl io::Read) -> io::Result<String> {
    // Count the bytes actually read. A file can grow after either check.
    let text = io::read_to_string(source.take(MAX_METADATA_BYTES + 1))?;
    if text.len() as u64 > MAX_METADATA_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "plugin metadata exceeds 1 MiB",
        ));
    }
    Ok(text)
}

fn open_metadata(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A link or pipe can replace the file after the metadata check.
        let mut flags = libc::O_NONBLOCK;
        flags |= libc::O_NOFOLLOW;
        options.custom_flags(flags);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.read(true).open(path)?;
    check_metadata(path, &file.metadata()?)?;
    Ok(file)
}

fn not_utf8(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{what} is not UTF-8"))
}

#[test]
fn metadata_limit_counts_bytes_and_rejects_the_first_extra_byte() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("plugin.yaml");
    let mut text = "é".repeat(512 * 1024);
    std::fs::write(&path, &text).unwrap();
    assert_eq!(read_text(&path).unwrap().len(), text.len());
    text.push('x');
    std::fs::write(&path, text).unwrap();
    assert!(matches!(read_text(&path), Err(e) if e.kind() == io::ErrorKind::InvalidData));
}

#[test]
fn metadata_stops_after_one_overflow_byte() {
    let bytes = vec![b'x'; 1024 * 1024 + 2];
    let mut source = bytes.as_slice();
    assert_eq!(
        read_bounded(&mut source).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(source, b"x");
}

#[cfg(unix)]
#[test]
fn metadata_open_rechecks_the_device_before_reading() {
    let err = open_metadata(Path::new("/dev/null")).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

#[cfg(unix)]
#[test]
fn metadata_open_does_not_wait_for_a_replacement_pipe_writer() {
    use std::os::unix::fs::OpenOptionsExt;

    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("plugin.yaml");
    std::fs::write(&path, "name: sample").unwrap();
    assert!(plain_file(&path));
    std::fs::remove_file(&path).unwrap();
    assert!(std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap()
        .success());

    let (tx, rx) = std::sync::mpsc::channel();
    let pipe = path.clone();
    let reader = std::thread::spawn(move || tx.send(open_metadata(&pipe)));
    let result = rx.recv_timeout(std::time::Duration::from_secs(5));
    // Release a blocked reader if the nonblocking flag regresses.
    let _writer = std::fs::File::options()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path);
    let err = result
        .expect("metadata open waited for a writer")
        .unwrap_err();
    reader.join().unwrap().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

#[cfg(any(unix, windows))]
#[test]
fn metadata_open_rejects_a_link_even_after_the_initial_file_check() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("plugin.yaml");
    let original = home.path().join("original.yaml");
    std::fs::write(&path, "name: sample").unwrap();
    assert!(plain_file(&path));
    std::fs::rename(&path, &original).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(original, &path).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(original, &path).unwrap();

    let err = open_metadata(&path).unwrap_err();
    #[cfg(windows)]
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    #[cfg(unix)]
    assert!(matches!(
        err.raw_os_error(),
        Some(libc::ELOOP | libc::EMLINK)
    ));
}
