// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// Records the SHA-256 of every SKILL.md in the repository's `skills/`, so the
// program can tell a skill it ships from a changed one.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const SHIPPED_SKILLS: &str = "../../skills";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={SHIPPED_SKILLS}");
    let mut hashes = BTreeSet::new();
    // A build from the crates alone ships no skills, and then none is exempt.
    if Path::new(SHIPPED_SKILLS).is_dir() {
        collect_hashes(Path::new(SHIPPED_SKILLS), &mut hashes);
    }
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let hashes: Vec<[u8; 32]> = hashes.into_iter().collect();
    fs::write(
        out_dir.join("shipped_skills.rs"),
        format!(
            "/// The SHA-256 of each shipped `SKILL.md` with LF line ends, sorted.\n\
             const SHIPPED: [[u8; 32]; {}] = {hashes:?};\n",
            hashes.len()
        ),
    )
    .expect("write the shipped skill hashes");
}

fn collect_hashes(dir: &Path, hashes: &mut BTreeSet<[u8; 32]>) {
    for entry in fs::read_dir(dir).expect("list the shipped skills") {
        let path = entry.expect("read a shipped skills entry").path();
        if path.is_dir() {
            collect_hashes(&path, hashes);
        } else if path.file_name().is_some_and(|name| name == "SKILL.md") {
            let text = fs::read_to_string(&path).expect("read a shipped SKILL.md");
            hashes.insert(Sha256::digest(text.replace("\r\n", "\n")).into());
        }
    }
}
