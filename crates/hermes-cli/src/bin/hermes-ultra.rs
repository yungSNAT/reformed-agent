use std::ffi::OsString;
use std::path::PathBuf;

mod launcher;

fn candidate_targets() -> Vec<OsString> {
    let mut out: Vec<OsString> = Vec::new();
    let current_exe = std::env::current_exe()
        .ok()
        .and_then(|path| path.canonicalize().ok());

    if let Ok(explicit) = std::env::var("HERMES_ULTRA_BIN") {
        let explicit = explicit.trim();
        if !explicit.is_empty() {
            let explicit_path = PathBuf::from(explicit);
            if current_exe
                .as_ref()
                .and_then(|current| {
                    explicit_path
                        .canonicalize()
                        .ok()
                        .map(|path| path == *current)
                })
                .unwrap_or(false)
            {
                eprintln!("Ignoring HERMES_ULTRA_BIN because it points back to this wrapper.");
            } else {
                out.push(OsString::from(explicit));
            }
        }
    }

    if let Ok(current) = std::env::current_exe() {
        if let Some(dir) = current.parent() {
            let local = dir.join("hermes-agent-ultra");
            if local.exists() {
                out.push(local.into_os_string());
            }
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        let cargo_bin = PathBuf::from(home).join(".cargo/bin/hermes-agent-ultra");
        if cargo_bin.exists() {
            out.push(cargo_bin.into_os_string());
        }
    }

    out.push(OsString::from("hermes-agent-ultra"));
    out
}

fn main() {
    let mut args = std::env::args_os();
    let _ = args.next();
    let args: Vec<OsString> = args.collect();

    launcher::run(&args, candidate_targets());
}

#[cfg(test)]
#[path = "hermes-ultra_coverage_gen.rs"]
mod coverage_gen_bin_hermes_ultra;
