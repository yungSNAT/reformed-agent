// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Keeps the `cwd` parameter of workspace RPC methods inside the configured workspace root.

use std::path::{Path, PathBuf};

use serde_json::Value;

const OUTSIDE_ROOT: &str = "cwd must stay within the configured workspace root";

pub(crate) fn canonical_root(root: PathBuf) -> PathBuf {
    std::fs::canonicalize(&root).unwrap_or(root)
}

/// `HERMES_HTTP_WORKSPACE_ROOT`, or the folder the server was started in.
pub(crate) fn default_workspace_root() -> PathBuf {
    let root = std::env::var_os("HERMES_HTTP_WORKSPACE_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    canonical_root(root)
}

/// Whether `raw` is a Windows network or device path. Opening one can reach another machine, so it
/// is refused before any file system call.
///
/// `\\?\C:\` in backslashes names a local drive and is taken literally. Windows normalises the
/// other spellings, which can lead out of the drive.
fn is_network_or_device_path(raw: &str) -> bool {
    let text = raw.replace('/', "\\");
    let literal_drive = raw.strip_prefix(r"\\?\").is_some_and(
        |rest| matches!(rest.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic()),
    );
    (text.starts_with(r"\\") || text.starts_with(r"\??\")) && !literal_drive
}

pub(crate) fn resolve_rpc_cwd(
    params: &Value,
    workspace_root: &Path,
) -> Result<PathBuf, &'static str> {
    let root =
        std::fs::canonicalize(workspace_root).map_err(|_| "workspace root is unavailable")?;
    let Some(raw) = crate::rpc_param_str(params, "cwd") else {
        return Ok(root);
    };
    if is_network_or_device_path(&raw) {
        return Err(OUTSIDE_ROOT);
    }
    // Joining an absolute path replaces the root, so the check below covers both forms.
    let canonical = std::fs::canonicalize(root.join(&raw)).map_err(|_| OUTSIDE_ROOT)?;
    if !canonical.starts_with(&root) {
        return Err(OUTSIDE_ROOT);
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{exec_rpc, HttpServerState, RpcRequest};
    use axum::extract::State;
    use axum::Json;
    use hermes_config::GatewayConfig;
    use serde_json::json;

    /// A project folder holding a `workspace` root with a `sub` folder, and an `outside` folder.
    fn project() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]\nname='p'\n").unwrap();
        (tmp, root)
    }

    #[test]
    fn cwd_stays_within_the_workspace_root() {
        let (tmp, root) = project();
        let canon_root = std::fs::canonicalize(&root).unwrap();
        let canon_sub = canon_root.join("sub");
        assert_eq!(canonical_root(root.clone()), canon_root);
        for (params, expected) in [
            (json!({}), &canon_root),
            (json!({ "cwd": "sub" }), &canon_sub),
            (json!({ "cwd": root.join("sub") }), &canon_sub),
            (json!({ "cwd": canon_sub }), &canon_sub),
        ] {
            assert_eq!(resolve_rpc_cwd(&params, &root).as_ref(), Ok(expected));
        }
        for cwd in [
            json!(tmp.path().join("outside")),
            json!("../outside"),
            json!("missing"),
            json!(r"\\server\share"),
        ] {
            let params = json!({ "cwd": cwd });
            assert_eq!(
                resolve_rpc_cwd(&params, &root),
                Err(OUTSIDE_ROOT),
                "{params}"
            );
        }
        assert_eq!(
            resolve_rpc_cwd(&json!({}), &tmp.path().join("missing")),
            Err("workspace root is unavailable")
        );
    }

    #[test]
    fn network_and_device_paths_are_recognised_in_every_spelling() {
        for refused in [
            r"\\server\share",
            "//server/share",
            r"\\.\pipe\x",
            r"\??\C:\work",
            r"\\??\C:\work",
            r"\\?\UNC\server\share",
            r"\\?\1:\work",
            "//?/C:/../UNC/server/share",
            r"\\?/C:\..\UNC\server\share",
        ] {
            assert!(is_network_or_device_path(refused), "{refused}");
        }
        for local in ["sub", "/srv/work", r"C:\work", "C:/work", r"\\?\C:\work"] {
            assert!(!is_network_or_device_path(local), "{local}");
        }
    }

    async fn call(state: &HttpServerState, method: &str, cwd: &str) -> Value {
        let request: RpcRequest = serde_json::from_value(json!({
            "id": 1, "method": method, "params": { "cwd": cwd }
        }))
        .unwrap();
        let Json(response) = exec_rpc(State(state.clone()), Json(request)).await;
        serde_json::to_value(response).unwrap()
    }

    #[tokio::test]
    async fn every_workspace_method_refuses_a_cwd_outside_the_root() {
        let (tmp, root) = project();
        let config = GatewayConfig {
            home_dir: Some(tmp.path().join("home").to_string_lossy().into_owned()),
            ..GatewayConfig::default()
        };
        let state = HttpServerState::build(config)
            .await
            .unwrap()
            .with_workspace_root(&root);
        for method in [
            "project.facts",
            "project.tree",
            "verification.status",
            "harness.autonomy",
        ] {
            let refused = call(&state, method, "../outside").await;
            assert_eq!(refused["error"]["code"], 4032, "{method}: {refused}");
            assert_eq!(refused["error"]["message"], OUTSIDE_ROOT);
            let allowed = call(&state, method, "sub").await;
            assert!(allowed.get("error").is_none(), "{method}: {allowed}");
        }
        // The project file sits above the root, so it must not be found from inside it.
        let facts = call(&state, "project.facts", "sub").await;
        assert_eq!(facts["result"]["facts"]["status"], "not_applicable");
        let tree = call(&state, "project.tree", "sub").await;
        assert_eq!(tree["result"]["tree"]["status"], "not_applicable");
    }
}
