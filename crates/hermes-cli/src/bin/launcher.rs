use std::ffi::OsString;
use std::process::{exit, Command};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

pub(super) fn unique_targets(candidates: Vec<OsString>) -> Vec<OsString> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for candidate in candidates {
        let key = candidate.to_string_lossy().to_string();
        if seen.insert(key) {
            out.push(candidate);
        }
    }
    out
}

pub(super) fn run_target(target: OsString, args: &[OsString]) -> Result<i32, String> {
    #[cfg(unix)]
    {
        let err = Command::new(&target).args(args).exec();
        Err(format!("{} ({})", target.to_string_lossy(), err))
    }

    #[cfg(not(unix))]
    {
        Command::new(&target)
            .args(args)
            .status()
            .map(|status| status.code().unwrap_or(1))
            .map_err(|err| format!("{} ({})", target.to_string_lossy(), err))
    }
}

pub(super) fn run(args: &[OsString], candidates: Vec<OsString>) {
    let mut launch_errors: Vec<String> = Vec::new();
    for target in unique_targets(candidates) {
        match run_target(target, args) {
            Ok(code) => exit(code),
            Err(err) => launch_errors.push(err),
        }
    }

    eprintln!(
        "Failed to launch hermes-agent-ultra. Attempts: {}",
        launch_errors.join(" ; ")
    );
    exit(1);
}
