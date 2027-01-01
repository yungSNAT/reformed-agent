// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Write-denial orchestration across system, home, store, hard-link and
//! safe-root boundaries.

use std::path::{Path, PathBuf};

use hermes_config::paths::HOME_CREDENTIAL_FOLDERS;

use super::file_identity::is_hard_link_to_protected_file;
use super::path_rules::{
    account_homes, expand_home, is_pseudo_fs_form, path_forms, root_forms, store_key,
    WRITE_ALLOW_UNDER_DENIED_PREFIX, WRITE_DENY_EXACT_ABSOLUTE, WRITE_DENY_HOME_EXACT,
    WRITE_DENY_PREFIX_ABSOLUTE,
};
use super::stores::{credential_stores, StoreScope};

#[cfg(test)]
thread_local! {
    static GUARD_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn record_guard_call() {
    GUARD_CALLS.with(|calls| calls.set(calls.get() + 1));
}

/// Path judgements and set lookups made on this thread, for tests that bound
/// how many a delete makes.
#[cfg(test)]
pub(crate) fn guard_calls() -> usize {
    GUARD_CALLS.with(std::cell::Cell::get)
}

pub(super) fn judge_write(path: &Path, safe_root: Option<&Path>, scope: StoreScope<'_>) -> bool {
    let Some(path) = super::local_write_path(path) else {
        return true;
    };
    let (account, selected) = account_homes();
    if selected
        .is_some_and(|home| is_expanded_write_denied(&path, Some(&home), None, None, None, scope))
    {
        return true;
    }
    is_expanded_write_denied(
        &path,
        account.as_deref(),
        Some(hermes_config::hermes_home().as_path()),
        hermes_config::paths::auth_json_override().as_deref(),
        safe_root,
        scope,
    )
}

#[cfg(any(windows, test))]
fn windows_disk_prefix_len(bytes: &[u8]) -> usize {
    if let Some(rest) = bytes.strip_prefix(br"\\?\") {
        if rest.len() >= 2
            && rest[0].is_ascii_alphabetic()
            && rest[1] == b':'
            && (rest.len() == 2 || rest[2] == b'\\')
        {
            return 6;
        }
        return 0;
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return 2;
    }
    0
}

#[cfg(any(windows, test))]
pub(super) fn strip_windows_disk_prefix(form: &Path) -> &Path {
    let len = windows_disk_prefix_len(form.as_os_str().as_encoded_bytes());
    if len == 0 {
        return form;
    }
    if let Some(raw) = form.to_str() {
        return Path::new(&raw[len..]);
    }
    #[cfg(windows)]
    {
        let mut parts = form.components();
        let _ = parts.next();
        parts.as_path()
    }
    #[cfg(not(windows))]
    form
}

fn is_system_write_denied(forms: &[PathBuf; 2]) -> bool {
    forms.iter().any(|form| {
        // Windows makes a rooted path absolute by adding a drive. Compare the
        // rooted part with the system rules and keep the full path for home rules.
        #[cfg(windows)]
        let form = strip_windows_disk_prefix(form);
        #[cfg(not(windows))]
        let form = form.as_path();

        if is_pseudo_fs_form(form)
            || WRITE_DENY_EXACT_ABSOLUTE
                .iter()
                .any(|candidate| form == Path::new(candidate))
        {
            return true;
        }
        WRITE_DENY_PREFIX_ABSOLUTE
            .iter()
            .any(|prefix| form.starts_with(prefix))
            && !WRITE_ALLOW_UNDER_DENIED_PREFIX
                .iter()
                .any(|allowed| form.starts_with(allowed))
    })
}

fn is_home_write_denied(forms: &[PathBuf; 2], home: &Path) -> bool {
    root_forms(home).into_iter().any(|home_form| {
        forms.iter().any(|form| {
            let Ok(rel) = form.strip_prefix(&home_form) else {
                return false;
            };
            // Compared as stores are, so that another case or a stream suffix that names
            // the same file on macOS, Windows or NTFS is refused too.
            let rel = store_key(rel);
            WRITE_DENY_HOME_EXACT
                .iter()
                .any(|candidate| rel == store_key(Path::new(candidate)))
                || HOME_CREDENTIAL_FOLDERS
                    .iter()
                    .any(|prefix| rel.starts_with(store_key(Path::new(prefix))))
        })
    })
}

fn is_store_write_denied(form_keys: &[PathBuf; 2], stores: &[(PathBuf, bool)]) -> bool {
    stores.iter().any(|(store, exact)| {
        root_forms(store).into_iter().any(|store_form| {
            let store_form = store_key(&store_form);
            form_keys.iter().any(|form| {
                if *exact {
                    *form == store_form
                } else {
                    form.starts_with(&store_form)
                }
            })
        })
    })
}

fn is_outside_safe_root(forms: &[PathBuf; 2], home: Option<&Path>, safe_root: &Path) -> bool {
    let Some(safe_root) = expand_home(safe_root, home) else {
        return true;
    };
    // Both forms must stay inside the matching form of the root, so a
    // symlink out of the root does not carry writes with it.
    !safe_root.as_os_str().is_empty()
        && forms
            .iter()
            .zip(root_forms(&safe_root))
            .any(|(form, root)| !form.starts_with(root))
}

/// `is_write_denied_with_roots_and_safe_root` for a path whose `~` the caller
/// has already expanded, so it is not expanded a second time.
pub(super) fn is_expanded_write_denied(
    path: &Path,
    home: Option<&Path>,
    hermes_home: Option<&Path>,
    auth_override: Option<&Path>,
    safe_root: Option<&Path>,
    scope: StoreScope<'_>,
) -> bool {
    #[cfg(test)]
    record_guard_call();
    let Some(forms) = path_forms(path) else {
        return true;
    };
    if is_system_write_denied(&forms) {
        return true;
    }
    if home.is_some_and(|home| is_home_write_denied(&forms, home)) {
        return true;
    }
    let form_keys = forms.each_ref().map(|form| store_key(form));
    let Ok(stores) = credential_stores(home, hermes_home, auth_override, scope) else {
        return true;
    };
    if is_store_write_denied(&form_keys, &stores) {
        return true;
    }
    if is_hard_link_to_protected_file(&forms[1], home, stores) {
        return true;
    }
    safe_root.is_some_and(|root| is_outside_safe_root(&forms, home, root))
}
