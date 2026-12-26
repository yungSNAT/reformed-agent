// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Consolidated integration test binary for `hermes-desktop-gateway`.
//!
//! Keeps process-env-clean integration suites in one linked binary instead of
//! 7 separate binaries whilst leaving `load_config`-, dotenv- and env-mutating
//! suites standalone so multi-threaded `cargo test` runs remain isolated.

#[path = "approval_kinds.rs"]
mod approval_kinds;
#[path = "binary.rs"]
mod binary;
#[path = "handshake.rs"]
mod handshake;
#[path = "host.rs"]
mod host;
#[path = "local.rs"]
mod local;
#[path = "private.rs"]
mod private;
#[path = "voice_updates.rs"]
mod voice_updates;

#[test]
fn all_tests_dir_files_are_wired() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest =
        std::fs::read_to_string(manifest_dir.join("Cargo.toml")).expect("read Cargo.toml");
    let mut wired = Vec::new();
    let mut in_test = false;
    for line in manifest.lines().map(str::trim) {
        if line == "[[test]]" {
            in_test = true;
        } else if line.starts_with('[') {
            in_test = false;
        } else if let Some(name) = line
            .strip_prefix("name = \"")
            .and_then(|s| s.strip_suffix('"'))
            .filter(|_| in_test)
        {
            wired.push(format!("{name}.rs"));
        }
    }
    let it_src =
        std::fs::read_to_string(manifest_dir.join("tests/it.rs")).expect("read tests/it.rs");
    for line in it_src.lines().map(str::trim) {
        if let Some(path) = line
            .strip_prefix("#[path = \"")
            .and_then(|s| s.strip_suffix("\"]"))
        {
            wired.push(path.to_owned());
        }
    }
    let mut actual = Vec::new();
    for entry in std::fs::read_dir(manifest_dir.join("tests")).expect("read tests dir") {
        let entry = entry.expect("read tests entry");
        let name = entry
            .file_name()
            .into_string()
            .expect("utf-8 test filename");
        if entry.file_type().expect("entry file type").is_file() && name.ends_with(".rs") {
            actual.push(name);
        }
    }
    wired.sort();
    actual.sort();
    assert_eq!(
        actual, wired,
        "wire every crates/hermes-desktop-gateway/tests/*.rs exactly once in Cargo.toml or tests/it.rs"
    );
}
