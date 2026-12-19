use std::io::Cursor;

use super::*;

fn repo_with_outside_source(
    file_name: &str,
    source: &str,
) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("repo");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&root).expect("create repo");
    fs::create_dir_all(&outside).expect("create outside");
    let outside_file = outside.join(file_name);
    fs::write(&outside_file, source).expect("write outside source");
    (tmp, root, outside, outside_file)
}

#[test]
fn refresh_paths_refuses_outside_workspace_and_non_regular_files() {
    let (_tmp, root, _outside, outside_file) =
        repo_with_outside_source("leaked.rs", "pub fn leaked_symbol() {}\n");
    fs::create_dir_all(root.join("dir_as_file.rs")).expect("create dir named .rs");

    let mut index = CodeIndex::new(&root, CodeIndexConfig::default());
    index.refresh_paths([
        PathBuf::from("README.md"),
        PathBuf::from("../outside/leaked.rs"),
        outside_file.clone(),
        PathBuf::from("dir_as_file.rs"),
    ]);

    assert!(index.find_references("leaked_symbol", 10).is_empty());
    assert!(index.list_file_symbols(&outside_file, 10).is_empty());
    assert!(index
        .list_file_symbols(Path::new("dir_as_file.rs"), 10)
        .is_empty());
}

#[test]
fn refresh_on_missing_workspace_returns_empty() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let missing = tmp.path().join("nonexistent");
    let mut index = CodeIndex::new(&missing, CodeIndexConfig::default());

    assert_eq!(index.refresh_full(), IndexStats::default());
    index.refresh_paths([PathBuf::from("lib.rs")]);
    assert!(index.list_file_symbols(Path::new("lib.rs"), 4).is_empty());
}

#[test]
fn read_bounded_utf8_rejects_toctou_growth_and_invalid_utf8() {
    assert_eq!(
        read_bounded_utf8(Cursor::new(b"fn ok() {}"), 10),
        Some("fn ok() {}".to_string())
    );
    assert_eq!(
        read_bounded_utf8(Cursor::new(b"fn grew_past_limit() {}"), 10),
        None
    );
    assert_eq!(read_bounded_utf8(Cursor::new([0xff_u8, 0xfe]), 16), None);
}

#[test]
fn find_references_ascii_boundary_scan_matches_exact_identifiers() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let source = concat!(
        "run\n",
        "let runner = 1;\n",
        "let _run = 2;\n",
        "let run_2 = 3;\n",
        "call(run);\n",
        "let unicode_adj = \"庭\"; run();\n",
    );
    fs::write(tmp.path().join("scan.rs"), source).expect("write scan.rs");

    let mut index = CodeIndex::new(tmp.path(), CodeIndexConfig::default());
    index.refresh_full();

    let lines: Vec<usize> = index
        .find_references("run", 20)
        .into_iter()
        .map(|hit| hit.line)
        .collect();
    assert_eq!(lines, vec![1, 5, 6]);
}

#[test]
fn symbols_helpers_cover_extensions_and_labels() {
    assert!(!is_indexable_source_path(Path::new("Makefile")));
    assert_eq!(language_for_ext(Path::new("Makefile")), "text");
    assert_eq!(symbol_emoji("interface"), "iface");

    let js = "export class Widget {}\nexport type Id = string;\n";
    let syms = extract_symbols(Path::new("widget.js"), js);
    let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["Widget", "Id"]);
}

#[cfg(unix)]
#[test]
fn refresh_paths_refuses_symlink_escaping_workspace() {
    let (_tmp, root, outside, target) =
        repo_with_outside_source("escape.rs", "pub fn escape_fn() {}\n");

    std::os::unix::fs::symlink(&target, root.join("link.rs")).expect("symlink file");
    std::os::unix::fs::symlink(&outside, root.join("linked_dir")).expect("symlink dir");

    let mut index = CodeIndex::new(&root, CodeIndexConfig::default());
    index.refresh_full();
    index.refresh_paths([
        PathBuf::from("link.rs"),
        PathBuf::from("linked_dir/escape.rs"),
    ]);

    assert!(index.find_references("escape_fn", 10).is_empty());
}

#[cfg(windows)]
#[test]
fn refresh_paths_refuses_junction_escaping_workspace_on_windows() {
    let (_tmp, root, outside, _target) =
        repo_with_outside_source("escape.rs", "pub fn escape_fn() {}\n");

    let link = root.join("linked_dir");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&outside)
        .status()
        .expect("run mklink /J");
    assert!(status.success(), "mklink /J failed");

    let mut index = CodeIndex::new(&root, CodeIndexConfig::default());
    index.refresh_paths([PathBuf::from("linked_dir/escape.rs")]);
    assert!(index.find_references("escape_fn", 10).is_empty());
}
