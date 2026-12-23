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

/// Tests name both homes, so none of them reads the real profile folder.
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

/// The folder in every home, for backups.
pub(crate) fn in_each_home(folder: &str) -> Vec<PathBuf> {
    homes().into_iter().map(|home| home.join(folder)).collect()
}
