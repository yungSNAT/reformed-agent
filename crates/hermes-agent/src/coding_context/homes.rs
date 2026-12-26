// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::path::PathBuf;

/// The login home and the home the environment selects, which can differ on
/// Windows. Neither is a workspace, whatever markers it holds.
pub(super) fn home_dirs() -> Vec<PathBuf> {
    [dirs::home_dir(), hermes_config::paths::env_home_dir()]
        .into_iter()
        .flatten()
        .filter_map(|home| home.canonicalize().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::workspace_root;
    use super::home_dirs;
    use crate::memory_plugins::config_io::{tests::EnvGuard, TEST_ENV_LOCK};

    #[test]
    fn neither_home_is_a_workspace_but_a_project_inside_one_is() {
        let _lock = TEST_ENV_LOCK.lock().expect("env lock");
        let tmp = tempfile::tempdir().expect("tempdir");
        // `HOME` is also the login home on Unix. `USERPROFILE` alone selects a
        // home beside the login home on every platform.
        for (selected, unset) in [("HOME", "USERPROFILE"), ("USERPROFILE", "HOME")] {
            let home = tmp.path().join(selected);
            let (notes, project) = (home.join("notes"), home.join("project"));
            for folder in [&notes, &project, &home.join(".git")] {
                std::fs::create_dir_all(folder).expect("folder");
            }
            for root in [&home, &project] {
                std::fs::write(root.join("package.json"), "{}").expect("marker");
            }
            let _selected = EnvGuard::set(selected, &home);
            let _unset = EnvGuard::remove(unset);

            assert_eq!(workspace_root(&notes), None, "{selected}");
            let expected = project.canonicalize().ok();
            assert_eq!(workspace_root(&project), expected, "{selected}");
            // The real login home cannot take a marker, so check it is listed.
            let login = dirs::home_dir().and_then(|home| home.canonicalize().ok());
            assert!(
                login.is_none_or(|login| home_dirs().contains(&login)),
                "{selected}"
            );
        }
    }
}
