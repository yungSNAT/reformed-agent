// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Every tool that starts a program goes through one launcher
//! (`hermes_environments::launcher::ProgramLauncher`). Production code in the
//! affected crates must not construct a process command on its own.

use std::fs;
use std::path::{Path, PathBuf};

use syn::visit::{self, Visit};

const LAUNCHER_PATH: &str = "crates/hermes-environments/src/launcher.rs";
const SCAN_ROOTS: &[&str] = &[
    "crates/hermes-tools/src",
    "crates/hermes-environments/src",
    "crates/hermes-cron/src",
];
const PROGRAM_TOOL_FILES: &[&str] = &[
    "crates/hermes-environments/src/docker.rs",
    "crates/hermes-environments/src/local.rs",
    "crates/hermes-environments/src/local/env_shell.rs",
    "crates/hermes-environments/src/local/macos_pty.rs",
    "crates/hermes-environments/src/shell.rs",
    "crates/hermes-environments/src/singularity.rs",
    "crates/hermes-environments/src/singularity/env_guard.rs",
    "crates/hermes-environments/src/ssh.rs",
    "crates/hermes-tools/src/backends/code_execution.rs",
    "crates/hermes-tools/src/backends/computer_use.rs",
    "crates/hermes-tools/src/backends/tts.rs",
    "crates/hermes-tools/src/backends/video.rs",
    "crates/hermes-tools/src/git_checkpoint/limits.rs",
    "crates/hermes-tools/src/git_hook_approval/inspect.rs",
    "crates/hermes-tools/src/teams_pipeline.rs",
    "crates/hermes-tools/src/terminal_requirements.rs",
    "crates/hermes-tools/src/tools/ultra_features.rs",
    "crates/hermes-cron/src/runner.rs",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn repo_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn is_test_only_path(relative: &str) -> bool {
    let path = Path::new(relative);
    if path
        .components()
        .any(|component| component.as_os_str() == "tests")
    {
        return true;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    name == "tests.rs"
        || name == "test_env.rs"
        || name.starts_with("tests_")
        || name.ends_with("_tests.rs")
        || name.ends_with("_test.rs")
        || name.contains("coverage_gen")
}

fn collect_rust_files(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|err| panic!("read {}: {err}", dir.display()));
    for entry in entries {
        let path = entry
            .unwrap_or_else(|err| panic!("read entry in {}: {err}", dir.display()))
            .path();
        if path.is_dir() {
            collect_rust_files(root, &path, files);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs")
            && !is_test_only_path(&repo_relative(root, &path))
        {
            files.push(path);
        }
    }
}

fn meta_requires_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) => {
            let Ok(args) = list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            ) else {
                return false;
            };
            if list.path.is_ident("all") {
                args.iter().any(meta_requires_test)
            } else if list.path.is_ident("any") {
                !args.is_empty() && args.iter().all(meta_requires_test)
            } else {
                false
            }
        }
        syn::Meta::NameValue(_) => false,
    }
}

fn attrs_require_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Meta>()
                .ok()
                .as_ref()
                .is_some_and(meta_requires_test)
    })
}

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    use syn::Item;
    match item {
        Item::Const(item) => &item.attrs,
        Item::Enum(item) => &item.attrs,
        Item::ExternCrate(item) => &item.attrs,
        Item::Fn(item) => &item.attrs,
        Item::ForeignMod(item) => &item.attrs,
        Item::Impl(item) => &item.attrs,
        Item::Macro(item) => &item.attrs,
        Item::Mod(item) => &item.attrs,
        Item::Static(item) => &item.attrs,
        Item::Struct(item) => &item.attrs,
        Item::Trait(item) => &item.attrs,
        Item::TraitAlias(item) => &item.attrs,
        Item::Type(item) => &item.attrs,
        Item::Union(item) => &item.attrs,
        Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

fn impl_item_attrs(item: &syn::ImplItem) -> &[syn::Attribute] {
    use syn::ImplItem;
    match item {
        ImplItem::Const(item) => &item.attrs,
        ImplItem::Fn(item) => &item.attrs,
        ImplItem::Type(item) => &item.attrs,
        ImplItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn trait_item_attrs(item: &syn::TraitItem) -> &[syn::Attribute] {
    use syn::TraitItem;
    match item {
        TraitItem::Const(item) => &item.attrs,
        TraitItem::Fn(item) => &item.attrs,
        TraitItem::Type(item) => &item.attrs,
        TraitItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn stmt_requires_test(stmt: &syn::Stmt) -> bool {
    match stmt {
        syn::Stmt::Local(stmt) => attrs_require_test(&stmt.attrs),
        syn::Stmt::Item(item) => attrs_require_test(item_attrs(item)),
        syn::Stmt::Macro(stmt) => attrs_require_test(&stmt.attrs),
        syn::Stmt::Expr(_, _) => false,
    }
}

#[derive(Default)]
struct CommandNewFinder {
    hits: Vec<String>,
}

impl CommandNewFinder {
    fn record(&mut self, call: &syn::ExprCall) {
        let syn::Expr::Path(path) = &*call.func else {
            return;
        };
        let segments: Vec<String> = path
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        let Some(last) = segments.last() else {
            return;
        };
        let previous = segments.len().checked_sub(2).map(|index| &segments[index]);
        if last == "new" && previous.is_some_and(|name| name.ends_with("Command")) {
            self.hits.push("Command::new".to_owned());
        }
    }
}

impl<'ast> Visit<'ast> for CommandNewFinder {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if attrs_require_test(item_attrs(item)) {
            return;
        }
        visit::visit_item(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        if attrs_require_test(impl_item_attrs(item)) {
            return;
        }
        visit::visit_impl_item(self, item);
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        if attrs_require_test(trait_item_attrs(item)) {
            return;
        }
        visit::visit_trait_item(self, item);
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        if stmt_requires_test(stmt) {
            return;
        }
        visit::visit_stmt(self, stmt);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        self.record(call);
        visit::visit_expr_call(self, call);
    }
}

fn command_construction_hits(relative: &str, source: &str) -> Vec<String> {
    let file = syn::parse_file(source).unwrap_or_else(|err| panic!("parse {relative}: {err}"));
    let mut finder = CommandNewFinder::default();
    finder.visit_file(&file);
    finder.hits
}

#[test]
fn every_program_tool_uses_launcher() {
    let root = repo_root();
    let mut files = Vec::new();
    for dir in SCAN_ROOTS {
        collect_rust_files(&root, &root.join(dir), &mut files);
    }
    assert!(!files.is_empty(), "launcher scan found no source files");

    let mut violations = Vec::new();
    let mut launcher_uses = 0;
    for path in files {
        let relative = repo_relative(&root, &path);
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        let hits = command_construction_hits(&relative, &source);
        if relative == LAUNCHER_PATH {
            launcher_uses += hits.len();
            continue;
        }
        for hit in hits {
            violations.push(format!("{relative}: {hit}"));
        }
    }
    assert!(
        launcher_uses > 0,
        "{LAUNCHER_PATH} must construct the commands it starts"
    );
    assert!(
        violations.is_empty(),
        "program-starting code bypasses ProgramLauncher:\n{}",
        violations.join("\n")
    );

    for relative in PROGRAM_TOOL_FILES {
        let source = fs::read_to_string(root.join(relative))
            .unwrap_or_else(|err| panic!("read {relative}: {err}"));
        assert!(
            source.contains("ProgramLauncher"),
            "{relative} must start programs through ProgramLauncher"
        );
    }

    let launcher = fs::read_to_string(root.join(LAUNCHER_PATH)).expect("read launcher");
    for needle in [
        "pub struct ProgramLauncher",
        "process_tree::spawn",
        "kill_on_drop(true)",
        "suppress_windows_console",
    ] {
        assert!(
            launcher.contains(needle),
            "{LAUNCHER_PATH} must keep `{needle}`"
        );
    }
}
