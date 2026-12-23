//! Files that other tools, such as the AWS CLI and Honcho, keep under a home.

use std::path::PathBuf;

/// Names the second home in tests.
#[cfg(test)]
pub(crate) const TEST_PROFILE_HOME: &str = "HERMES_TEST_PROFILE_HOME";

/// The homes to look in, the selected one first.
#[cfg(not(test))]
pub(crate) fn homes() -> Vec<PathBuf> {
    hermes_config::paths::account_home_dirs()
}

/// Only a test sets the second home here, so the profile folder is read only when `HOME` or
/// `USERPROFILE` names it.
#[cfg(test)]
pub(crate) fn homes() -> Vec<PathBuf> {
    let profile = std::env::var_os(TEST_PROFILE_HOME).map(PathBuf::from);
    hermes_config::paths::env_home_dir()
        .into_iter()
        .chain(profile)
        .collect()
}

/// The file as `hermes_config::paths::account_file` finds it.
pub(crate) fn find(relative: &str) -> Option<PathBuf> {
    hermes_config::paths::account_file(&homes(), relative)
}

/// The first home with any of `files`, else the selected one. Files that are read together, such
/// as a key and its server, must not come from 2 homes.
pub(crate) fn home_of(homes: &[PathBuf], files: &[&str]) -> Option<PathBuf> {
    homes
        .iter()
        .find(|home| files.iter().any(|file| home.join(file).exists()))
        .or(homes.first())
        .cloned()
}

/// The folder in every home, for backups.
pub(crate) fn in_each_home(folder: &str) -> Vec<PathBuf> {
    homes().into_iter().map(|home| home.join(folder)).collect()
}
