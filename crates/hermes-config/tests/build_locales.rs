// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

include!("../build.rs");

#[test]
fn generate_bundled_locales_writes_deflate_payloads_and_table() {
    use flate2::read::DeflateDecoder;
    use std::io::Read as _;

    let dir = tempfile::tempdir().expect("create tempdir");
    let locales_dir = dir.path().join("locales");
    let out_dir = dir.path().join("out");
    fs::create_dir_all(&locales_dir).expect("create synthetic locales dir");

    for id in LOCALES {
        let yaml = format!("id: {id}\n");
        fs::write(locales_dir.join(format!("{id}.yaml")), yaml).expect("write synthetic locale");
    }

    generate_bundled_locales(&locales_dir, &out_dir);

    let table = fs::read_to_string(out_dir.join("bundled_locales.rs"))
        .expect("read generated bundled_locales.rs");
    let header = format!(
        "const BUNDLED_COMPRESSED: [(&str, &[u8]); {}] = [",
        LOCALES.len()
    );
    assert!(table.contains(&header), "missing generated array header");

    for id in LOCALES {
        let compressed = fs::read(out_dir.join("locales").join(format!("{id}.deflate")))
            .expect("read generated deflate file");
        let mut decoded = String::new();
        DeflateDecoder::new(compressed.as_slice())
            .read_to_string(&mut decoded)
            .expect("inflate generated deflate file");
        let expected = format!("id: {id}\n");
        assert_eq!(decoded, expected, "round-trip mismatch for {id}");
        let entry = format!(
            "({id:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/locales/{id}.deflate\"))),"
        );
        assert!(table.contains(&entry), "missing entry for {id}");
    }
}
