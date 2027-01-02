// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Relative paths in a tool call, read from a session's own folder.
//!
//! One process can hold sessions for several folders at once, so neither the
//! process folder nor `TERMINAL_CWD` can stand for all of them. The caller
//! rewrites the call instead, before policy and the write guard judge it.

use std::path::Path;

use serde_json::Value;

/// How a tool names the place it works in.
enum PathParam {
    /// A file the call must name.
    Required(&'static str),
    /// A folder or file that is the working folder when the call leaves it out.
    OrCwd(&'static str),
}

fn path_param(tool: &str) -> Option<PathParam> {
    match tool {
        "read_file" | "write_file" | "patch" | "ultra-feature-2" => {
            Some(PathParam::Required("path"))
        }
        "search_files" | "ultra-feature-5" | "ultra-feature-6" | "ultra-feature-9" => {
            Some(PathParam::OrCwd("path"))
        }
        "project_facts" | "project_tree" => Some(PathParam::OrCwd("cwd")),
        _ => None,
    }
}

/// `path` under `cwd`, or None when it does not depend on the working folder:
/// it is empty, starts at a root or is in a home folder.
fn under(path: &str, cwd: &Path) -> Option<String> {
    if path.is_empty() || path.starts_with('~') || Path::new(path).has_root() {
        return None;
    }
    Some(cwd.join(path).to_string_lossy().into_owned())
}

/// Makes the relative paths in a `tool` call absolute under `cwd`. Other
/// paths, and tools that take none, are left as they are.
pub fn resolve_call_paths(tool: &str, params: &mut Value, cwd: &Path) {
    let (Some(param), Some(args)) = (path_param(tool), params.as_object_mut()) else {
        return;
    };
    let (PathParam::Required(key) | PathParam::OrCwd(key)) = param;
    match args.get(key).and_then(Value::as_str) {
        Some(path) => {
            if let Some(absolute) = under(path, cwd) {
                args.insert(key.into(), absolute.into());
            }
        }
        None if matches!(param, PathParam::OrCwd(_)) => {
            args.insert(key.into(), cwd.to_string_lossy().into());
        }
        None => {}
    }
    if tool == "patch" {
        if let Some(body) = args.get("patch").and_then(Value::as_str) {
            let body = crate::v4a_patch::map_header_paths(body, |path| under(path, cwd));
            args.insert("patch".into(), body.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn resolved(tool: &str, mut params: Value, cwd: &Path) -> Value {
        resolve_call_paths(tool, &mut params, cwd);
        params
    }

    #[test]
    fn relative_paths_start_at_the_session_folder() {
        let folder = tempfile::tempdir().expect("tempdir");
        let cwd = folder.path();
        let note = cwd.join("sub/note.txt");
        for tool in [
            "read_file",
            "write_file",
            "patch",
            "search_files",
            "ultra-feature-2",
            "ultra-feature-5",
            "ultra-feature-6",
            "ultra-feature-9",
        ] {
            let params = resolved(tool, json!({"path": "sub/note.txt", "limit": 3}), cwd);
            assert_eq!(params, json!({"path": note, "limit": 3}), "{tool}");
        }
        for tool in ["project_facts", "project_tree"] {
            let params = resolved(tool, json!({"cwd": "sub/note.txt"}), cwd);
            assert_eq!(params, json!({"cwd": note}), "{tool}");
        }
    }

    #[test]
    fn a_search_without_a_path_uses_the_session_folder() {
        let folder = tempfile::tempdir().expect("tempdir");
        let cwd = folder.path();
        for tool in [
            "search_files",
            "ultra-feature-5",
            "ultra-feature-6",
            "ultra-feature-9",
        ] {
            assert_eq!(resolved(tool, json!({}), cwd), json!({"path": cwd}));
        }
        for tool in ["project_facts", "project_tree"] {
            assert_eq!(resolved(tool, json!({}), cwd), json!({"cwd": cwd}));
        }
        // These report the missing path themselves.
        for tool in ["read_file", "write_file", "patch", "ultra-feature-2"] {
            assert_eq!(resolved(tool, json!({}), cwd), json!({}), "{tool}");
        }
    }

    #[test]
    fn rooted_home_and_empty_paths_and_other_tools_are_unchanged() {
        let folder = tempfile::tempdir().expect("tempdir");
        let absolute = folder.path().join("a.txt");
        let absolute = absolute.to_str().expect("UTF-8 temp folder");
        for path in [absolute, "/tmp/a.txt", "~/a.txt", "~", ""] {
            let params = json!({"path": path});
            assert_eq!(
                resolved("read_file", params.clone(), Path::new("/elsewhere")),
                params
            );
        }
        let params = json!({"path": "a.txt", "patch": "*** Delete File: a.txt"});
        for tool in ["ultra-feature-12", "terminal"] {
            assert_eq!(resolved(tool, params.clone(), folder.path()), params);
        }
        assert_eq!(
            resolved("write_file", params.clone(), folder.path())["patch"],
            params["patch"]
        );
    }

    #[test]
    fn patch_headers_start_at_the_session_folder() {
        let folder = tempfile::tempdir().expect("tempdir");
        let at = |name: &str| folder.path().join(name).display().to_string();
        let params = resolved(
            "patch",
            json!({"patch": "*** Begin Patch\n*** Delete File: a.txt\n*** End Patch"}),
            folder.path(),
        );
        assert_eq!(
            params["patch"],
            format!(
                "*** Begin Patch\n*** Delete File: {}\n*** End Patch",
                at("a.txt")
            )
        );
    }
}
