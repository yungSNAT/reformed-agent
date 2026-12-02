//! Profile home discovery and fail-closed matching for unreadable `profiles/` directories.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::path_guard::{
    abs_for, is_nt_namespace_or_remote_unc, normalize_path_lexical, push_unique,
    resolve_path_chain_budgeted_with, resolve_path_chain_for, ChainFs, RealChainFs,
};
use super::{
    deny_key, fold, home_path, matches_any_base, ReadSafetyGuard, CREDENTIAL_DIRS, CREDENTIAL_FILES,
};

pub(super) struct ResolveBudget<'a> {
    pub hops_left: &'a mut usize,
    pub link_cache: &'a mut HashMap<PathBuf, PathBuf>,
    pub fs: &'a mut dyn ChainFs,
}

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
        hops_left: &mut usize,
        link_cache: &mut HashMap<PathBuf, PathBuf>,
    ) -> (bool, Vec<String>, bool) {
        let mut fs = RealChainFs;
        let mut budget = ResolveBudget {
            hops_left,
            link_cache,
            fs: &mut fs,
        };
        self.matches_unreadable_profile_with(candidates, traversed_symlinks, &mut budget)
    }

    pub(super) fn matches_unreadable_profile_with(
        &self,
        candidates: &[PathBuf],
        traversed_symlinks: &[PathBuf],
        budget: &mut ResolveBudget<'_>,
    ) -> (bool, Vec<String>, bool) {
        if self.unreadable_profile_roots.is_empty() {
            return (false, Vec::new(), false);
        }
        if candidates.iter().any(|candidate| {
            let key = deny_key(candidate, self.windows, self.fold_case);
            is_under_unreadable_profile_root(&key, &self.unreadable_profile_roots, self.windows)
                || matches_any_credential_store_path(&key, self.windows)
        }) {
            return (true, Vec::new(), false);
        }
        let (bases, hit_limit) =
            self.collect_unreadable_profile_bases_with(traversed_symlinks, budget);
        if hit_limit {
            return (false, Vec::new(), true);
        }
        let matched = !bases.is_empty()
            && candidates.iter().any(|candidate| {
                matches_any_base(
                    &deny_key(candidate, self.windows, self.fold_case),
                    &bases,
                    self.windows,
                )
            });
        (matched, bases, false)
    }

    fn collect_unreadable_profile_bases_with(
        &self,
        traversed_symlinks: &[PathBuf],
        budget: &mut ResolveBudget<'_>,
    ) -> (Vec<String>, bool) {
        if self.unreadable_profile_roots.is_empty() || traversed_symlinks.is_empty() {
            return (Vec::new(), false);
        }
        let sep = if self.windows { '\\' } else { '/' };
        let (mut bases, mut seen, mut seen_pushes) = (Vec::new(), HashSet::new(), HashSet::new());
        for link in traversed_symlinks {
            if !seen.insert(link) {
                continue;
            }
            let key = deny_key(link, self.windows, self.fold_case);
            let Some(rest) =
                unreadable_profile_rel(&key, &self.unreadable_profile_roots, self.windows)
            else {
                continue;
            };
            let (chain, _, hit_limit) = resolve_path_chain_budgeted_with(
                link,
                self.windows,
                budget.hops_left,
                budget.link_cache,
                budget.fs,
            );
            if hit_limit {
                return (Vec::new(), true);
            }
            if chain_has_unsafe_target(&chain, false, self.windows) {
                continue;
            }
            let target = chain
                .last()
                .expect("resolve_path_chain_budgeted_with returns at least one path");
            let prefix_key = rest.split_once(sep).map(|(_, rel)| rel.to_string());
            if seen_pushes.insert((prefix_key, target.to_path_buf()))
                && self.push_profile_link_bases_with(rest, target, &mut bases, budget)
            {
                return (Vec::new(), true);
            }
        }
        (bases, false)
    }

    fn push_profile_link_bases_with(
        &self,
        rest: &str,
        target: &Path,
        bases: &mut Vec<String>,
        budget: &mut ResolveBudget<'_>,
    ) -> bool {
        let sep = if self.windows { '\\' } else { '/' };
        let prefix = if let Some((_, rel)) = rest.split_once(sep) {
            if matches_credential_rel(rel, sep) {
                bases.push(deny_key(target, self.windows, self.fold_case));
                return false;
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
            let candidate = home_path(target, rel);
            let (chain, _, hit_limit) = resolve_path_chain_budgeted_with(
                &candidate,
                self.windows,
                budget.hops_left,
                budget.link_cache,
                budget.fs,
            );
            if hit_limit {
                return true;
            }
            let resolved = chain.last().unwrap_or(&candidate);
            bases.push(deny_key(resolved, self.windows, self.fold_case));
        }
        false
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

fn slash_pattern_len(pat: &str) -> usize {
    pat.bytes().filter(|&b| b == b'/').count() + 1
}

/// Check whether `key` (already normalized and case-folded per `ReadSafetyGuard`)
/// names a Hermes credential file (as trailing path component(s)) or falls under
/// a Hermes credential directory (as a segment sequence at or above the path).
pub(super) fn matches_any_credential_store_path(key: &str, windows: bool) -> bool {
    let segments: Vec<&str> = key
        .split(|c| c == '/' || (windows && c == '\\'))
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        return false;
    }
    if CREDENTIAL_FILES.iter().any(|entry| {
        let n = slash_pattern_len(entry);
        segments.len() >= n
            && segments[segments.len() - n..]
                .iter()
                .copied()
                .eq(entry.split('/'))
    }) {
        return true;
    }
    CREDENTIAL_DIRS.iter().any(|entry| {
        let n = slash_pattern_len(entry);
        segments
            .windows(n)
            .any(|window| window.iter().copied().eq(entry.split('/')))
    })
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

fn is_profiles_dir_name(name: &str, fold_case: bool) -> bool {
    if fold_case {
        fold(name) == "profiles"
    } else {
        name == "profiles"
    }
}

pub(super) fn split_parent_and_name(path: &Path, windows: bool) -> Option<(PathBuf, String)> {
    let text = path.to_string_lossy();
    if !windows || !text.contains('\\') {
        let parent = path.parent()?.to_path_buf();
        let name = path.file_name()?.to_string_lossy().into_owned();
        return Some((parent, name));
    }
    let trimmed = text.trim_end_matches(['\\', '/']);
    let (parent, name) = trimmed.rsplit_once(['\\', '/'])?;
    let parent = if parent.ends_with(':') {
        format!("{parent}\\")
    } else if parent.is_empty() {
        "\\".to_string()
    } else {
        parent.to_string()
    };
    Some((PathBuf::from(parent), name.to_string()))
}

fn join_child(base: &Path, child: &str, windows: bool) -> PathBuf {
    let text = base.to_string_lossy();
    if windows && text.contains('\\') {
        let trimmed = text.trim_end_matches(['\\', '/']);
        PathBuf::from(format!("{trimmed}\\{child}"))
    } else {
        base.join(child)
    }
}

fn discover_install_root(
    spelt: &Path,
    windows: bool,
    fold_case: bool,
    fs: &mut dyn InstallFs,
) -> PathBuf {
    let Some((parent, _)) = split_parent_and_name(spelt, windows) else {
        return spelt.to_path_buf();
    };
    if let Some((grandparent, parent_name)) = split_parent_and_name(&parent, windows) {
        if is_profiles_dir_name(&parent_name, fold_case) {
            return grandparent;
        }
    }
    let (parent_chain, _) = fs.resolve_chain(&parent, windows);
    for hop in &parent_chain {
        if is_nt_namespace_or_remote_unc(&hop.to_string_lossy(), windows) {
            break;
        }
        if let Some((root, name)) = split_parent_and_name(hop, windows) {
            if is_profiles_dir_name(&name, fold_case) {
                return root;
            }
        }
    }
    spelt.to_path_buf()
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
    let profiles_dir = join_child(root, "profiles", windows);
    let resolved_profiles_dir = join_child(resolved_root, "profiles", windows);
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
    let spelt = normalize_path_lexical(&abs_for(hermes_home, windows));
    let root = discover_install_root(&spelt, windows, fold_case, fs);
    let (root_chain, _) = fs.resolve_chain(&root, windows);
    let resolved_root = root_chain.last().cloned().unwrap_or_else(|| root.clone());
    let (home_chain, _) = fs.resolve_chain(hermes_home, windows);
    let resolved_home = home_chain
        .last()
        .cloned()
        .unwrap_or_else(|| hermes_home.to_path_buf());
    push_unique(&mut homes, resolved_home);
    push_unique(&mut homes, resolved_root.clone());
    let unreadable_roots = scan_profiles_dir(&root, &resolved_root, windows, fs, &mut homes);
    (homes, unreadable_roots)
}
