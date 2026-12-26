// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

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
fn refresh_paths_accepts_absolute_files_in_the_canonical_workspace() {
    let (tmp, root, _, outside) = repo_with_outside_source("lib.rs", "fn outside() {}\n");
    let alias = tmp.path().join("outside/../repo");
    let file = fs::canonicalize(&root).unwrap().join("lib.rs");
    fs::write(&file, "pub fn inside() {}\n").unwrap();
    let mut index = CodeIndex::new(&alias, CodeIndexConfig::default());
    index.refresh_paths([file.clone(), alias.join("lib.rs"), outside.clone()]);
    assert_eq!(index.list_file_symbols(&file, 4).len(), 1);
    assert_eq!(index.list_file_symbols(Path::new("lib.rs"), 4).len(), 1);
    assert!(index.list_file_symbols(&outside, 4).is_empty());
    assert_eq!(index.find_references("inside", 4).len(), 1);
    let map = index.render_repo_map(None, None);
    assert_eq!(map.matches("lib.rs (rust)").count(), 1);
    assert!(!map.contains(&*file.to_string_lossy()));
    fs::remove_file(&file).unwrap();
    index.refresh_paths([file]);
    assert!(index.list_file_symbols(Path::new("lib.rs"), 4).is_empty());
}

#[test]
fn refresh_paths_traverses_only_checked_workspace_parents() {
    let (_tmp, root, _, _) = repo_with_outside_source("lib.rs", "fn outside() {}\n");
    let src = root.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(root.join("lib.rs"), "pub fn inside() {}\n").unwrap();
    let mut index = CodeIndex::new(&root, CodeIndexConfig::default());
    let valid = Path::new("src/../lib.rs");
    let missing = Path::new("missing/../lib.rs");
    let escape = Path::new("src/../../repo/lib.rs");
    index.refresh_paths([valid, missing, escape].map(Path::to_path_buf));
    assert_eq!(index.list_file_symbols(valid, 4).len(), 1);
    let plain = Path::new("lib.rs");
    index.refresh_paths([plain.to_path_buf()]);
    assert_eq!(index.find_references("inside", 4).len(), 1);
    assert!(index.list_file_symbols(missing, 4).is_empty());
    assert!(index.list_file_symbols(escape, 4).is_empty());
    fs::remove_file(root.join(plain)).unwrap();
    index.refresh_paths([plain.to_path_buf()]);
    assert!(index.list_file_symbols(valid, 4).is_empty());
    fs::write(root.join(plain), "pub fn inside() {}\n").unwrap();
    index.refresh_paths([plain.to_path_buf()]);
    assert_eq!(index.list_file_symbols(valid, 4).len(), 1);
    fs::remove_dir(&src).unwrap();
    index.refresh_paths([valid.to_path_buf()]);
    assert!(index.list_file_symbols(valid, 4).is_empty());
    assert_eq!(index.list_file_symbols(plain, 4).len(), 1);
}

#[test]
fn a_leading_dot_stays_in_the_workspace_and_a_rooted_path_is_refused() {
    let (_tmp, root, _, _) = repo_with_outside_source("lib.rs", "fn outside() {}\n");
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("lib.rs"), "pub fn inside() {}\n").unwrap();
    let mut index = CodeIndex::new(&root, CodeIndexConfig::default());
    let dotted = Path::new("./src/../lib.rs");
    index.refresh_paths([dotted.to_path_buf()]);
    assert_eq!(index.list_file_symbols(dotted, 4).len(), 1);
    assert_eq!(index.list_file_symbols(Path::new("lib.rs"), 4).len(), 1);

    let workspace = open_workspace(&root.canonicalize().unwrap()).unwrap();
    assert!(checked_directories(&workspace, Path::new("src")).is_some());
    assert!(checked_directories(&workspace, Path::new("/src")).is_none());
    assert!(in_directory(&workspace, Path::new(""), |_| Ok(())).is_some());
    assert!(in_directory(&workspace, Path::new("src/.."), |_| Ok(())).is_none());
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
fn refresh_after_workspace_removal_drops_indexed_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("repo");
    fs::create_dir_all(&root).expect("create repo");
    fs::write(root.join("lib.rs"), "fn seeded() {}\n").expect("write lib.rs");
    let mut index = CodeIndex::new(&root, CodeIndexConfig::default());
    index.refresh_full();
    assert_eq!(index.list_file_symbols(Path::new("lib.rs"), 4).len(), 1);

    fs::remove_dir_all(&root).expect("remove repo");
    // Plain symbol lookups use the existing snapshot until a refresh.
    assert_eq!(index.list_file_symbols(Path::new("lib.rs"), 4).len(), 1);
    assert_eq!(index.refresh_full(), IndexStats::default());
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
fn find_references_unicode_boundary_scan_matches_exact_identifiers() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let source = concat!(
        "run\n",
        "let runner = 1;\n",
        "let _run = 2;\n",
        "let run_2 = 3;\n",
        "call(run);\n",
        "let unicode_adj = \"庭\"; run();\n",
        "let runé = 4;\n",
        "érun();\n",
        "“run”\n",
        "run\u{301}\n",
        "\u{203f}run\n",
        "run\u{200d}\n",
    );
    fs::write(tmp.path().join("scan.rs"), source).expect("write scan.rs");

    let mut index = CodeIndex::new(tmp.path(), CodeIndexConfig::default());
    index.refresh_full();

    let lines: Vec<usize> = index
        .find_references("run", 20)
        .into_iter()
        .map(|hit| hit.line)
        .collect();
    assert_eq!(lines, vec![1, 5, 6, 9]);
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
fn a_replaced_parent_cannot_redirect_the_index_read() {
    let (_tmp, root, outside, _) = repo_with_outside_source("lib.rs", "fn outside() {}");
    let src = root.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("lib.rs"), "fn inside() {}").unwrap();
    let workspace = open_workspace(&root.canonicalize().unwrap()).unwrap();
    let relative = Path::new("src/lib.rs");
    assert!(index_file(relative, &workspace, 4096).is_some());
    fs::rename(&src, root.join("old")).unwrap();
    std::os::unix::fs::symlink(outside, &src).unwrap();
    assert!(index_file(relative, &workspace, 4096).is_none());
    assert!(collect_source_files(&workspace, 10)
        .iter()
        .all(|(path, _)| path != relative));
}

#[cfg(unix)]
#[test]
fn replacing_the_workspace_with_a_link_cannot_retarget_a_refresh() {
    let (_tmp, root, outside, _) = repo_with_outside_source("lib.rs", "fn outside() {}");
    fs::write(root.join("lib.rs"), "fn inside() {}").unwrap();
    let mut index = CodeIndex::new(&root, CodeIndexConfig::default());
    assert_eq!(index.refresh_full().files_indexed, 1);
    fs::rename(&root, root.with_file_name("old")).unwrap();
    std::os::unix::fs::symlink(outside, &root).unwrap();
    assert!(!index.same_scope(&CodeIndex::new(&root, CodeIndexConfig::default())));
    index.refresh_paths([PathBuf::from("lib.rs")]);
    assert!(index.list_file_symbols(Path::new("lib.rs"), 4).is_empty());
    assert_eq!(index.refresh_full(), IndexStats::default());
}

#[cfg(unix)]
#[test]
fn a_workspace_below_a_folder_that_cannot_be_listed_is_indexed() {
    use std::os::unix::fs::PermissionsExt as _;

    let (tmp, root, _, _) = repo_with_outside_source("lib.rs", "fn outside() {}\n");
    fs::write(root.join("lib.rs"), "fn inside() {}\n").unwrap();
    let mode = |bits| fs::set_permissions(tmp.path(), fs::Permissions::from_mode(bits)).unwrap();
    mode(0o311);
    let mut index = CodeIndex::new(&root, CodeIndexConfig::default());
    let indexed = index.refresh_full().files_indexed;
    index.refresh_paths([PathBuf::from("lib.rs")]);
    mode(0o700);
    assert_eq!(indexed, 1);
    assert_eq!(index.find_references("inside", 4).len(), 1);
}

#[cfg(unix)]
#[test]
fn refresh_paths_refuses_symlink_escaping_workspace() {
    let (_tmp, root, outside, target) =
        repo_with_outside_source("escape.rs", "pub fn escape_fn() {}\n");

    std::os::unix::fs::symlink(&target, root.join("link.rs")).expect("symlink file");
    std::os::unix::fs::symlink(&outside, root.join("linked_dir")).expect("symlink dir");
    fs::write(root.join("lib.rs"), "fn inside() {}\n").unwrap();

    let mut index = CodeIndex::new(&root, CodeIndexConfig::default());
    index.refresh_full();
    index.refresh_paths([
        PathBuf::from("link.rs"),
        PathBuf::from("linked_dir/escape.rs"),
        PathBuf::from("linked_dir/../lib.rs"),
    ]);

    assert!(index.find_references("escape_fn", 10).is_empty());
    assert!(index
        .list_file_symbols(Path::new("linked_dir/../lib.rs"), 4)
        .is_empty());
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
    fs::write(root.join("lib.rs"), "fn inside() {}\n").unwrap();
    index.refresh_paths([
        PathBuf::from("linked_dir/escape.rs"),
        PathBuf::from("linked_dir/../lib.rs"),
    ]);
    assert!(index.find_references("escape_fn", 10).is_empty());
    assert!(index
        .list_file_symbols(Path::new("linked_dir/../lib.rs"), 4)
        .is_empty());
}
