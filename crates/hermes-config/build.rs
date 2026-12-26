// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

// Compresses the bundled YAML locale catalogues with raw deflate at build time.

use std::fs;
use std::path::Path;

use flate2::write::DeflateEncoder;
use flate2::Compression;

/// Bundled locale ids in sorted order; keep in sync with `locales/<id>.yaml`.
const LOCALES: [&str; 17] = [
    "af", "ar", "de", "en", "es", "fr", "ga", "hu", "it", "ja", "ko", "pt", "ru", "tr", "uk", "zh",
    "zh-hant",
];

#[cfg(not(test))]
fn main() {
    use std::env;
    use std::path::PathBuf;

    println!("cargo:rerun-if-changed=build.rs");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    generate_bundled_locales(Path::new("locales"), &out_dir);
}

fn generate_bundled_locales(locales_dir: &Path, out_dir: &Path) {
    let locales_out = out_dir.join("locales");
    fs::create_dir_all(&locales_out).expect("create OUT_DIR/locales");

    for id in LOCALES {
        compress_locale(id, locales_dir, &locales_out);
    }
    write_bundled_table(out_dir);
}

fn compress_locale(id: &str, locales_dir: &Path, locales_out: &Path) {
    use std::io::Write as _;

    println!("cargo:rerun-if-changed=locales/{id}.yaml");
    let raw = fs::read(locales_dir.join(format!("{id}.yaml"))).expect("read bundled locale YAML");
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(&raw).expect("compress bundled locale");
    let compressed = encoder.finish().expect("finish bundled locale deflate");
    fs::write(locales_out.join(format!("{id}.deflate")), compressed)
        .expect("write compressed locale");
}

fn write_bundled_table(out_dir: &Path) {
    use std::fmt::Write as _;

    let mut generated = String::new();
    let _ = writeln!(
        generated,
        "/// Upstream's `locales/<lang>.yaml`, raw-deflate compressed at build time."
    );
    let _ = writeln!(
        generated,
        "const BUNDLED_COMPRESSED: [(&str, &[u8]); {}] = [",
        LOCALES.len()
    );
    for id in LOCALES {
        let _ = writeln!(
            generated,
            "    ({id:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/locales/{id}.deflate\"))),"
        );
    }
    generated.push_str("];\n");
    fs::write(out_dir.join("bundled_locales.rs"), generated)
        .expect("write generated bundled_locales.rs");
}
