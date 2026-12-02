//! Profile home discovery and fail-closed matching for unreadable `profiles/` directories.

use std::path::{Path, PathBuf};

use super::path_guard::{
    is_nt_namespace_or_remote_unc, normalize_path_lexical, push_unique, resolve_for,
    resolve_path_chain_for,
};
use super::{
    deny_key, fold, home_path, matches_any_base, ReadSafetyGuard, CREDENTIAL_DIRS, CREDENTIAL_FILES,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProfileEntryKind {
    Dir,
    LinkOrReparse,
    Other,
}

pub(super) type ProfileDirEntry = std::io::Result<(PathBuf, std::io::Result<ProfileEntryKind>)>;

pub(super) trait InstallFs {
    fn resolve_chain(&mut self, path: &Path, windows: bool) -> (Vec<PathBuf>, bool);
    fn read_dir(&mut self, dir: &Path) -> std::io::Result<Vec<ProfileDirEntry>>;
    fn is_dir(&mut self, path: &Path) -> std::io::Result<bool>;
}

pub(super) struct RealInstallFs;

#[cfg(windows)]
fn is_link_or_reparse(ft: std::fs::FileType) -> bool {
    !ft.is_file()
}

#[cfg(not(windows))]
fn is_link_or_reparse(ft: std::fs::FileType) -> bool {
    ft.is_symlink()
}

impl InstallFs for RealInstallFs {
    fn resolve_chain(&mut self, path: &Path, windows: bool) -> (Vec<PathBuf>, bool) {
        resolve_path_chain_for(path, windows)
    }

    fn read_dir(&mut self, dir: &Path) -> std::io::Result<Vec<ProfileDirEntry>> {
        let entries = std::fs::read_dir(dir)?;
        Ok(entries
            .map(|res| {
                res.map(|entry| {
                    let kind = entry.file_type().map(|ft| {
                        if ft.is_dir() {
                            ProfileEntryKind::Dir
                        } else if is_link_or_reparse(ft) {
                            ProfileEntryKind::LinkOrReparse
                        } else {
                            ProfileEntryKind::Other
                        }
                    });
                    (entry.path(), kind)
                })
            })
            .collect())
    }

    fn is_dir(&mut self, path: &Path) -> std::io::Result<bool> {
        std::fs::metadata(path).map(|m| m.is_dir())
    }
}

impl ReadSafetyGuard {
    pub(super) fn matches_unreadable_profile(
        &self,
        candidates: &[PathBuf],
        traversed_symlinks: &[PathBuf],
    ) -> (bool, Vec<String>) {
        if self.unreadable_profile_roots.is_empty() {
            return (false, Vec::new());
        }
        if candidates.iter().any(|candidate| {
            let key = deny_key(candidate, self.windows, self.fold_case);
            is_under_unreadable_profile_root(&key, &self.unreadable_profile_roots, self.windows)
        }) {
            return (true, Vec::new());
        }
        let bases = self.collect_unreadable_profile_bases(traversed_symlinks);
        let matched = !bases.is_empty()
            && candidates.iter().any(|candidate| {
                matches_any_base(
                    &deny_key(candidate, self.windows, self.fold_case),
                    &bases,
                    self.windows,
                )
            });
        (matched, bases)
    }

    fn collect_unreadable_profile_bases(&self, traversed_symlinks: &[PathBuf]) -> Vec<String> {
        if self.unreadable_profile_roots.is_empty() || traversed_symlinks.is_empty() {
            return Vec::new();
        }
        let mut bases = Vec::new();
        for link in traversed_symlinks {
            let key = deny_key(link, self.windows, self.fold_case);
            let Some(rest) =
                unreadable_profile_rel(&key, &self.unreadable_profile_roots, self.windows)
            else {
                continue;
            };
            let (chain, hit_limit) = resolve_path_chain_for(link, self.windows);
            if chain_has_unsafe_target(&chain, hit_limit, self.windows) {
                continue;
            }
            let target = chain
                .last()
                .expect("resolve_path_chain_for returns at least one path");
            self.push_profile_link_bases(rest, target, &mut bases);
        }
        bases
    }

    fn push_profile_link_bases(&self, rest: &str, target: &Path, bases: &mut Vec<String>) {
        let sep = if self.windows { '\\' } else { '/' };
        let prefix = if let Some((_, rel)) = rest.split_once(sep) {
            if matches_credential_rel(rel, sep) {
                bases.push(deny_key(target, self.windows, self.fold_case));
                return;
            }
            Some(rel)
        } else {
            None
        };
        for name in CREDENTIAL_DIRS.iter().chain(CREDENTIAL_FILES.iter()) {
            let Some(rel) = (match prefix {
                None => Some(*name),
                Some(prefix) => credential_suffix(name, prefix, sep),
            }) else {
                continue;
            };
            let resolved = resolve_for(&home_path(target, rel), self.windows);
            bases.push(deny_key(&resolved, self.windows, self.fold_case));
        }
    }
}

fn unreadable_profile_rel<'a>(
    key: &'a str,
    unreadable_roots: &[String],
    windows: bool,
) -> Option<&'a str> {
    let sep = if windows { '\\' } else { '/' };
    unreadable_roots.iter().find_map(|root| {
        key.strip_prefix(root.as_str())
            .and_then(|rest| rest.strip_prefix(sep))
            .filter(|rest| !rest.is_empty())
    })
}

fn strip_rel_prefix<'a>(path: &'a str, base_slash: &str, sep: char) -> Option<&'a str> {
    let mut rem = path;
    for (idx, part) in base_slash.split('/').enumerate() {
        if idx > 0 {
            rem = rem.strip_prefix(sep)?;
        }
        rem = rem.strip_prefix(part)?;
    }
    Some(rem)
}

fn matches_credential_rel(cred_rel: &str, sep: char) -> bool {
    CREDENTIAL_DIRS
        .iter()
        .chain(CREDENTIAL_FILES.iter())
        .any(|base| {
            strip_rel_prefix(cred_rel, base, sep)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(sep))
        })
}

fn credential_suffix<'a>(name: &'a str, prefix: &str, sep: char) -> Option<&'a str> {
    let mut rem = name;
    for part in prefix.split(sep) {
        rem = rem.strip_prefix(part)?.strip_prefix('/')?;
    }
    Some(rem)
}

pub(super) fn is_under_unreadable_profile_root(
    target: &str,
    unreadable_roots: &[String],
    windows: bool,
) -> bool {
    let sep = if windows { '\\' } else { '/' };
    unreadable_profile_rel(target, unreadable_roots, windows)
        .and_then(|rest| rest.split_once(sep))
        .is_some_and(|(profile, cred_rel)| {
            !profile.is_empty() && matches_credential_rel(cred_rel, sep)
        })
}

fn chain_has_unsafe_target(chain: &[PathBuf], hit_hop_limit: bool, windows: bool) -> bool {
    hit_hop_limit
        || chain
            .iter()
            .any(|hop| is_nt_namespace_or_remote_unc(&hop.to_string_lossy(), windows))
}

fn install_root_for(spelt: &Path, fold_case: bool) -> &Path {
    match spelt.parent() {
        Some(parent)
            if parent.file_name().is_some_and(|name| {
                let name = name.to_string_lossy();
                if fold_case {
                    fold(&name) == "profiles"
                } else {
                    name == "profiles"
                }
            }) =>
        {
            parent.parent().unwrap_or(parent)
        }
        _ => spelt,
    }
}

fn record_unreadable_profiles(
    unreadable_roots: &mut Vec<PathBuf>,
    profiles_dir: &Path,
    resolved_profiles_dir: &Path,
    profiles_chain: &[PathBuf],
) {
    push_unique(unreadable_roots, profiles_dir.to_path_buf());
    push_unique(unreadable_roots, resolved_profiles_dir.to_path_buf());
    for hop in profiles_chain {
        push_unique(unreadable_roots, hop.clone());
    }
}

fn inspect_profile_entry(
    entry: ProfileDirEntry,
    windows: bool,
    fs: &mut dyn InstallFs,
    homes: &mut Vec<PathBuf>,
) -> bool {
    let Ok((entry_path, kind_res)) = entry else {
        return false;
    };
    let Ok(kind) = kind_res else {
        return false;
    };
    if kind == ProfileEntryKind::Other {
        return true;
    }
    let (entry_chain, entry_hit_limit) = fs.resolve_chain(&entry_path, windows);
    if chain_has_unsafe_target(&entry_chain, entry_hit_limit, windows) {
        return true;
    }
    let target = entry_chain.last().unwrap_or(&entry_path);
    match fs.is_dir(target) {
        Ok(true) => {
            push_unique(homes, target.to_path_buf());
            true
        }
        Ok(false) => true,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            true
        }
        Err(_) => false,
    }
}

fn scan_profiles_dir(
    root: &Path,
    resolved_root: &Path,
    windows: bool,
    fs: &mut dyn InstallFs,
    homes: &mut Vec<PathBuf>,
) -> Vec<PathBuf> {
    let profiles_dir = root.join("profiles");
    let resolved_profiles_dir = resolved_root.join("profiles");
    let mut unreadable_roots = Vec::new();
    let (profiles_chain, profiles_hit_limit) = fs.resolve_chain(&profiles_dir, windows);
    if chain_has_unsafe_target(&profiles_chain, profiles_hit_limit, windows) {
        if profiles_hit_limit {
            push_unique(&mut unreadable_roots, profiles_dir);
            push_unique(&mut unreadable_roots, resolved_profiles_dir);
        }
        return unreadable_roots;
    }
    let resolved_profiles = profiles_chain.last().unwrap_or(&profiles_dir);
    let entries = match fs.read_dir(resolved_profiles) {
        Ok(entries) => entries,
        Err(err) => {
            if !matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) {
                record_unreadable_profiles(
                    &mut unreadable_roots,
                    &profiles_dir,
                    &resolved_profiles_dir,
                    &profiles_chain,
                );
            }
            return unreadable_roots;
        }
    };
    for entry in entries {
        if !inspect_profile_entry(entry, windows, fs, homes) {
            record_unreadable_profiles(
                &mut unreadable_roots,
                &profiles_dir,
                &resolved_profiles_dir,
                &profiles_chain,
            );
        }
    }
    unreadable_roots
}

/// The active home, the install root and every profile home under it: a profile's
/// credentials are as private as the root's (`--profile` and the gateway set
/// `HERMES_HOME` to either). The root is the grandparent of a home inside `profiles`,
/// read from the path as given, made absolute and with `.` and `..` folded away
/// without following links (so `profiles/work/../other` still shows `profiles`, and a
/// profile folder that links elsewhere still finds it); each home is resolved afterwards.
pub(super) fn install_homes_with(
    hermes_home: &Path,
    windows: bool,
    fold_case: bool,
    fs: &mut dyn InstallFs,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut homes = Vec::new();
    if is_nt_namespace_or_remote_unc(&hermes_home.to_string_lossy(), windows) {
        push_unique(&mut homes, hermes_home.to_path_buf());
        return (homes, Vec::new());
    }
    let spelt = normalize_path_lexical(
        &std::path::absolute(hermes_home).unwrap_or_else(|_| hermes_home.to_path_buf()),
    );
    let root = install_root_for(&spelt, fold_case);
    let resolved_root = resolve_for(root, windows);
    push_unique(&mut homes, resolve_for(hermes_home, windows));
    push_unique(&mut homes, resolved_root.clone());
    let unreadable_roots = scan_profiles_dir(root, &resolved_root, windows, fs, &mut homes);
    (homes, unreadable_roots)
}
