const CLI_NAMES: [&str; 2] = ["hermes-agent-ultra", "hermes-ultra"];

/// Each CLI executable on `path` in search order, flagged when it is found
/// before `running` (or at all, when `running` is not on PATH). Copies that
/// resolve to `running`, such as symlinks, are never flagged.
fn cli_binaries_on_path(
    path: &std::ffi::OsStr,
    pathext: Option<&str>,
    running: &Path,
) -> Vec<(PathBuf, bool)> {
    let exts: Vec<&str> = pathext.map_or(vec![""], |exts| {
        exts.split(';')
            .map(str::trim)
            .filter(|ext| ext.starts_with('.'))
            .collect()
    });
    let mut dirs_seen = std::collections::HashSet::new();
    let mut found = Vec::new();
    let mut running_dir = None;
    for (index, dir) in std::env::split_paths(path).enumerate() {
        if dir.as_os_str().is_empty() || !dirs_seen.insert(dir.clone()) {
            continue;
        }
        for name in CLI_NAMES {
            for ext in &exts {
                let file = dir.join(format!("{name}{ext}"));
                if !is_executable_file(&file) {
                    continue;
                }
                if file.canonicalize().is_ok_and(|file| file == running) {
                    running_dir.get_or_insert(index);
                }
                found.push((file, index));
            }
        }
    }
    found
        .into_iter()
        .map(|(file, index)| (file, running_dir.is_none_or(|running| index < running)))
        .collect()
}

/// How the canonical executable `exe` was installed, judged from where it lives.
fn install_route(exe: &Path, home: Option<&Path>, cargo_home: Option<&Path>) -> &'static str {
    // An empty directory would make the checkout test below read the working directory.
    let Some(dir) = exe.parent().filter(|dir| !dir.as_os_str().is_empty()) else {
        return "unknown";
    };
    let cargo_bin = cargo_home
        .map(Path::to_path_buf)
        .or_else(|| home.map(|home| home.join(".cargo")))
        .map(|cargo| cargo.join("bin"));
    if exe.components().any(|part| part.as_os_str() == "Cellar") {
        "homebrew"
    } else if cargo_bin.as_deref() == Some(dir) {
        "cargo install"
    } else if dir.ancestors().any(|dir| dir.join("Cargo.toml").is_file()) {
        "source checkout"
    } else if dir.ends_with("Programs/ReformedAgent")
        || dir == Path::new("/usr/local/bin")
        || home.is_some_and(|home| dir == home.join(".local").join("bin"))
    {
        "release installer"
    } else {
        "unknown"
    }
}
