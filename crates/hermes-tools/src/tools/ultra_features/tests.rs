use super::*;

#[cfg(unix)]
use crate::test_env::with_env;

/// Drives one edit family at `path` (a relative path) to change `Thing`.
#[cfg(unix)]
async fn edit_with(
    family: &str,
    path: &str,
    state: &UltraFeatureState,
) -> Result<String, ToolError> {
    match family {
            "hash_edit" => {
                hash_edit(json!({"path": path, "old_string": "Thing", "new_string": "Other"})).await
            }
            "resolve_conflict" => {
                resolve_conflict(
                    json!({"action": "resolve", "path": path, "index": 0, "choice": "ours"}),
                )
                .await
            }
            "lsp rename_apply" => {
                lsp_inspect(json!({"action": "rename_apply", "path": path, "symbol": "Thing", "replacement": "Other"}))
                    .await
            }
            "ast replace" => {
                ast_search(json!({"action": "replace", "path": path, "pattern": "Thing", "replacement": "Other", "dry_run": false}))
                    .await
            }
            kind => {
                let payload = if kind == "file_write" {
                    json!({"path": path, "content": "planted\n"})
                } else {
                    json!({"path": path, "old_string": "Thing", "new_string": "Other"})
                };
                let created = transaction_preview(
                    json!({"action": "create", "kind": kind, "payload": payload}),
                    state,
                )
                .await?;
                let id = serde_json::from_str::<Value>(&created).unwrap()["id"]
                    .as_str()
                    .unwrap()
                    .to_string();
                transaction_preview(json!({"action": "accept", "id": id}), state).await
            }
        }
}

#[cfg(unix)]
#[test]
fn edit_tools_refuse_a_protected_file_named_by_a_relative_path() {
    // A relative path is taken against `TERMINAL_CWD`, as `write_file`
    // takes it, so `.docker/lib.rs` from a work folder at the home is
    // `~/.docker`, denied by the path rule alone.
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let target = home.join(".docker").join("lib.rs");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let original = "pub struct Thing;\n<<<<<<< ours\nleft\n=======\nright\n>>>>>>> theirs\n";

    for family in [
        "hash_edit",
        "resolve_conflict",
        "lsp rename_apply",
        "file_write",
        "content_replace",
        "ast replace",
    ] {
        fs::write(&target, original).unwrap();
        let result = with_env(
            &[
                ("HOME", Some(&home)),
                ("TERMINAL_CWD", Some(&home)),
                ("HERMES_WRITE_SAFE_ROOT", None),
            ],
            || {
                tokio::runtime::Runtime::new().unwrap().block_on(edit_with(
                    family,
                    ".docker/lib.rs",
                    &state,
                ))
            },
        );

        let err = result.expect_err(&format!("{family} wrote a protected file"));
        assert!(
            err.to_string()
                .contains("protected system or credential path"),
            "{family}: {err}"
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), original, "{family}");
    }
}

#[cfg(unix)]
#[test]
fn hash_edit_does_not_fold_a_tilde_user_path_into_another_file() {
    // `~other/..` cannot be judged, so it must not become a relative
    // path that lands on `~/.bashrc` whilst the rule looks elsewhere.
    // The home sits under the process folder for that to be reachable.
    let cwd = std::env::current_dir().unwrap();
    let home = tempfile::Builder::new()
        .prefix(".tilde-fold-test-")
        .tempdir_in(&cwd)
        .unwrap();
    let name = home
        .path()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let profile = home.path().join(".bashrc");
    fs::write(&profile, "export MADE_UP=1\n").unwrap();
    let elsewhere = tempfile::tempdir().unwrap();

    let result = with_env(
        &[
            ("HOME", Some(home.path())),
            ("TERMINAL_CWD", Some(elsewhere.path())),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || {
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(hash_edit(json!({
                    "path": format!("~other/../{name}/.bashrc"),
                    "old_string": "MADE_UP=1",
                    "new_string": "PLANTED=1"
                })))
        },
    );

    assert!(result.is_err(), "the edit applied: {result:?}");
    assert_eq!(fs::read_to_string(&profile).unwrap(), "export MADE_UP=1\n");
}

#[cfg(unix)]
#[test]
fn hash_edit_follows_a_linked_work_folder_as_write_file_does() {
    // `link/..` is where the link's target sits, not `work`, as the file
    // system resolves it and `write_file` hands it the path unfolded.
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("work");
    let vault = tmp.path().join("vault");
    fs::create_dir_all(vault.join("subdir")).unwrap();
    fs::create_dir_all(&work).unwrap();
    std::os::unix::fs::symlink(vault.join("subdir"), work.join("link")).unwrap();
    fs::write(vault.join("notes.md"), "vault one\n").unwrap();
    fs::write(work.join("notes.md"), "work one\n").unwrap();
    let terminal_cwd = work.join("link").join("..");

    with_env(
        &[
            ("TERMINAL_CWD", Some(&terminal_cwd)),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || {
            tokio::runtime::Runtime::new().unwrap().block_on(hash_edit(
                json!({"path": "notes.md", "old_string": "one", "new_string": "two"}),
            ))
        },
    )
    .unwrap();

    assert_eq!(
        fs::read_to_string(vault.join("notes.md")).unwrap(),
        "vault two\n"
    );
    assert_eq!(
        fs::read_to_string(work.join("notes.md")).unwrap(),
        "work one\n"
    );
}

#[tokio::test]
async fn github_resources_are_requested_under_the_agents_name() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/owner/repo/pulls/7"))
        .and(header("User-Agent", "reformed-agent"))
        .respond_with(ResponseTemplate::new(200).set_body_string("pull request seven"))
        .mount(&api)
        .await;
    let base = api.uri();
    let read = |spec: &'static str| github_resource_at(&base, "pulls", spec);
    assert_eq!(read("owner/repo/7").await.unwrap(), "pull request seven");
    let missing = read("owner/repo/8").await.unwrap_err().to_string();
    assert!(missing.contains("GitHub returned 404"), "{missing}");
}

#[tokio::test]
async fn hash_edit_rejects_stale_hash_and_applies_prefix_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.rs");
    fs::write(&file, "fn main() {\n    println!(\"a\");\n}\n").unwrap();
    let stale = hash_edit(
        json!({"path":file,"expected_hash":"deadbeef","old_string":"a","new_string":"b"}),
    )
    .await
    .unwrap();
    assert!(stale.contains("stale_hash"));
    let current = sha256_hex(&fs::read_to_string(&file).unwrap());
    let applied = hash_edit(json!({"path":file,"expected_hash":&current[..10],"old_string":"println!(\"a\");","new_string":"println!(\"b\");"})).await.unwrap();
    assert!(applied.contains("\"applied\":true"));
    assert!(fs::read_to_string(&file)
        .unwrap()
        .contains("println!(\"b\");"));
}

/// Tool calls in one batch run in parallel, so edits to one file must not
/// overwrite each other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_hash_edits_on_one_file_all_apply() {
    const EDITS: usize = 24;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("many.txt");
    let lines: String = (0..EDITS).map(|i| format!("line {i};\n")).collect();
    fs::write(&file, lines).unwrap();
    // Half the edits name the file through a symlinked directory.
    #[cfg(unix)]
    let other_spelling = {
        std::os::unix::fs::symlink(tmp.path(), tmp.path().join("link")).unwrap();
        tmp.path().join("link").join("many.txt")
    };
    #[cfg(not(unix))]
    let other_spelling = file.clone();

    let mut edits = tokio::task::JoinSet::new();
    for i in 0..EDITS {
        let path = if i % 2 == 0 { &file } else { &other_spelling };
        let params = json!({"path":path,"old_string":format!("line {i};"),"new_string":format!("edited {i};")});
        edits.spawn(hash_edit(params));
    }
    while let Some(result) = edits.join_next().await {
        assert!(result.unwrap().unwrap().contains("\"applied\":true"));
    }

    let content = fs::read_to_string(&file).unwrap();
    let lost: Vec<usize> = (0..EDITS)
        .filter(|i| !content.contains(&format!("edited {i};")))
        .collect();
    assert!(lost.is_empty(), "edits lost: {lost:?}\n{content}");
}

#[tokio::test]
async fn resource_reader_reads_file_and_searches_path() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let file = tmp.path().join("note.txt");
    fs::write(&file, "alpha\nbeta\nalpha again\n").unwrap();
    let read = read_resource(
        json!({"uri":format!("file://{}", file.display()),"offset":2,"limit":1}),
        &state,
    )
    .await
    .unwrap();
    assert_eq!(read, "beta");
    let search = search_resource(json!({"uri":file,"pattern":"alpha"}), &state)
        .await
        .unwrap();
    assert!(search.contains("alpha again"));
}

#[tokio::test]
async fn conflict_list_and_resolve_ours() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("conflict.txt");
    fs::write(
        &file,
        "a\n<<<<<<< ours\nleft\n=======\nright\n>>>>>>> theirs\nz\n",
    )
    .unwrap();
    let listed = resolve_conflict(json!({"action":"list","path":file}))
        .await
        .unwrap();
    assert!(listed.contains("left"));
    let resolved =
        resolve_conflict(json!({"action":"resolve","path":tmp.path(),"index":0,"choice":"ours"}))
            .await
            .unwrap();
    assert!(resolved.contains("\"resolved\":true"));
    assert_eq!(fs::read_to_string(&file).unwrap(), "a\nleft\nz\n");
}

#[tokio::test]
async fn lsp_symbols_references_and_rename_preview() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("lib.rs");
    fs::write(
        &file,
        "pub struct Thing;\nfn use_it() { let _x = Thing; }\n",
    )
    .unwrap();
    let symbols = lsp_inspect(json!({"action":"symbols","path":file}))
        .await
        .unwrap();
    assert!(symbols.contains("Thing"));
    let refs = lsp_inspect(json!({"action":"references","path":tmp.path(),"symbol":"Thing"}))
        .await
        .unwrap();
    assert!(refs.contains("use_it"));
    let preview = lsp_inspect(json!({"action":"rename_preview","path":tmp.path(),"symbol":"Thing","replacement":"BetterThing"})).await.unwrap();
    assert!(preview.contains("BetterThing"));
    assert!(fs::read_to_string(&file).unwrap().contains("Thing"));
}

#[tokio::test]
async fn transactions_accept_content_replace() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let file = tmp.path().join("a.txt");
    fs::write(&file, "hello old\n").unwrap();
    let created = transaction_preview(json!({"action":"create","kind":"content_replace","payload":{"path":file,"old_string":"old","new_string":"new"}}), &state).await.unwrap();
    let id = serde_json::from_str::<Value>(&created).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    transaction_preview(json!({"action":"accept","id":id}), &state)
        .await
        .unwrap();
    assert!(fs::read_to_string(&file).unwrap().contains("hello new"));
}

#[tokio::test]
async fn stream_rules_and_advisor_flag_unverified_claims() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let eval = stream_rule_guard(
        json!({"action":"evaluate","text":"I will implement this later"}),
        &state,
    )
    .await
    .unwrap();
    assert!(eval.contains("no-status-only-completion"));
    let advice = advisor_watch(
        json!({"transcript":"Tests passed.","objective":"ship","evidence":""}),
        &state,
    )
    .await
    .unwrap();
    assert!(advice.contains("verification_required"));
}

#[tokio::test]
async fn subagent_workspace_artifacts_are_addressable() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let created = subagent_workspace(
        json!({"action":"create","id":"worker/one","goal":"check docs"}),
        &state,
    )
    .await
    .unwrap();
    assert!(created.contains("worker-one"));
    subagent_workspace(
        json!({"action":"write","id":"worker/one","path":"result.md","content":"ok"}),
        &state,
    )
    .await
    .unwrap();
    assert_eq!(
        read_agent_resource("worker-one/result.md", &state).unwrap(),
        "ok"
    );
}

#[tokio::test]
async fn subagent_remove_deletes_only_its_own_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let victim = tmp.path().join("victim");
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("keep.txt"), "x").unwrap();
    subagent_workspace(json!({"action":"create","id":"one"}), &state)
        .await
        .unwrap();
    // The write action reaches the manifest, so its path is not to be trusted.
    let planted = json!({"id":"one","goal":"","path":victim,"branch":null,
            "git_worktree":false,"created_at":"","status":"active"});
    subagent_workspace(
        json!({"action":"write","id":"one","path":"manifest.json","content":planted.to_string()}),
        &state,
    )
    .await
    .unwrap();

    subagent_workspace(json!({"action":"remove","id":"one"}), &state)
        .await
        .unwrap();

    assert!(
        victim.join("keep.txt").exists(),
        "remove followed the manifest"
    );
    assert!(!state.agents_dir().join("one").exists());
}

/// Runs `delete` with a Hermes home whose `honcho.json` links to
/// `target(state)`, a regular file the delete would reach, and returns
/// its result with whether the target survived unchanged.
#[cfg(unix)]
fn delete_near_a_linked_store<F, Fut>(
    target: impl Fn(&UltraFeatureState) -> PathBuf,
    delete: F,
) -> (Result<String, ToolError>, bool)
where
    F: FnOnce(UltraFeatureState) -> Fut,
    Fut: std::future::Future<Output = Result<String, ToolError>>,
{
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let profile = tmp.path().join("profile");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&profile).unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    with_env(
        &[
            ("HOME", Some(&home)),
            ("HERMES_HOME", Some(&profile)),
            ("REFORMED_AGENT_HOME", None),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let target = target(&state);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            runtime.block_on(async {
                fs::write(&target, "KEY=1").unwrap();
                std::os::unix::fs::symlink(&target, profile.join("honcho.json")).unwrap();
                let result = delete(state).await;
                let kept = fs::read_to_string(&target).ok().as_deref() == Some("KEY=1");
                (result, kept)
            })
        },
    )
}

#[cfg(unix)]
#[test]
fn subagent_remove_refuses_a_workspace_holding_a_linked_store() {
    let (result, kept) = delete_near_a_linked_store(
        |state| state.agents_dir().join("one/honcho-real.json"),
        |state| async move {
            subagent_workspace(json!({"action":"create","id":"one"}), &state).await?;
            subagent_workspace(json!({"action":"remove","id":"one"}), &state).await
        },
    );
    assert!(result.is_err(), "{result:?}");
    assert!(kept, "the store's target was deleted");
}

#[cfg(unix)]
#[test]
fn kernel_reset_refuses_a_linked_store() {
    let (result, kept) = delete_near_a_linked_store(
        |state| state.kernels_dir().join("default.json"),
        |state| async move { eval_kernel(json!({"action":"reset"}), &state).await },
    );
    assert!(result.is_err(), "{result:?}");
    assert!(kept, "the store's target was deleted");
}

/// Runs `check` with a Hermes home at `<tmp>/profile`, a home at
/// `<tmp>/home` and a fresh state, on a runtime of its own.
#[cfg(unix)]
fn with_hermes_home<F, Fut>(check: F)
where
    F: FnOnce(UltraFeatureState, PathBuf) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let profile = tmp.path().join("profile");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&profile).unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    with_env(
        &[
            ("HOME", Some(&home)),
            ("HERMES_HOME", Some(&profile)),
            ("REFORMED_AGENT_HOME", None),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || {
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(check(state, profile.clone()))
        },
    );
}

#[cfg(unix)]
#[test]
fn subagent_files_are_not_written_or_read_through_a_link_out_of_the_workspace() {
    with_hermes_home(|state, profile| async move {
        subagent_workspace(json!({"action":"create","id":"x"}), &state)
            .await
            .unwrap();
        fs::write(profile.join(".env"), "KEY=1").unwrap();
        // As a committed `hh -> ../../..` lands in a worktree workspace.
        std::os::unix::fs::symlink(&profile, state.agents_dir().join("x/hh")).unwrap();

        let write = subagent_workspace(
            json!({"action":"write","id":"x","path":"hh/mem0.json","content":"{}"}),
            &state,
        )
        .await;
        assert!(write.is_err(), "{write:?}");
        assert!(!profile.join("mem0.json").exists());
        let read =
            subagent_workspace(json!({"action":"read","id":"x","path":"hh/.env"}), &state).await;
        assert!(read.is_err(), "{read:?}");
        assert!(read_agent_resource("x/hh/.env", &state).is_err());
        let search = search_resource(json!({"uri":"agent://x/hh","pattern":"KEY"}), &state).await;
        assert!(
            !search.as_ref().is_ok_and(|found| found.contains("KEY=1")),
            "{search:?}"
        );

        // A plain file in the workspace is still written and read.
        subagent_workspace(
            json!({"action":"write","id":"x","path":"notes/a.txt","content":"hello"}),
            &state,
        )
        .await
        .unwrap();
        let read = subagent_workspace(
            json!({"action":"read","id":"x","path":"notes/a.txt"}),
            &state,
        )
        .await
        .unwrap();
        assert_eq!(read, "hello");
        assert_eq!(
            read_agent_resource("x/notes/a.txt", &state).unwrap(),
            "hello"
        );
    });
}

// The safe root half of this rule is `is_link_target_write_denied`'s own
// test: setting HERMES_WRITE_SAFE_ROOT here would race unlocked tests.
#[tokio::test]
async fn subagent_write_keeps_token_like_code() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let code = "token = os.environ[\"SERVICE_TOKEN_NAME\"]\n";
    subagent_workspace(json!({"action":"create","id":"x"}), &state)
        .await
        .unwrap();
    let written = subagent_workspace(
        json!({"action":"write","id":"x","path":"src/app.py","content":code}),
        &state,
    )
    .await;
    assert!(written.is_ok(), "{written:?}");
    assert_eq!(
        fs::read_to_string(state.agents_dir().join("x/src/app.py")).unwrap(),
        code
    );
}

#[cfg(unix)]
#[test]
fn subagent_remove_keeps_a_store_the_workspace_only_links_to() {
    with_hermes_home(|state, profile| async move {
        subagent_workspace(json!({"action":"create","id":"x"}), &state)
            .await
            .unwrap();
        fs::write(profile.join(".env"), "KEY=1").unwrap();
        std::os::unix::fs::symlink(profile.join(".env"), state.agents_dir().join("x/env")).unwrap();

        let removed = subagent_workspace(json!({"action":"remove","id":"x"}), &state).await;

        assert!(removed.is_ok(), "{removed:?}");
        assert!(!state.agents_dir().join("x").exists());
        assert_eq!(fs::read_to_string(profile.join(".env")).unwrap(), "KEY=1");
    });
}

#[cfg(unix)]
#[test]
fn subagent_remove_judges_a_large_workspace_without_judging_each_file() {
    with_hermes_home(|state, _profile| async move {
        subagent_workspace(json!({"action":"create","id":"x"}), &state)
            .await
            .unwrap();
        let build = state.agents_dir().join("x/target");
        fs::create_dir_all(&build).unwrap();
        for index in 0..2000 {
            fs::write(build.join(format!("{index}.o")), "x").unwrap();
        }

        let before = crate::credential_guard::guard_calls();
        subagent_workspace(json!({"action":"remove","id":"x"}), &state)
            .await
            .unwrap();
        let calls = crate::credential_guard::guard_calls() - before;

        assert!(!state.agents_dir().join("x").exists());
        assert!(calls < 20, "{calls} path judgements for 2000 files");
    });
}

#[cfg(unix)]
#[test]
fn benchmark_refuses_a_smoke_folder_holding_a_linked_store() {
    let (result, kept) = delete_near_a_linked_store(
        |state| state.root.join("benchmark-smoke/kept.json"),
        |state| async move { ultra_feature_benchmark(&state).await },
    );
    assert!(result.is_err(), "{result:?}");
    assert!(kept, "the store's target was deleted");
}

#[test]
fn output_minimizer_keeps_errors_warnings_and_tail() {
    let summary = minimize_output(
        "cargo",
        "line1\nwarning: unused\nline2\nerror[E0425]: nope\nlast\n",
        2,
        2000,
    );
    assert_eq!(summary.original_lines, 5);
    assert!(summary.minimized.contains("warning: unused"));
    assert!(summary.minimized.contains("error[E0425]"));
    assert!(summary.tail.contains(&"last".to_string()));
}

#[test]
fn first_run_scan_finds_agent_files() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("AGENTS.md"), "rules").unwrap();
    let findings = scan_agent_configs(tmp.path(), 100);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].surface, "codex-agents");
}

#[tokio::test]
async fn ultra_feature_benchmark_runs_smoke_suite() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let result = ultra_feature_benchmark(&state).await.unwrap();
    assert!(result.contains("all_smokes_completed"));
    assert!(result.contains("ultra-feature-2"));
}

fn git(dir: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

#[test]
fn github_repo_comes_from_the_origin_remote() {
    crate::test_env::with_env(&[], || {
        let tmp = tempfile::tempdir().unwrap();
        git(tmp.path(), &["init", "-q"]);
        git(
            tmp.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/croft/manor.git",
            ],
        );
        assert_eq!(
            github_repo_from_remote(tmp.path()).unwrap(),
            ("croft".to_string(), "manor".to_string())
        );
    });
}

/// A config key naming a FIFO makes git wait for a writer that never
/// comes; the remote lookup must give up on it.
#[cfg(unix)]
#[test]
fn github_repo_lookup_gives_up_on_a_git_call_that_hangs() {
    crate::test_env::with_env(&[], || {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        let fifo = tmp.path().join("fifo");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        git(&repo, &["config", "include.path", fifo.to_str().unwrap()]);

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(github_repo_from_remote(&repo).is_err()));
        assert!(finished
            .recv_timeout(Duration::from_secs(20))
            .expect("the remote lookup hung"));
    });
}

#[test]
fn edge_cases_for_anchors_github_skills_symbols_subagent_and_kernels() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));

    // hash_edit replace_anchor error (line 474) & find_recovered_anchor empty needle (564).
    let target = tmp.path().join("demo.txt");
    fs::write(&target, "hello\n").unwrap();
    assert!(rt
        .block_on(hash_edit(json!({
            "path": target,
            "old_string": "missing",
            "new_string": "x"
        })))
        .is_err());
    assert!(find_recovered_anchor("abc", "").is_none());

    // github_resource_at with GITHUB_TOKEN against local loopback server (740-742).
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let mut srv = rt.spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let timeout = std::time::Duration::from_secs(5);
        let (mut stream, _) = tokio::time::timeout(timeout, listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut buf = [0u8; 1024];
        let _ = tokio::time::timeout(timeout, stream.read(&mut buf)).await;
        let _ = tokio::time::timeout(
            timeout,
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}"),
        )
        .await;
    });
    let gh_res =
        crate::test_env::with_env(&[("GITHUB_TOKEN", Some(Path::new("test-token")))], || {
            rt.block_on(github_resource_at(
                &format!("http://{addr}"),
                "pulls",
                "o/r/1",
            ))
        });
    let _ = rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(5), &mut srv).await
    });
    srv.abort();
    assert_eq!(gh_res.unwrap(), "{}");

    // parse_github_spec single-number form (769-771).
    let _ = parse_github_spec("42");

    // find_named_skill nested match (848).
    let nested_skill = tmp.path().join("skills_root").join("cat").join("my_skill");
    fs::create_dir_all(&nested_skill).unwrap();
    fs::write(nested_skill.join("SKILL.md"), "# My Skill").unwrap();
    assert_eq!(
        find_named_skill(&tmp.path().join("skills_root"), "my_skill"),
        Some(nested_skill.join("SKILL.md"))
    );

    // extract_symbols unknown extension (1213), find_references invalid utf8 (1249).
    assert!(extract_symbols(Path::new("notes.txt"), "fn a() {}").is_empty());
    let bad_rs = tmp.path().join("bad.rs");
    fs::write(&bad_rs, [0xff_u8, 0xfe]).unwrap();
    assert!(find_references(&bad_rs, "foo", 10).is_empty());

    // ast_replace skipping file with 0 matches (1644).
    let ast_dir = tmp.path().join("ast_dir");
    fs::create_dir_all(&ast_dir).unwrap();
    fs::write(ast_dir.join("a.rs"), "fn alpha() {}\n").unwrap();
    fs::write(ast_dir.join("b.rs"), "fn beta() {}\n").unwrap();
    let replaced = rt
        .block_on(ast_search(json!({
            "action": "replace",
            "path": ast_dir,
            "pattern": "alpha",
            "replacement": "gamma",
            "dry_run": true
        })))
        .unwrap();
    assert!(replaced.contains("a.rs"));

    // collect_text_files hitting max (2643) & is_text_path .sh (2697).
    assert_eq!(collect_text_files(&ast_dir, 1).len(), 1);
    assert!(is_text_path(Path::new("run.sh")));

    // subagent_file on nonexistent workspace (2023).
    assert!(subagent_file(&state, "uncreated_agent", "notes.txt").is_ok());

    // subagent create (no worktree), write (1950), write protected credential (1941-1944),
    // remove (1981).
    let created = rt
        .block_on(subagent_workspace(
            json!({"action": "create", "id": "sa1", "goal": "test", "git_worktree": false}),
            &state,
        ))
        .unwrap();
    assert!(created.contains("sa1"));
    assert!(rt
        .block_on(subagent_workspace(
            json!({"action": "write", "id": "sa1", "path": "sub/out.txt", "content": "ok"}),
            &state,
        ))
        .is_ok());
    let sa1_dir = state.agents_dir().join("sa1");
    let denied = crate::test_env::with_env(
        &[
            ("HERMES_HOME", Some(&sa1_dir)),
            ("REFORMED_AGENT_HOME", None),
        ],
        || {
            rt.block_on(subagent_workspace(
                json!({"action": "write", "id": "sa1", "path": ".env", "content": "SECRET=1"}),
                &state,
            ))
        },
    );
    assert!(denied.is_err());
    assert!(rt
        .block_on(subagent_workspace(
            json!({"action": "remove", "id": "sa1"}),
            &state,
        ))
        .is_ok());
    // Removing again when workspace no longer exists errors on missing manifest.json.
    assert!(rt
        .block_on(subagent_workspace(
            json!({"action": "remove", "id": "sa1"}),
            &state,
        ))
        .is_err());

    // collect_text_files skips non-text files and stops at max.
    let text_dir = tmp.path().join("text_scan");
    fs::create_dir_all(&text_dir).unwrap();
    fs::write(text_dir.join("a.rs"), "fn a() {}\n").unwrap();
    fs::write(text_dir.join("b.bin"), [0u8, 1, 2, 3]).unwrap();
    let collected = collect_text_files(&text_dir, 10);
    assert_eq!(collected.len(), 1);
    assert!(collected[0].ends_with("a.rs"));

    // subagent remove with git_worktree=true on non-worktree dir -> non-zero exit (1973-1975).
    let fake_wt = state.agents_dir().join("sa_wt");
    fs::create_dir_all(&fake_wt).unwrap();
    let wt_manifest = SubagentManifest {
        id: "sa_wt".into(),
        goal: "g".into(),
        path: fake_wt.clone(),
        branch: Some("subagent/sa_wt".into()),
        git_worktree: true,
        created_at: hermes_core::time::now_rfc3339(),
        status: "active".into(),
    };
    write_subagent_manifest(&wt_manifest).unwrap();
    assert!(rt
        .block_on(subagent_workspace(
            json!({"action": "remove", "id": "sa_wt"}),
            &state,
        ))
        .is_err());

    // Empty PATH triggers missing node (2151-2153) and git spawn errors (1876-1877, 1970-1971).
    let empty_path = tmp.path().join("empty_bin");
    fs::create_dir_all(&empty_path).unwrap();
    let kernel = KernelSession {
        session: "k1".into(),
        language: "javascript".into(),
        snippets: Vec::new(),
        updated_at: String::new(),
    };
    crate::test_env::with_env(&[("PATH", Some(&empty_path))], || {
        assert!(rt
            .block_on(run_js_kernel(&state, &kernel, "1+1", 5))
            .is_err());
        assert!(rt
            .block_on(subagent_workspace(
                json!({"action": "create", "id": "sa_nogit", "goal": "g", "git_worktree": true}),
                &state,
            ))
            .is_err());
        assert!(rt
            .block_on(subagent_workspace(
                json!({"action": "remove", "id": "sa_wt"}),
                &state,
            ))
            .is_err());
    });
}
