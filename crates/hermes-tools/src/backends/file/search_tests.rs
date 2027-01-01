// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::path::Path;

use regex::Regex;
use serde_json::Value;

use super::*;
use crate::credential_guard::CredentialGuard;
use crate::tools::file::SearchBackend;

const PROTECTED_CASES: &[&str] = &[
    "credentials",
    "CREDENTIALS.JSON",
    "secrets",
    "secrets.yaml",
    "secrets.yml",
    "secret_key",
    "service-account",
    "service_account.json",
    "service-account.json",
    "gcloud-service-key.json",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    "prod.env",
    "cert.PEM",
    "tls.key",
    "bundle.p12",
    "cert.pfx",
    "trust.jks",
    "app.keystore",
    "id_test.pub",
    "my_credential_helper.rs",
    "top_secret_notes.txt",
    "rsa_private_key_backup.txt",
    "café.txt",
    "normal_source.rs",
    "Cargo.toml",
    "README.md",
    "nodot",
    "trailing.",
];

#[test]
fn fast_name_filter_never_misses_credential_guard_protected_files() {
    let guard = CredentialGuard::new();
    for name in PROTECTED_CASES {
        if guard.is_protected_file(Path::new(name)) {
            assert!(
                fast_name_may_be_protected(name),
                "fast filter missed protected filename '{name}'"
            );
        }
    }
    assert!(!fast_name_may_be_protected("normal_source.rs"));
    assert!(!fast_name_may_be_protected("Cargo.toml"));
    assert!(fast_name_may_be_protected("café.txt"));
}

#[test]
fn prefilter_handles_anchors_crlf_and_non_multiline_escapes() {
    let plain = Regex::new("needle").unwrap();
    assert!(build_prefilter("needle", &plain).is_some());

    let anchored = Regex::new("^fn main$").unwrap();
    let pf = build_prefilter("^fn main$", &anchored).expect("multiline crlf prefilter");
    assert!(pf.is_match("// header\r\nfn main\r\n// footer\r\n"));
    assert!(pf.is_match("// header\nfn main\n"));
    assert!(!pf.is_match("// header\nother\n"));

    for pat in [r"\Afoo", r"foo\z", "(?-m)^foo", "(?-R)foo$"] {
        let re = Regex::new(pat).unwrap();
        assert!(build_prefilter(pat, &re).is_none(), "{pat}");
    }
}

fn build_parallel_fixture(root: &Path, link_target: &Path) {
    let long_line = format!("NEEDLE_LONG {}", "a".repeat(600));
    for dir_idx in 0..4 {
        let sub = root.join(format!("pkg_{dir_idx}"));
        std::fs::create_dir_all(&sub).expect("mkdir");
        for file_idx in 0..10 {
            let body = if file_idx == 5 {
                format!("alpha\r\n^target_{dir_idx}\r\n{long_line}\r\nomega\r\n")
            } else {
                "pub fn helper() {}\n".repeat(4)
            };
            std::fs::write(sub.join(format!("f_{file_idx:02}.rs")), body).expect("write");
        }
        std::fs::write(sub.join("my_secret.rs"), "NEEDLE_LONG\n").expect("secret");
        std::fs::write(sub.join("bin.rs"), [0xff, 0xfe, b'N']).expect("bin");
    }
    let nested = root.join("pkg_0").join("sub");
    std::fs::create_dir_all(&nested).expect("nested");
    std::fs::write(nested.join("nested.rs"), "NEEDLE_LONG nested\n").expect("nested.rs");
    std::fs::File::create(root.join("pkg_0").join("huge.rs"))
        .expect("huge")
        .set_len((MAX_SEARCH_FILE_BYTES + 1) as u64)
        .expect("set_len");
    crate::backends::file::link_dir(link_target, &root.join("pkg_0").join("linked_sub"));
}

#[tokio::test]
async fn parallel_search_content_is_deterministic_and_truncates_long_lines() {
    let (tmp, ext) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    build_parallel_fixture(tmp.path(), ext.path());
    let (backend, root) = (LocalSearchBackend::new(), tmp.path().to_str().unwrap());
    let mut runs = Vec::new();
    for _ in 0..2 {
        let out = backend
            .search_content(
                "NEEDLE_LONG",
                root,
                Some("*.rs"),
                Some(50),
                None,
                None,
                None,
            )
            .await
            .expect("search");
        runs.push(out);
    }
    assert_eq!(runs[0], runs[1]);
    let parsed: Value = serde_json::from_str(&runs[0]).expect("json");
    assert_eq!(
        (
            parsed["total"].as_u64(),
            parsed["skipped_protected"].as_u64(),
            parsed["skipped_large_files"].as_u64(),
            parsed["skipped_links"].as_u64(),
        ),
        (Some(5), Some(4), Some(1), Some(1))
    );
    let matches = parsed["matches"].as_array().expect("matches");
    assert_eq!(matches[0]["content"].as_str().unwrap().chars().count(), 500);
    let files: Vec<&str> = matches
        .iter()
        .map(|m| m["file"].as_str().unwrap())
        .collect();
    let mut sorted = files.clone();
    sorted.sort();
    assert_eq!(files, sorted);
}

#[tokio::test]
async fn parallel_search_anchors_and_context_limits_work() {
    let (tmp, ext) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    build_parallel_fixture(tmp.path(), ext.path());
    let (backend, root_str) = (LocalSearchBackend::new(), tmp.path().to_str().unwrap());
    for pat in [r"^\^target_\d$", r"\A\^target_\d"] {
        let out = backend
            .search_content(pat, root_str, Some("*.rs"), Some(50), Some(0), None, None)
            .await
            .expect("anchored");
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["total"], 4);
    }
    for (max, ctx) in [(2, Some(1)), (1, None)] {
        let limited = backend
            .search_content("NEEDLE_LONG", root_str, None, Some(max), Some(0), None, ctx)
            .await
            .expect("limited");
        assert_eq!(
            serde_json::from_str::<Value>(&limited).unwrap()["matches"]
                .as_array()
                .unwrap()
                .len(),
            max
        );
    }
    let zero = backend
        .search_content("NEEDLE_LONG", root_str, None, Some(0), Some(0), None, None)
        .await
        .expect("zero");
    assert_eq!(serde_json::from_str::<Value>(&zero).unwrap()["total"], 0);
    let mut deep_found = ContentMatches::default();
    let re = Regex::new("NEEDLE_LONG").unwrap();
    LocalSearchBackend::search_dir_content_depth(
        &re,
        tmp.path(),
        None,
        0,
        50,
        &mut deep_found,
        MAX_SEARCH_DEPTH - 2,
    )
    .await;
    assert_eq!(deep_found.matches.len(), 4);
}

#[tokio::test]
async fn parallel_search_files_is_deterministic_and_counts_protected() {
    let (tmp, ext) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    build_parallel_fixture(tmp.path(), ext.path());
    let (backend, root_str) = (LocalSearchBackend::new(), tmp.path().to_str().unwrap());
    let f1 = backend
        .search_files("f_05.rs", root_str, Some(50), Some(0))
        .await
        .unwrap();
    let f2 = backend
        .search_files("f_05.rs", root_str, Some(50), Some(0))
        .await
        .unwrap();
    assert_eq!(f1, f2);
    let fv: Value = serde_json::from_str(&f1).unwrap();
    assert_eq!(
        (fv["total"].as_u64(), fv["skipped_protected"].as_u64()),
        (Some(4), Some(4))
    );
}

fn write_wave_fixture(root: &Path) -> Vec<CandidateFile> {
    let big_body = format!("{}\n", "hit_marker ".repeat(30_000));
    (0..24)
        .map(|i| {
            let p = root.join(format!("item_{i:02}.txt"));
            let content = match i {
                0 => big_body.as_str(),
                1 => "unrelated text\n",
                _ => "hit_marker line 1\nhit_marker line 2\nhit_marker line 3\n",
            };
            std::fs::write(&p, content).expect("write");
            CandidateFile {
                display: p.clone(),
                real: p,
            }
        })
        .collect()
}

#[tokio::test]
async fn parallel_wave_hits_single_file_limit_and_large_buffer_shrink() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cands = write_wave_fixture(tmp.path());
    let root_str = tmp.path().to_str().unwrap();
    let out = LocalSearchBackend::new()
        .search_content(
            "hit_marker",
            root_str,
            None,
            Some(2),
            Some(0),
            None,
            Some(0),
        )
        .await
        .expect("search");
    let parsed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["matches"].as_array().unwrap().len(), 2);

    let re = Regex::new("hit_marker").unwrap();
    let spec = scan::ScanSpec {
        re: &re,
        prefilter: Some(&re),
        context: 0,
        limit: 2,
        count_all: false,
    };
    let mut found = ContentMatches::default();
    scan::scan_candidates_chunked(&cands, &spec, 2, &mut found, 4);
    assert_eq!(found.matches.len(), 2);
}

#[tokio::test]
async fn single_subdir_nested_walks_respect_depth_limit() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let deep = tmp.path().join("only").join("nested").join("deep");
    std::fs::create_dir_all(&deep).expect("mkdir");
    std::fs::write(deep.join("item.rs"), "needle\n").expect("write");
    let (backend, root_str) = (LocalSearchBackend::new(), tmp.path().to_str().unwrap());

    let content = backend
        .search_content("needle", root_str, None, Some(50), Some(0), None, None)
        .await
        .expect("content");
    assert_eq!(serde_json::from_str::<Value>(&content).unwrap()["total"], 1);
    let names = backend
        .search_files("item.rs", root_str, Some(50), Some(0))
        .await
        .expect("names");
    assert_eq!(serde_json::from_str::<Value>(&names).unwrap()["total"], 1);

    let (re, glob) = (
        Regex::new("needle").unwrap(),
        Regex::new("^item\\.rs$").unwrap(),
    );
    let (mut found, mut name_hits) = (ContentMatches::default(), Vec::new());
    LocalSearchBackend::search_dir_content_depth(
        &re,
        tmp.path(),
        None,
        0,
        50,
        &mut found,
        MAX_SEARCH_DEPTH - 2,
    )
    .await;
    LocalSearchBackend::search_dir_names_depth(
        &glob,
        tmp.path(),
        &mut name_hits,
        MAX_SEARCH_DEPTH - 2,
    )
    .await;
    assert!(found.matches.is_empty());
    assert!(name_hits.is_empty());
}

#[test]
fn scan_helpers_enforce_context_count_limit_and_bounded_nofollow_errors() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sample = tmp.path().join("sample.txt");
    std::fs::write(&sample, "0123456789").expect("write");
    let missing = tmp.path().join("missing.txt");

    let re = Regex::new("hit").unwrap();
    let (lines, count) = scan::scan_lines_with_context("hit\nhit\nhit\n", &re, 1, 1, true);
    assert_eq!((lines.len(), count), (1, 3));

    let mut buf = Vec::new();
    assert!(!scan::read_regular_into_buf_nofollow_bounded(
        &missing, 1024, &mut buf
    ));
    assert!(!scan::read_regular_into_buf_nofollow_bounded(
        &sample, 2, &mut buf
    ));
    let spec = scan::ScanSpec {
        re: &re,
        prefilter: Some(&re),
        context: 0,
        limit: 10,
        count_all: false,
    };
    assert!(scan::scan_path_into_hit(&missing, || missing.clone(), &spec, &mut buf).is_none());
}
