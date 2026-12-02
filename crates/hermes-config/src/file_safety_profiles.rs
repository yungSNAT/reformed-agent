//! Profile home discovery and fail-closed handling for incomplete `profiles/` enumeration.

use std::path::{Path, PathBuf};

use super::fold;
use super::path_guard::{
    abs_for, is_nt_namespace_or_remote_unc, normalize_path_lexical, push_unique,
    resolve_path_chain_budgeted_with, ChainBudget, RealChainFs,
};

pub(super) const MAX_GUARD_HOPS: usize = 256;
pub(super) const MAX_GUARD_PROBES: usize = 2048;
pub(super) const MAX_PROFILE_ENTRIES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProfileEntryKind {
    Dir,
    LinkOrReparse,
    Other,
}

pub(super) type ProfileDirEntry = std::io::Result<(PathBuf, std::io::Result<ProfileEntryKind>)>;

pub(super) trait InstallFs {
    fn resolve_chain_budgeted(
        &mut self,
        path: &Path,
        windows: bool,
        budget: &mut ChainBudget,
    ) -> (Vec<PathBuf>, bool);
    fn read_dir(&mut self, dir: &Path) -> std::io::Result<Vec<ProfileDirEntry>>;
    fn is_dir(&mut self, path: &Path) -> std::io::Result<bool>;
}

pub(super) struct RealInstallFs;

impl InstallFs for RealInstallFs {
    fn resolve_chain_budgeted(
        &mut self,
        path: &Path,
        windows: bool,
        budget: &mut ChainBudget,
    ) -> (Vec<PathBuf>, bool) {
        resolve_path_chain_budgeted_with(path, windows, budget, &mut RealChainFs)
    }

    fn read_dir(&mut self, dir: &Path) -> std::io::Result<Vec<ProfileDirEntry>> {
        let entries = std::fs::read_dir(dir)?;
        Ok(entries
            .map(|res| {
                res.map(|entry| {
                    let kind = entry.file_type().map(|ft| {
                        if ft.is_dir() {
                            ProfileEntryKind::Dir
                        } else if ft.is_symlink() || (cfg!(windows) && !ft.is_file()) {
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

fn incomplete_profiles_message(detail: &str) -> String {
    format!(
        "Access denied: failed to enumerate Hermes profiles directory ({detail}); profile discovery is incomplete."
    )
}

fn is_missing_or_not_dir(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

fn chain_has_unsafe_target(chain: &[PathBuf], windows: bool) -> bool {
    chain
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
    budget: &mut ChainBudget,
    fs: &mut dyn InstallFs,
) -> (PathBuf, bool) {
    let Some((parent, _)) = split_parent_and_name(spelt, windows) else {
        return (spelt.to_path_buf(), false);
    };
    if let Some((grandparent, parent_name)) = split_parent_and_name(&parent, windows) {
        if is_profiles_dir_name(&parent_name, fold_case) {
            return (grandparent, false);
        }
    }
    let (parent_chain, hit_limit) = fs.resolve_chain_budgeted(&parent, windows, budget);
    if hit_limit {
        return (spelt.to_path_buf(), true);
    }
    for hop in &parent_chain {
        if is_nt_namespace_or_remote_unc(&hop.to_string_lossy(), windows) {
            break;
        }
        if let Some((root, name)) = split_parent_and_name(hop, windows) {
            if is_profiles_dir_name(&name, fold_case) {
                return (root, false);
            }
        }
    }
    (spelt.to_path_buf(), false)
}

fn inspect_profile_entry(
    entry: ProfileDirEntry,
    windows: bool,
    budget: &mut ChainBudget,
    fs: &mut dyn InstallFs,
    homes: &mut Vec<PathBuf>,
) -> Option<String> {
    let Ok((entry_path, kind_res)) = entry else {
        return Some(incomplete_profiles_message("read_dir entry failed"));
    };
    let kind = match kind_res {
        Ok(kind) => kind,
        Err(err) if is_missing_or_not_dir(&err) => return None,
        Err(err) => {
            return Some(incomplete_profiles_message(&format!(
                "file_type failed: {}",
                err.kind()
            )));
        }
    };
    if kind == ProfileEntryKind::Other {
        return None;
    }
    let (entry_chain, hit_limit) = fs.resolve_chain_budgeted(&entry_path, windows, budget);
    if hit_limit {
        return Some(incomplete_profiles_message(
            "entry resolution budget exceeded",
        ));
    }
    if chain_has_unsafe_target(&entry_chain, windows) {
        return None;
    }
    if !budget.take_probe() {
        return Some(incomplete_profiles_message("profile probe budget exceeded"));
    }
    let target = entry_chain.last().unwrap_or(&entry_path);
    match fs.is_dir(target) {
        Ok(true) => {
            push_unique(homes, target.to_path_buf());
            None
        }
        Ok(false) => None,
        Err(err) if is_missing_or_not_dir(&err) => None,
        Err(err) => Some(incomplete_profiles_message(&format!(
            "is_dir failed: {}",
            err.kind()
        ))),
    }
}

fn scan_profiles_dir(
    root: &Path,
    windows: bool,
    budget: &mut ChainBudget,
    fs: &mut dyn InstallFs,
    homes: &mut Vec<PathBuf>,
) -> Option<String> {
    let profiles_dir = join_child(root, "profiles", windows);
    let (profiles_chain, hit_limit) = fs.resolve_chain_budgeted(&profiles_dir, windows, budget);
    if hit_limit {
        return Some(incomplete_profiles_message(
            "profiles directory resolution budget exceeded",
        ));
    }
    if chain_has_unsafe_target(&profiles_chain, windows) {
        return None;
    }
    if !budget.take_probe() {
        return Some(incomplete_profiles_message(
            "probe budget exceeded before reading profiles",
        ));
    }
    let resolved_profiles = profiles_chain.last().unwrap_or(&profiles_dir);
    let entries = match fs.read_dir(resolved_profiles) {
        Ok(entries) => entries,
        Err(err) if is_missing_or_not_dir(&err) => return None,
        Err(err) => {
            return Some(incomplete_profiles_message(&format!(
                "read_dir failed: {}",
                err.kind()
            )));
        }
    };
    for (idx, entry) in entries.into_iter().enumerate() {
        if idx >= MAX_PROFILE_ENTRIES {
            return Some(incomplete_profiles_message("profile entry cap exceeded"));
        }
        if let Some(err) = inspect_profile_entry(entry, windows, budget, fs, homes) {
            return Some(err);
        }
    }
    None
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
    budget: &mut ChainBudget,
    fs: &mut dyn InstallFs,
) -> (Vec<PathBuf>, Option<String>) {
    let mut homes = Vec::new();
    if is_nt_namespace_or_remote_unc(&hermes_home.to_string_lossy(), windows) {
        push_unique(&mut homes, hermes_home.to_path_buf());
        return (homes, None);
    }
    let spelt = normalize_path_lexical(&abs_for(hermes_home, windows));
    let (root, parent_hit_limit) = discover_install_root(&spelt, windows, fold_case, budget, fs);
    if parent_hit_limit {
        return (
            homes,
            Some(incomplete_profiles_message(
                "install root resolution budget exceeded",
            )),
        );
    }
    let (root_chain, root_hit_limit) = fs.resolve_chain_budgeted(&root, windows, budget);
    let (home_chain, home_hit_limit) = fs.resolve_chain_budgeted(hermes_home, windows, budget);
    let resolved_root = root_chain.last().cloned().unwrap_or_else(|| root.clone());
    let resolved_home = home_chain
        .last()
        .cloned()
        .unwrap_or_else(|| hermes_home.to_path_buf());
    push_unique(&mut homes, resolved_home);
    push_unique(&mut homes, resolved_root);
    if root_hit_limit || home_hit_limit {
        return (
            homes,
            Some(incomplete_profiles_message(
                "home resolution budget exceeded",
            )),
        );
    }
    let incomplete = scan_profiles_dir(&root, windows, budget, fs, &mut homes);
    (homes, incomplete)
}
