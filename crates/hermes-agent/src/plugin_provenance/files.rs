//! The plugin fingerprint: SHA-256 over a plugin folder's entries.

use std::io;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

const FINGERPRINT_TAG: &[u8] = b"reformed-agent plugin fingerprint v1\0";
/// Files a file manager or the system leaves in any folder; they hold no code.
const LITTER: &[&str] = &[".DS_Store", "Thumbs.db", "desktop.ini"];

/// SHA-256 over a plugin folder's entries, independent of creation order,
/// platform path separators and text line endings. See the plugin docs for
/// the exact algorithm.
pub fn fingerprint(plugin_dir: &Path) -> io::Result<String> {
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
            b'F' => put(&mut hash, &normalise(std::fs::read(&path)?)),
            b'L' => put(&mut hash, link_target(&path, &relative)?.as_bytes()),
            b'H' => put(&mut hash, head_commit(&path).as_bytes()),
            _ => {}
        }
    }
    Ok(hex::encode(hash.finalize()))
}

type Entry = (String, PathBuf, u8);

fn collect(dir: &Path, prefix: &str, out: &mut Vec<Entry>) -> io::Result<()> {
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| not_utf8("file name"))?;
        // Directory entries report links as links: they are never followed.
        let kind = item.file_type()?;
        let top = prefix.is_empty();
        if kind.is_file() && (LITTER.contains(&name.as_str()) || (top && name == ".disabled")) {
            continue;
        }
        if top && name == ".git" && kind.is_dir() {
            // Only the commit `HEAD` names: git's own bookkeeping changes on
            // every fetch, and nothing runs git in a plugin folder.
            out.push((".git/HEAD".into(), item.path(), b'H'));
            continue;
        }
        let relative = if top {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let tag = if kind.is_symlink() {
            b'L'
        } else if kind.is_dir() {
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

/// A link's target, refused when it is absolute or leaves the plugin folder:
/// what it points at would not be fingerprinted.
fn link_target(path: &Path, relative: &str) -> io::Result<String> {
    let target = std::fs::read_link(path)?;
    let target = target.to_str().ok_or_else(|| not_utf8("link target"))?;
    let mut depth = relative.matches('/').count();
    for part in Path::new(target).components() {
        depth = match part {
            Component::Normal(_) => depth + 1,
            Component::CurDir => depth,
            Component::ParentDir if depth > 0 => depth - 1,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("link {relative} points outside the plugin"),
                ))
            }
        };
    }
    Ok(separators(target))
}

#[cfg(windows)]
fn separators(target: &str) -> String {
    target.replace('\\', "/")
}

#[cfg(not(windows))]
fn separators(target: &str) -> String {
    target.to_string()
}

fn not_utf8(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{what} is not UTF-8"))
}
