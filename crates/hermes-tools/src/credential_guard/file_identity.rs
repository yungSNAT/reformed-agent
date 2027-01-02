// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Hard-link, mount-table and file-identity checks for [`super::CredentialGuard`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use hermes_config::paths::HOME_CREDENTIAL_FOLDERS;
use hermes_config::FileIdentity;

use super::path_rules::{WRITE_DENY_EXACT_ABSOLUTE, WRITE_DENY_HOME_EXACT};

#[cfg(test)]
thread_local! {
    pub(super) static SUBTREE_DIRS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    #[cfg(target_os = "linux")]
    pub(super) static TEST_LINUX_MOUNTINFO: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(target_os = "linux", test))]
fn parse_octal_escape(oct: &[u8]) -> Option<u8> {
    if !oct.iter().all(|b| (b'0'..=b'7').contains(b)) {
        return None;
    }
    let val =
        u16::from(oct[0] - b'0') * 64 + u16::from(oct[1] - b'0') * 8 + u16::from(oct[2] - b'0');
    u8::try_from(val).ok()
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn decode_mountinfo_path(raw: &str) -> PathBuf {
    let mut out = Vec::with_capacity(raw.len());
    let mut rest = raw.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        if b == b'\\' {
            if let Some((oct, after)) = tail.split_at_checked(3) {
                if let Some(decoded) = parse_octal_escape(oct) {
                    out.push(decoded);
                    rest = after;
                    continue;
                }
            }
        }
        out.push(b);
        rest = tail;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(out))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(&out).into_owned())
    }
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn parse_linux_mounts(mountinfo: &str) -> Option<Vec<PathBuf>> {
    let mut mounts: Vec<PathBuf> = mountinfo
        .lines()
        .filter_map(|line| line.split_whitespace().nth(4))
        .map(decode_mountinfo_path)
        .collect();
    if mounts.is_empty() {
        return None;
    }
    mounts.sort_by_key(|p| std::cmp::Reverse(p.as_os_str().len()));
    Some(mounts)
}

#[cfg(target_os = "linux")]
fn read_linux_mounts() -> Option<Vec<PathBuf>> {
    #[cfg(test)]
    if let Some(override_text) = TEST_LINUX_MOUNTINFO.with(|cell| cell.borrow().clone()) {
        return parse_linux_mounts(&override_text);
    }
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    parse_linux_mounts(&mountinfo)
}

#[cfg(any(windows, test))]
fn windows_disk_letter(path: &Path) -> Option<u8> {
    let bytes = path.as_os_str().as_encoded_bytes();
    let candidate = if let Some(rest) = bytes.strip_prefix(br"\\?\") {
        (rest.len() == 2 || rest.get(2) == Some(&b'\\')).then_some(rest)?
    } else {
        bytes
    };
    if candidate.len() >= 2 && candidate[0].is_ascii_alphabetic() && candidate[1] == b':' {
        Some(candidate[0].to_ascii_uppercase())
    } else {
        None
    }
}

#[cfg(any(windows, test))]
pub(super) fn windows_single_link_alias(
    target_path: &Path,
    store_dir: &Path,
    canon_store: &Path,
) -> bool {
    let Some(t_disk) = windows_disk_letter(target_path) else {
        return true;
    };
    windows_disk_letter(canon_store) != Some(t_disk)
        || windows_disk_letter(store_dir) != Some(t_disk)
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn macos_single_link_alias(target_path: &Path) -> bool {
    target_path.starts_with("/System/Volumes/")
        || target_path.starts_with("/Volumes/")
        || target_path.starts_with("/dev/")
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn linux_single_link_alias(
    target_path: &Path,
    canon_store: &Path,
    linux_mounts: Option<&[PathBuf]>,
) -> bool {
    if target_path.starts_with("/proc/") || target_path.starts_with("/dev/") {
        return true;
    }
    let Some(mounts) = linux_mounts else {
        return true;
    };
    let mp = |p: &Path| mounts.iter().find(|m| p.starts_with(m));
    if mp(target_path) != mp(canon_store) {
        return true;
    }
    mounts
        .iter()
        .any(|m| m != canon_store && m.starts_with(canon_store))
}

/// Whether `target_path` (the resolved path of a `links == 1` write) may name
/// a file inside `store_dir` under a spelling path checks did not see (such as
/// a UNC loopback share, cross-drive/subst prefix, macOS firmlink, Linux bind
/// mount, or a symlinked store root).
pub(super) fn may_have_single_link_alias(
    target_path: &Path,
    store_dir: &Path,
    #[cfg(target_os = "linux")] linux_mounts: Option<&[PathBuf]>,
) -> bool {
    let Ok(canon_store) = std::fs::canonicalize(store_dir) else {
        return true;
    };
    if target_path.starts_with(&canon_store) {
        return true;
    }
    #[cfg(windows)]
    {
        windows_single_link_alias(target_path, store_dir, &canon_store)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = canon_store;
        macos_single_link_alias(target_path)
    }
    #[cfg(target_os = "linux")]
    {
        linux_single_link_alias(target_path, &canon_store, linux_mounts)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = canon_store;
        true
    }
}

fn collect_protected_candidates(
    home: Option<&Path>,
    stores: Vec<(PathBuf, bool)>,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let exact_home_files = home.into_iter().flat_map(|home| {
        WRITE_DENY_HOME_EXACT
            .iter()
            .map(move |name| home.join(name))
    });
    let exact_system_files = WRITE_DENY_EXACT_ABSOLUTE.iter().map(PathBuf::from);
    let mut exact_files: Vec<PathBuf> = exact_home_files.chain(exact_system_files).collect();
    let mut pending: Vec<PathBuf> = home
        .into_iter()
        .flat_map(|home| {
            HOME_CREDENTIAL_FOLDERS
                .iter()
                .map(move |name| home.join(name))
        })
        .collect();
    for (candidate, is_exact_file) in stores {
        if is_exact_file {
            exact_files.push(candidate);
        } else {
            pending.push(candidate);
        }
    }
    (exact_files, pending)
}

fn scan_protected_dir(protected: &Path, target: &FileIdentity, pending: &mut Vec<PathBuf>) -> bool {
    #[cfg(test)]
    SUBTREE_DIRS_READ.with(|reads| reads.set(reads.get() + 1));
    // A folder's entries, links not followed; a file has none.
    for entry in std::fs::read_dir(protected).into_iter().flatten().flatten() {
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let entry_path = entry.path();
        if is_dir {
            pending.push(entry_path);
        } else if hermes_config::file_identity(&entry_path)
            .is_some_and(|entry_id| entry_id.same_file(target))
        {
            return true;
        }
    }
    false
}

fn should_skip_single_link_dir(
    path: &Path,
    protected: &Path,
    target: &FileIdentity,
    #[cfg(target_os = "linux")] linux_mounts: &mut Option<Option<Vec<PathBuf>>>,
) -> bool {
    if target.links >= 2 {
        return false;
    }
    #[cfg(target_os = "linux")]
    let mounts = linux_mounts
        .get_or_insert_with(read_linux_mounts)
        .as_deref();
    !may_have_single_link_alias(
        path,
        protected,
        #[cfg(target_os = "linux")]
        mounts,
    )
}

/// Whether `path` names, under another name, the same file as a protected
/// one: a credential store or token source, a file inside a store folder or
/// a protected home folder, or a home or system file the rule names. A hard
/// link made outside the file tools (the terminal's `ln`) gives such a file a
/// name the path rules cannot see, and a write through it changes the file in
/// place; so can another spelling of the same file (a Windows loopback share,
/// a bind mount). Tracks visited directory `(volume, file)` identities so
/// `auth/` overlap and bind-mount cycles cannot re-walk, and skips subtree
/// recursion on ordinary local `links == 1` writes without an alternate
/// spelling (whilst directory symlinks/junctions below protected roots remain
/// excluded by `entry.file_type().is_dir()`).
pub(super) fn is_hard_link_to_protected_file(
    path: &Path,
    home: Option<&Path>,
    stores: Vec<(PathBuf, bool)>,
) -> bool {
    let Some(target) = hermes_config::file_identity(path) else {
        return false;
    };
    let (exact_files, mut pending) = collect_protected_candidates(home, stores);
    if exact_files
        .iter()
        .any(|file| hermes_config::file_identity(file).is_some_and(|id| id.same_file(&target)))
    {
        return true;
    }
    #[cfg(target_os = "linux")]
    let mut linux_mounts: Option<Option<Vec<PathBuf>>> = None;
    let mut seen_dirs: HashSet<(u64, u64)> = HashSet::new();
    while let Some(protected) = pending.pop() {
        let Some(id) = hermes_config::file_identity(&protected) else {
            continue;
        };
        if id.same_file(&target) {
            return true;
        }
        if !protected.is_dir()
            || should_skip_single_link_dir(
                path,
                &protected,
                &target,
                #[cfg(target_os = "linux")]
                &mut linux_mounts,
            )
            || !seen_dirs.insert((id.volume, id.file))
        {
            continue;
        }
        if scan_protected_dir(&protected, &target, &mut pending) {
            return true;
        }
    }
    false
}
