// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Equivalence, parallel-traversal, and edge-case tests for `code_index`.

use regex::Regex;

use super::*;

const RUST_REF_SPECS: &[(&str, &str)] = &[
    (
        "function",
        r"^\s*(?:pub\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)",
    ),
    (
        "struct",
        r"^\s*(?:pub\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)",
    ),
    ("enum", r"^\s*(?:pub\s+)?enum\s+([A-Za-z_][A-Za-z0-9_]*)"),
    ("trait", r"^\s*(?:pub\s+)?trait\s+([A-Za-z_][A-Za-z0-9_]*)"),
    ("const", r"^\s*(?:pub\s+)?const\s+([A-Za-z_][A-Za-z0-9_]*)"),
];

const PYTHON_REF_SPECS: &[(&str, &str)] = &[
    ("function", r"^\s*def\s+([A-Za-z_][A-Za-z0-9_]*)\s*\("),
    ("class", r"^\s*class\s+([A-Za-z_][A-Za-z0-9_]*)"),
];

const JS_TS_REF_SPECS: &[(&str, &str)] = &[
    (
        "function",
        r"^\s*(?:export\s+)?function\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(",
    ),
    (
        "class",
        r"^\s*(?:export\s+)?class\s+([A-Za-z_][A-Za-z0-9_]*)",
    ),
    (
        "const",
        r"^\s*(?:export\s+)?const\s+([A-Za-z_][A-Za-z0-9_]*)\s*=",
    ),
    (
        "interface",
        r"^\s*(?:export\s+)?interface\s+([A-Za-z_][A-Za-z0-9_]*)",
    ),
    (
        "type",
        r"^\s*(?:export\s+)?type\s+([A-Za-z_][A-Za-z0-9_]*)\s*=",
    ),
];

const GO_REF_SPECS: &[(&str, &str)] = &[
    (
        "function",
        r"^\s*func\s+(?:\([^)]+\)\s*)?([A-Za-z_][A-Za-z0-9_]*)\s*\(",
    ),
    ("type", r"^\s*type\s+([A-Za-z_][A-Za-z0-9_]*)\s+"),
    ("const", r"^\s*const\s+([A-Za-z_][A-Za-z0-9_]*)"),
];

const ADVERSARIAL_CASES: &[(&str, &str)] = &[
    (
        "edge.rs",
        concat!(
            "\n",
            "   \t\u{00a0}pub\tasync\tfn\tspaced_fn() {}\n",
            "pub async struct NotMatched {}\n",
            "pub(crate) fn scoped_not_matched() {}\n",
            "pub pub fn double_pub() {}\n",
            "pub \n",
            "async fn bare_async() {}\n",
            "async struct bad_async_struct {}\n",
            "fn _under123() {}\n",
            "fn 1invalid() {}\n",
            "fn_not_kw() {}\n",
            "pub struct Alpha;\n",
            "enum Beta { X }\n",
            "pub trait Gamma {}\n",
            "const DELTA: usize = 1;\n",
            "pub fn unicode_tailé() {}\n",
            "// pub fn commented() {}\n",
            "let x = 1;\n",
        ),
    ),
    (
        "edge.py",
        concat!(
            "def ok(a):\n",
            "  def   spaced (b):\n",
            "def missing_paren:\n",
            "def 9bad():\n",
            "default = 1\n",
            "class Plain:\n",
            "\tclass Sub(Base):\n",
            "class Bare\n",
            "return 0\n",
        ),
    ),
    (
        "edge.ts",
        concat!(
            "export function f1(x) {}\n",
            "function f2 (x) {}\n",
            "export function generic<T>() {}\n",
            "export class C1 {}\n",
            "class C2\n",
            "export const K1 = 1;\n",
            "const K2=2;\n",
            "export const Typed: number = 3;\n",
            "export interface I1 {}\n",
            "interface I2\n",
            "export type T1 = string;\n",
            "type T2=number;\n",
            "export type Generic<T> = T;\n",
            "export \n",
            "export export function dup() {}\n",
            "continue;\n",
            "other;\n",
        ),
    ),
    (
        "edge.go",
        concat!(
            "func Top() {}\n",
            "func (r *Recv) Method (x int) {}\n",
            "func (r Recv)Tight() {}\n",
            "func () EmptyRecv() {}\n",
            "func (unclosed Bad() {}\n",
            "func NotCall {}\n",
            "type Alias int\n",
            "type NoTrail\n",
            "const C1 = 1\n",
            "const C2\n",
            "var ignored = 0\n",
        ),
    ),
    ("edge.java", "public class Ignored {}\n"),
];

fn reference_regex_extract(path: &Path, content: &str) -> Vec<SymbolInfo> {
    let specs = match language_for_ext(path) {
        "rust" => RUST_REF_SPECS,
        "python" => PYTHON_REF_SPECS,
        "javascript" | "typescript" => JS_TS_REF_SPECS,
        "go" => GO_REF_SPECS,
        _ => &[],
    };
    let compiled: Vec<(&str, Regex)> = specs
        .iter()
        .map(|(k, p)| (*k, Regex::new(p).unwrap()))
        .collect();
    let mut out = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        for (kind, re) in &compiled {
            if let Some(m) = re.captures(line).and_then(|c| c.get(1)) {
                out.push(SymbolInfo {
                    name: m.as_str().to_string(),
                    kind: (*kind).to_string(),
                    line: idx + 1,
                });
            }
        }
    }
    out
}

fn build_mixed_tree(root: &Path) {
    // Flat directory exceeding FILE_BATCH_SIZE (16) to exercise FileBatch offload.
    for i in 0..24 {
        fs::write(
            root.join(format!("flat_{i:02}.rs")),
            format!("pub fn flat_fn_{i}() {{ shared_token(); }}\n"),
        )
        .expect("write flat file");
    }
    for pkg in 0..3 {
        let leaf = root
            .join(format!("pkg_{pkg}"))
            .join("mod_a")
            .join("src")
            .join("internal")
            .join("impls");
        fs::create_dir_all(&leaf).expect("create nested dirs");
        fs::write(
            leaf.join("item.rs"),
            format!("pub struct Nested_{pkg};\npub fn nested_{pkg}() {{ shared_token(); }}\n"),
        )
        .expect("write nested file");
    }
    fs::write(root.join("oversized.rs"), "pub fn big() {}\n".repeat(400)).expect("write oversized");
    fs::write(root.join("README.md"), "# non-source file\n").expect("write readme");
    fs::create_dir_all(root.join("node_modules/pkg")).expect("create skipped dir");
    fs::write(root.join("node_modules/pkg/skip.js"), "function skip() {}").expect("write skipped");
}

#[test]
fn fast_symbol_parser_matches_regex_reference_on_adversarial_corpus() {
    for (file, src) in ADVERSARIAL_CASES {
        let path = Path::new(file);
        assert_eq!(
            extract_symbols(path, src),
            reference_regex_extract(path, src),
            "mismatch for {file}"
        );
    }
}

#[test]
fn fast_symbol_parser_matches_regex_reference_on_real_crate_sources() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src_dir = manifest_dir.join("src").join("code_index");
    let mut checked = 0usize;
    for entry in fs::read_dir(&src_dir).expect("read code_index dir") {
        let path = entry.expect("dir entry").path();
        if is_indexable_source_path(&path) {
            let content = fs::read_to_string(&path).expect("read source file");
            assert_eq!(
                extract_symbols(&path, &content),
                reference_regex_extract(&path, &content),
                "mismatch on {}",
                path.display()
            );
            checked += 1;
        }
    }
    assert!(checked >= 3);
}

#[test]
fn parallel_deep_tree_and_flat_batch_indexing_match_exact_results_and_caps() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    build_mixed_tree(root);

    let mut index = CodeIndex::new(
        root,
        CodeIndexConfig {
            max_file_bytes: 4096,
            ..CodeIndexConfig::default()
        },
    );
    let cold = index.refresh_full();
    assert_eq!(cold.files_scanned, 28);
    assert_eq!(cold.files_read, 28);
    assert_eq!(cold.files_indexed, 27);
    assert_eq!(cold.symbols_indexed, 24 + 6);

    let warm = index.refresh_full();
    assert_eq!(warm.files_scanned, 28);
    assert_eq!(warm.files_read, 1);
    assert_eq!(warm.files_indexed, 27);

    assert_eq!(
        index.list_file_symbols(Path::new("./flat_00.rs"), 4).len(),
        1
    );
    assert_eq!(
        index
            .list_file_symbols(Path::new("./pkg_0/mod_a/src/internal/impls/item.rs"), 4)
            .len(),
        2
    );

    let mut tiny_cap = CodeIndex::new(
        root,
        CodeIndexConfig {
            max_indexed_files: 3,
            max_file_bytes: 4096,
            ..CodeIndexConfig::default()
        },
    );
    assert_eq!(tiny_cap.refresh_full().files_scanned, 3);
}

#[test]
fn pinned_traversal_helpers_cover_curdir_caps_and_missing_child() {
    let tmp = tempfile::tempdir().expect("tempdir");
    build_mixed_tree(tmp.path());
    let pinned = open_workspace(&tmp.path().canonicalize().unwrap()).unwrap();
    assert!(checked_directories(&pinned, Path::new("./pkg_0")).is_some());
    assert_eq!(collect_source_files(&pinned, 26).len(), 26);
    assert_eq!(collect_source_files(&pinned, 100).len(), 28);
    let mut missing_out = Vec::new();
    pinned_fs::collect_child_dirs(
        &pinned,
        Path::new(""),
        &[std::ffi::OsString::from("missing")],
        4,
        &mut missing_out,
    );
    assert!(missing_out.is_empty());
    assert!(scan::exercise_missing_child_open(&pinned));
}

#[test]
fn parallel_workers_stop_cleanly_when_subdir_tree_exceeds_max_indexed_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    for dir_idx in 0..10 {
        let sub = root.join(format!("dir_{dir_idx:02}")).join("nested");
        fs::create_dir_all(&sub).expect("create sub");
        for file_idx in 0..8 {
            fs::write(
                sub.join(format!("f_{file_idx:02}.rs")),
                format!("pub fn f_{dir_idx}_{file_idx}() {{}}\n"),
            )
            .expect("write sub file");
        }
    }
    let mut capped = CodeIndex::new(
        root,
        CodeIndexConfig {
            max_indexed_files: 20,
            ..CodeIndexConfig::default()
        },
    );
    let stats = capped.refresh_full();
    assert_eq!(stats.files_scanned, 20);
    assert_eq!(stats.files_indexed, 20);
    assert_eq!(stats.symbols_indexed, 20);

    // Small cap on a subdir-only tree exercises the single-worker queue path.
    let mut single_worker = CodeIndex::new(
        root,
        CodeIndexConfig {
            max_indexed_files: 3,
            ..CodeIndexConfig::default()
        },
    );
    assert_eq!(single_worker.refresh_full().files_scanned, 3);
}

#[test]
fn find_references_handles_crlf_duplicates_truncation_and_zero_limit() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let long_tail = "x".repeat(220);
    let src = format!(
        "fn target() {{}}\r\n\
         let not_target = 1;\r\n\
         let a = target() + target(); // {long_tail}\r\n\
         let last = target"
    );
    fs::write(tmp.path().join("crlf.rs"), src).expect("write crlf.rs");
    let mut index = CodeIndex::new(tmp.path(), CodeIndexConfig::default());
    index.refresh_full();

    assert!(index.find_references("target", 0).is_empty());
    let hits = index.find_references("target", 10);
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].line, 1);
    assert_eq!(hits[0].snippet, "fn target() {}");
    assert_eq!(hits[1].line, 3);
    assert!(hits[1].snippet.ends_with("..."));
    assert_eq!(hits[1].snippet.chars().count(), 183);
    assert_eq!(hits[2].line, 4);
    assert_eq!(hits[2].snippet, "let last = target");
}

#[test]
fn render_repo_map_truncates_output_over_prompt_budget_and_handles_missing_stamp() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for i in 0..45 {
        let long_name = format!("very_long_symbol_identifier_name_segment_{i:02}_abcdefghij");
        let body: String = (0..14)
            .map(|j| format!("pub fn {long_name}_{j:02}() {{}}\n"))
            .collect();
        fs::write(tmp.path().join(format!("mod_{i:02}.rs")), body).expect("write mod file");
    }
    let mut index = CodeIndex::new(tmp.path(), CodeIndexConfig::default());
    index.refresh_full();

    let map = index.render_repo_map(Some(45), Some(600));
    assert!(map.ends_with("..."));
    assert_eq!(map.chars().count(), 7_503);

    // Sub-selection when total indexed files exceeds max_files.
    let partial = index.render_repo_map(Some(5), Some(100));
    assert_eq!(
        partial
            .lines()
            .filter(|line| line.starts_with("- "))
            .count(),
        5
    );

    // Clone clears internal SeenFlag and missing stamp forces a re-read on next refresh.
    let mut cloned = index.clone();
    if let Some(entry) = cloned.files.get_mut(Path::new("mod_00.rs")) {
        entry.stamp = None;
    }
    let refreshed = cloned.refresh_full();
    assert_eq!(refreshed.files_read, 1);
    assert_eq!(refreshed.files_indexed, 45);
}
