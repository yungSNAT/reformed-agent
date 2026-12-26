// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[test]
fn code_index_environment_normalizes_values_and_enforces_minimums() {
    const CHILD: &str = "REFORMED_CODE_INDEX_LIMITS_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let config = CodeIndexConfig::from_env();
        assert!(!config.enabled);
        assert_eq!(config.max_indexed_files, 1);
        assert_eq!(config.max_file_bytes, 4096);
        assert_eq!(config.refresh_interval, Duration::from_secs(1));
        assert_eq!(config.repo_map_max_files, 6);
        assert_eq!(config.repo_map_max_symbols, 8);
        return;
    }

    let mut child = std::process::Command::new(std::env::current_exe().unwrap()); // nosemgrep: rust.lang.security.current-exe.current-exe
    child
        .args([
            "--exact",
            "code_index::tests::code_index_environment_normalizes_values_and_enforces_minimums",
        ])
        .env_clear()
        .envs([
            (CHILD, "1"),
            ("HERMES_CODE_INDEX_ENABLED", " OFF "),
            ("HERMES_CODE_INDEX_MAX_FILES", " 0 "),
            ("HERMES_CODE_INDEX_MAX_FILE_BYTES", "1024"),
            ("HERMES_CODE_INDEX_REFRESH_SECS", "0"),
            ("HERMES_REPO_MAP_MAX_FILES", " 6 "),
            ("HERMES_REPO_MAP_MAX_SYMBOLS", "2"),
        ]);
    for name in ["LLVM_PROFILE_FILE", "SystemRoot"] {
        if let Some(value) = std::env::var_os(name) {
            child.env(name, value);
        }
    }
    let output = child.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed;"),
        "{stdout}\n{stderr}"
    );
}

#[test]
fn repository_map_lists_java_kotlin_and_swift_without_symbols() {
    let temp = tempfile::tempdir().unwrap();
    let cases = [
        ("Archive.java", "java", "class Archive {}"),
        ("Archive.kt", "kotlin", "class Archive"),
        ("Archive.swift", "swift", "struct Archive {}"),
    ];
    for (name, _, source) in cases {
        fs::write(temp.path().join(name), source).unwrap();
    }
    let mut index = CodeIndex::new(temp.path(), CodeIndexConfig::default());
    assert_eq!(
        index.refresh_full(),
        IndexStats {
            files_scanned: 3,
            files_indexed: 3,
            symbols_indexed: 0,
            files_read: 3,
        }
    );
    let map = index.render_repo_map(None, None);
    for (name, language, _) in cases {
        let heading = format!("- {name} ({language})");
        assert!(map.lines().any(|line| line == heading));
    }
    let mut paths: Vec<_> = index
        .find_references("Archive", 3)
        .into_iter()
        .map(|hit| hit.path)
        .collect();
    paths.sort();
    assert_eq!(paths, cases.map(|(name, _, _)| temp.path().join(name)));
}

#[test]
fn rust_symbol_extracts_top_level_items() {
    let src = r#"
pub struct AgentLoop {}
pub enum Mode { A, B }
pub trait Runner {}
pub async fn run_once() {}
const VERSION: &str = "1";
"#;
    let symbols = extract_symbols(Path::new("main.rs"), src);
    let names: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"AgentLoop"));
    assert!(names.contains(&"Mode"));
    assert!(names.contains(&"Runner"));
    assert!(names.contains(&"run_once"));
    assert!(names.contains(&"VERSION"));
}

#[test]
fn python_and_typescript_symbol_extract() {
    let py = "class Foo:\n    pass\n\ndef bar(x):\n    return x\n";
    let ts = "export interface Item {}\nexport function run() {}\nexport const X = 1\n";
    let py_syms = extract_symbols(Path::new("a.py"), py);
    let ts_syms = extract_symbols(Path::new("a.ts"), ts);
    assert!(py_syms.iter().any(|s| s.name == "Foo"));
    assert!(py_syms.iter().any(|s| s.name == "bar"));
    assert!(ts_syms.iter().any(|s| s.name == "Item"));
    assert!(ts_syms.iter().any(|s| s.name == "run"));
    assert!(ts_syms.iter().any(|s| s.name == "X"));
}

#[test]
fn reference_scan_matches_word_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("a.rs");
    fs::write(&p, "fn run() {}\nlet runner = run;\n").unwrap();
    let mut idx = CodeIndex::new(tmp.path(), CodeIndexConfig::default());
    idx.refresh_full();
    let refs = idx.find_references("run", 10);
    assert!(refs.iter().any(|r| r.line == 1));
    assert!(refs.iter().any(|r| r.line == 2));
}

#[test]
fn disabled_index_ignores_lazy_full_and_incremental_refreshes() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("catalog.rs");
    fs::write(&path, "fn catalogue() {}\n").unwrap();
    let mut index = CodeIndex::new(
        temp.path(),
        CodeIndexConfig {
            enabled: false,
            ..CodeIndexConfig::default()
        },
    );

    assert_eq!(index.ensure_fresh(), IndexStats::default());
    assert!(index.last_refresh.is_none());
    assert_eq!(index.refresh_full(), IndexStats::default());
    assert!(index.last_refresh.is_none());
    index.refresh_paths([path.clone()]);
    assert!(index.last_refresh.is_none());
    assert!(index.list_file_symbols(&path, 1).is_empty());
    assert!(index.render_repo_map(None, None).is_empty());
}

#[test]
fn repo_map_stops_at_the_symbol_budget_across_files() {
    let temp = tempfile::tempdir().unwrap();
    for (file, prefix, count) in [
        ("a.rs", "alpha", 5),
        ("b.rs", "beta", 5),
        ("c.rs", "gamma", 1),
    ] {
        let source: String = (1..=count)
            .map(|n| format!("fn {prefix}_{n}() {{}}\n"))
            .collect();
        fs::write(temp.path().join(file), source).unwrap();
    }
    let mut index = CodeIndex::new(temp.path(), CodeIndexConfig::default());
    assert_eq!(index.refresh_full().files_indexed, 3);

    let map = index.render_repo_map(Some(3), Some(8));
    assert_eq!(
        map.lines()
            .filter(|line| line.starts_with("  - fn "))
            .count(),
        8
    );
    assert!(map.contains("fn alpha_5 (line 5)"));
    assert!(map.contains("fn beta_3 (line 3)"));
    assert!(!map.contains("fn beta_4"));
    assert!(!map.contains("c.rs (rust)"));
    assert!(index
        .render_repo_map(Some(3), Some(20))
        .contains("c.rs (rust)"));
}

#[test]
fn incremental_refresh_indexes_go_and_evicts_files_over_the_size_limit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = root.join("catalog.go");
    let source = "type Item struct {}\nfunc (item Item) Name() string { return DefaultName }\nconst DefaultName = \"sample\"\n";
    fs::write(&path, source).unwrap();
    fs::create_dir(root.join("target")).unwrap();
    fs::write(root.join("target/generated.go"), "func Generated() {}").unwrap();
    let mut index = CodeIndex::new(
        root,
        CodeIndexConfig {
            max_file_bytes: 128,
            ..CodeIndexConfig::default()
        },
    );
    assert_eq!(index.workspace_root(), root);
    assert!(index.enabled());
    assert_eq!(
        index.ensure_fresh(),
        IndexStats {
            files_scanned: 1,
            files_indexed: 1,
            symbols_indexed: 3,
            files_read: 1,
        }
    );
    let map = index.render_repo_map(None, None);
    assert!(map.contains("catalog.go (go)"));
    assert!(map.contains("type Item (line 1)"));
    assert!(map.contains("fn Name (line 2)"));
    assert!(map.contains("const DefaultName (line 3)"));
    assert!(!map.contains("Generated"));

    let references = index.find_references("DefaultName", 1);
    assert_eq!(references.len(), 1);
    assert_eq!(references[0].path, path);
    assert_eq!(references[0].line, 2);
    assert!(index.find_references("Item::Name", 10).is_empty());
    let oversized = "a".repeat(MAX_IDENTIFIER_LEN + 1);
    assert!(index.find_references(&oversized, 10).is_empty());
    assert!(!looks_like_identifier(&oversized));
    assert!(looks_like_identifier(&oversized[1..]));

    fs::write(&path, source.repeat(2)).unwrap();
    let relative = PathBuf::from("catalog.go");
    index.refresh_paths([relative.clone()]);
    assert!(index.list_file_symbols(&relative, 8).is_empty());
    assert!(index.render_repo_map(None, None).is_empty());

    assert_eq!(symbol_emoji("other"), "sym");
    assert_eq!(language_for_ext(Path::new("README.md")), "text");
    assert!(!should_skip_dir(Path::new("/")));
    assert!(!looks_like_identifier(""));
    assert!(!looks_like_identifier("1abc"));
    assert!(open_workspace(&root.join("missing")).is_none());
    fs::write(root.join("extra.rs"), "fn extra() {}").unwrap();
    assert_eq!(
        collect_source_files(&open_workspace(&root.canonicalize().unwrap()).unwrap(), 1).len(),
        1
    );
}

/// The repository map and references, to compare an index with a fresh scan.
fn answers(index: &mut CodeIndex) -> (String, Vec<ReferenceHit>) {
    (
        index.render_repo_map(None, None),
        index.find_references("shared", 100),
    )
}

#[test]
fn a_refresh_reads_only_new_or_changed_files_and_answers_as_a_fresh_scan_does() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for name in ["a", "b", "c", "d"] {
        fs::write(
            root.join(format!("{name}.rs")),
            format!("fn {name}() {{ shared(); }}\n"),
        )
        .unwrap();
    }
    let mut index = CodeIndex::new(root, CodeIndexConfig::default());
    assert_eq!(index.refresh_full().files_read, 4);
    let unchanged = index.refresh_full();
    assert_eq!((unchanged.files_read, unchanged.files_indexed), (0, 4));
    assert_eq!(index.last_stats(), &unchanged);

    // A new size; the same size with a new time; an added file; a removed file.
    fs::write(
        root.join("a.rs"),
        "fn grown() { shared(); }\nfn more() {}\n",
    )
    .unwrap();
    let same_size = root.join("b.rs");
    fs::write(&same_size, "fn e() { shared(); }\n").unwrap();
    fs::File::options()
        .write(true)
        .open(&same_size)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    fs::write(root.join("f.rs"), "fn f() {}\n").unwrap();
    fs::remove_file(root.join("c.rs")).unwrap();
    fs::write(root.join("d.rs"), b"fn d() { shared(); }\xff\n").unwrap();
    let changed = index.refresh_full();
    assert_eq!((changed.files_read, changed.files_indexed), (4, 3));

    let mut fresh = CodeIndex::new(root, CodeIndexConfig::default());
    fresh.refresh_full();
    let (map, references) = answers(&mut index);
    assert_eq!((map.clone(), references), answers(&mut fresh));
    for name in ["grown", "more", "fn e ", "fn f "] {
        assert!(map.contains(name), "{name} in {map}");
    }
    for gone in ["c.rs", "d.rs", "fn b "] {
        assert!(!map.contains(gone), "{gone} in {map}");
    }
}

#[test]
fn with_listing_stamp_replaces_read_stamp_with_listing_stamp() {
    let temp = tempfile::tempdir().expect("tempdir");
    let file_path = temp.path().join("a.rs");
    fs::write(&file_path, "fn a() {}\n").expect("write a.rs");
    let root = open_workspace(&temp.path().canonicalize().unwrap()).unwrap();
    let indexed = index_file(Path::new("a.rs"), &root, 4096).expect("index file");
    let size = fs::metadata(&file_path).unwrap().len() as usize;
    assert!(index_file(Path::new("a.rs"), &root, size).is_some());
    assert!(index_file(Path::new("a.rs"), &root, size - 1).is_none());
    let older = Stamp {
        len: 1,
        modified: SystemTime::UNIX_EPOCH,
    };
    assert_ne!(indexed.stamp, Some(older));
    assert_eq!(
        with_listing_stamp(indexed.clone(), Some(older)).stamp,
        Some(older)
    );
    assert_eq!(with_listing_stamp(indexed, None).stamp, None);
}
