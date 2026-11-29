use std::ffi::OsString;

mod launcher;

fn candidate_targets() -> Vec<OsString> {
    launcher::candidate_targets(std::env::current_exe().ok().as_deref())
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    launcher::run(&args, candidate_targets());
}

#[cfg(test)]
#[path = "hermes-ultra_coverage_gen.rs"]
mod coverage_gen_bin_hermes_ultra;
