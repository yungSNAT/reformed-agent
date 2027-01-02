// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Protected credential store discovery and precomputed [`ProtectedPaths`].

use std::path::{Path, PathBuf};

use hermes_config::paths::{
    AUTH_STORE_FILES, HOME_CREDENTIAL_FOLDERS, HOME_TOKEN_FOLDERS, HOME_TOKEN_SOURCES,
};

use super::path_rules::{
    account_homes, path_forms, root_forms, store_key, HERMES_HOME_TOKEN_SOURCES, HOME_GIT_CONFIGS,
    WRITE_DENY_HERMES_HOME_PREFIX, WRITE_DENY_HOME_EXACT,
};

#[derive(Clone, Copy)]
pub(super) enum StoreScope<'a> {
    All,
    AllowCronOutputUnder(&'a Path),
    ReadOnly,
}

/// `hermes_home` and every other profile home `--profile` can select: the
/// root home (the grandparent when `hermes_home` is itself a profile's
/// folder) and each folder in `<root>/profiles/` that a profile name selects.
/// As `--profile default` resolves it, any parent of a folder named
/// `profiles` counts as the root. The second value is `<root>/profiles/`
/// when it exists but cannot be listed in full, so a profile in it may be
/// missing from the list; the caller protects it whole.
pub(super) fn profile_homes(hermes_home: &Path) -> (Vec<PathBuf>, Option<PathBuf>) {
    let root = match hermes_home.parent() {
        Some(parent) if parent.file_name() == Some("profiles".as_ref()) => {
            parent.parent().unwrap_or(parent)
        }
        _ => hermes_home,
    };
    let folder = root.join("profiles");
    let mut homes = vec![hermes_home.to_path_buf()];
    if !homes.contains(&root.to_path_buf()) {
        homes.push(root.to_path_buf());
    }
    match std::fs::read_dir(&folder) {
        Ok(entries) => collect_profile_homes(
            homes,
            folder,
            entries.map(|entry| entry.map(|e| (e.file_name(), e.path()))),
        ),
        Err(_) => (homes, folder.is_dir().then_some(folder)),
    }
}

pub(super) fn collect_profile_homes(
    mut homes: Vec<PathBuf>,
    folder: PathBuf,
    entries: impl Iterator<Item = std::io::Result<(std::ffi::OsString, PathBuf)>>,
) -> (Vec<PathBuf>, Option<PathBuf>) {
    let mut listed = true;
    for entry in entries {
        let Ok((file_name, path)) = entry else {
            listed = false;
            continue;
        };
        let selectable = file_name
            .to_str()
            .is_some_and(|name| is_profile_name(&name.to_ascii_lowercase()));
        if selectable && path.is_dir() && !homes.contains(&path) {
            homes.push(path);
        }
    }
    (homes, (!listed).then_some(folder))
}

/// A name `--profile` accepts (upstream's `PROFILE_ID_RE`,
/// `^[a-z0-9][a-z0-9_-]{0,63}$`), after it folds the name to lower case.
pub(super) fn is_profile_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn collect_hermes_homes(
    home: Option<&Path>,
    hermes_home: Option<&Path>,
    scope: StoreScope<'_>,
) -> std::io::Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let (mut hermes_homes, unlisted) = hermes_home.map(profile_homes).unwrap_or_default();
    let mut unlisted_profiles: Vec<_> = unlisted.into_iter().collect();
    let discover_previous = match scope {
        StoreScope::ReadOnly => hermes_config::paths::protected_agent_homes,
        StoreScope::All | StoreScope::AllowCronOutputUnder(_) => {
            hermes_config::paths::protected_agent_write_deny_homes
        }
    };
    for previous in home.map(discover_previous).transpose()?.unwrap_or_default() {
        if !hermes_homes.contains(&previous) {
            let (profiles, unlisted) = profile_homes(&previous);
            hermes_homes.extend(profiles);
            unlisted_profiles.extend(unlisted);
        }
    }
    Ok((hermes_homes, unlisted_profiles))
}

fn profile_store_paths<'a>(
    hermes_homes: &'a [PathBuf],
    allowed_cron_keys: &'a [PathBuf],
    read_only: bool,
) -> impl Iterator<Item = PathBuf> + 'a {
    hermes_homes.iter().flat_map(move |hermes_home| {
        let skip_cron = !allowed_cron_keys.is_empty()
            && root_forms(hermes_home)
                .iter()
                .any(|form| allowed_cron_keys.contains(&store_key(form)));
        // Include known stores even when the directory cannot be listed.
        let auth = hermes_home.join("auth");
        WRITE_DENY_HERMES_HOME_PREFIX
            .iter()
            .filter(move |store| {
                !(skip_cron && **store == "cron")
                    && !(read_only && matches!(**store, "cron" | "webhooks.json"))
            })
            .map(move |store| hermes_home.join(store))
            .chain(
                std::fs::read_dir(&auth)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|entry| entry.path()),
            )
            .chain(AUTH_STORE_FILES.iter().map(move |name| auth.join(name)))
    })
}

fn token_source_paths<'a>(
    home: Option<&'a Path>,
    hermes_homes: &'a [PathBuf],
) -> impl Iterator<Item = PathBuf> + 'a {
    home.into_iter()
        .flat_map(|home| {
            HOME_TOKEN_SOURCES
                .iter()
                .chain(HOME_GIT_CONFIGS)
                .map(move |source| home.join(source))
        })
        .chain(hermes_homes.iter().flat_map(|hermes_home| {
            HERMES_HOME_TOKEN_SOURCES
                .iter()
                .map(move |source| hermes_home.join(source))
        }))
}

fn with_link_target(store: PathBuf) -> impl Iterator<Item = PathBuf> {
    let target = hermes_config::resolve_symlink_target(&store);
    let linked = (target != store).then_some(target);
    std::iter::once(store).chain(linked)
}

/// The credential stores and token sources under these roots, and under
/// every other profile home beside `hermes_home`, each with `true` for a
/// token source (one file) or `false` for a store (denied with everything
/// below it), and each one's link target as well, including a target that
/// does not exist yet. A profiles folder that cannot be listed counts as a
/// store.
pub(super) fn credential_stores(
    home: Option<&Path>,
    hermes_home: Option<&Path>,
    auth_override: Option<&Path>,
    scope: StoreScope<'_>,
) -> std::io::Result<Vec<(PathBuf, bool)>> {
    let (hermes_homes, unlisted_profiles) = collect_hermes_homes(home, hermes_home, scope)?;
    let allowed_cron_keys: Vec<PathBuf> = match scope {
        StoreScope::AllowCronOutputUnder(root) => root_forms(root)
            .into_iter()
            .map(|form| store_key(&form))
            .collect(),
        StoreScope::All | StoreScope::ReadOnly => Vec::new(),
    };
    let read_only = matches!(scope, StoreScope::ReadOnly);
    let home_folders = home.into_iter().flat_map(|home| {
        HOME_TOKEN_FOLDERS
            .iter()
            .map(move |folder| home.join(folder))
    });
    let stores = auth_override
        .map(Path::to_path_buf)
        .into_iter()
        .chain(profile_store_paths(
            &hermes_homes,
            &allowed_cron_keys,
            read_only,
        ))
        .chain(home_folders)
        .chain(unlisted_profiles)
        .flat_map(with_link_target)
        .map(|store| (store, false));
    let sources = token_source_paths(home, &hermes_homes)
        .flat_map(with_link_target)
        .map(|source| (source, true));
    let mut paths: Vec<_> = stores.chain(sources).collect();
    if !read_only {
        for home in &hermes_homes {
            protect_linked_cron_jobs(home, &mut paths)?;
        }
    }
    Ok(paths)
}

// Cleanup may remove cron output, but the scheduler still follows links in job records.
fn protect_linked_cron_jobs(home: &Path, stores: &mut Vec<(PathBuf, bool)>) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(home.join("cron")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && !entry.file_name().eq_ignore_ascii_case("suggestions.json")
            && entry.file_type()?.is_symlink()
        {
            let mut chain = hermes_config::file_safety::resolve_path_chain(&path);
            // A linked parent can leave the original job name out of the resolved chain.
            if !chain.contains(&path) {
                chain.push(path);
            }
            for target in chain {
                stores.push((target, true));
            }
        }
    }
    Ok(())
}

/// The protected paths, gathered once so that many deletes can be judged
/// without judging each file: the credential stores and token sources with
/// where each links, and the home files and folders the write rule names.
/// The fixed system paths (`/etc` and the like) are not included; a delete
/// these tools make stays inside the Hermes home or a temporary folder.
pub struct ProtectedPaths {
    /// Each path in both forms, its comparison key, and whether it is one
    /// file (`true`) or a folder protected with everything below it.
    members: Vec<(PathBuf, PathBuf, bool)>,
    incomplete: bool,
}

impl ProtectedPaths {
    /// The paths the file tools protect now: both homes `account_homes`
    /// names, the active Hermes home and a configured auth store.
    pub fn current() -> Self {
        Self::current_allowing_cron_output(None)
    }

    /// Like [`Self::current`], omitting only the literal `cron` prefix of
    /// `allow_cron_output_under`.
    pub(crate) fn current_allowing_cron_output(allow_cron_output_under: Option<&Path>) -> Self {
        let scope =
            allow_cron_output_under.map_or(StoreScope::All, StoreScope::AllowCronOutputUnder);
        let (account, selected) = account_homes();
        let protected = Self::build(
            account.as_deref(),
            Some(&hermes_config::hermes_home()),
            hermes_config::paths::auth_json_override().as_deref(),
            scope,
        );
        match selected {
            Some(home) => protected.merged(Self::build(Some(&home), None, None, scope)),
            None => protected,
        }
    }

    /// The paths under the given roots.
    pub fn with_roots(home: Option<&Path>, hermes_home: Option<&Path>) -> Self {
        Self::build(home, hermes_home, None, StoreScope::All)
    }

    /// Like [`Self::with_roots`], omitting non-secret write-only guards (`cron`,
    /// `webhooks.json`) so local image reads keep their previous policy.
    pub(crate) fn with_roots_for_read(home: Option<&Path>, hermes_home: Option<&Path>) -> Self {
        Self::build(home, hermes_home, None, StoreScope::ReadOnly)
    }

    /// These paths and another Hermes home's stores and sources.
    pub fn and_hermes_home(self, hermes_home: &Path) -> Self {
        self.and_hermes_home_allowing_cron_output(hermes_home, None)
    }

    /// Like [`Self::and_hermes_home`], omitting only the literal `cron` prefix
    /// of `allow_cron_output_under`.
    pub(crate) fn and_hermes_home_allowing_cron_output(
        self,
        hermes_home: &Path,
        allow_cron_output_under: Option<&Path>,
    ) -> Self {
        self.merged(Self::build(
            None,
            Some(hermes_home),
            None,
            allow_cron_output_under.map_or(StoreScope::All, StoreScope::AllowCronOutputUnder),
        ))
    }

    fn merged(mut self, other: Self) -> Self {
        self.incomplete |= other.incomplete;
        self.members.extend(other.members);
        self
    }

    fn build(
        home: Option<&Path>,
        hermes_home: Option<&Path>,
        auth_override: Option<&Path>,
        scope: StoreScope<'_>,
    ) -> Self {
        let Ok(mut paths) = credential_stores(home, hermes_home, auth_override, scope) else {
            return Self {
                members: Vec::new(),
                incomplete: true,
            };
        };
        if let Some(home) = home {
            paths.extend(
                WRITE_DENY_HOME_EXACT
                    .iter()
                    .map(|name| (home.join(name), true)),
            );
            paths.extend(
                HOME_CREDENTIAL_FOLDERS
                    .iter()
                    .map(|name| (home.join(name), false)),
            );
        }
        let members = paths
            .into_iter()
            .flat_map(|(path, exact)| {
                root_forms(&path).map(|form| {
                    let key = store_key(&form);
                    (form, key, exact)
                })
            })
            .collect();
        Self {
            members,
            incomplete: false,
        }
    }

    /// Both comparison keys of `path`, or None when a link in it does not
    /// resolve.
    fn keys(path: &Path) -> Option<[PathBuf; 2]> {
        #[cfg(test)]
        super::write_deny::record_guard_call();
        path_forms(path).map(|forms| forms.each_ref().map(|form| store_key(form)))
    }

    /// Whether `path` is itself protected: a token source, or in a store.
    /// A path with a link that does not resolve counts as protected.
    pub fn contains(&self, path: &Path) -> bool {
        if self.incomplete {
            return true;
        }
        let Some(keys) = Self::keys(path) else {
            return true;
        };
        self.members.iter().any(|(_, member, exact)| {
            keys.iter().any(|key| {
                if *exact {
                    key == member
                } else {
                    key.starts_with(member)
                }
            })
        })
    }

    /// A protected path that deleting `path` would remove: one at or below
    /// it, or the store it lies in. Decided from the paths alone, without
    /// reading the folder; a link inside it is not followed by the delete,
    /// so a store it points at is kept and is not counted.
    pub fn removed_by(&self, path: &Path) -> Option<PathBuf> {
        if self.incomplete {
            return Some(path.to_path_buf());
        }
        let Some(keys) = Self::keys(path) else {
            return Some(path.to_path_buf());
        };
        self.members
            .iter()
            .find(|(_, member, exact)| {
                keys.iter()
                    .any(|key| member.starts_with(key) || (!*exact && key.starts_with(member)))
            })
            .map(|(form, _, _)| form.clone())
    }
}
