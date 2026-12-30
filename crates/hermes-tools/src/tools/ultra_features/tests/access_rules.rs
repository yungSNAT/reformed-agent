// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn error_text<T: std::fmt::Debug>(result: Result<T, ToolError>) -> String {
    result.unwrap_err().to_string()
}

#[test]
fn github_specs_accept_only_plain_names_and_numbers() {
    assert_eq!(
        parse_github_spec("owner-1/re_po.rs/7").unwrap(),
        ("owner-1".into(), "re_po.rs".into(), "7".into())
    );
    let characters = "contains invalid characters";
    let names = "must have valid owner, repo, and numeric";
    for (spec, reason) in [
        ("owner/repo/1?foo=bar", characters),
        ("owner/repo/1#frag", characters),
        ("owner/repo/1%2f..", characters),
        ("owner/repo\\1", characters),
        ("owner/repo/1 ", characters),
        ("owner/repo/abc", names),
        ("owner/repo/1a", names),
        ("own@er/repo/1", names),
        ("owner/re@po/1", names),
        ("../repo/1", names),
        ("owner/../1", names),
        ("./repo/1", names),
    ] {
        let refused = error_text(parse_github_spec(spec));
        assert!(refused.contains(reason), "{spec}: {refused}");
    }
    // 1 part is a number in the repository of the current folder, if it has one.
    let refused = error_text(parse_github_spec("x"));
    assert!(!refused.contains("must be pr://number"), "{refused}");
    assert!(!is_valid_github_segment(""));
}

#[tokio::test]
async fn github_redirects_are_followed_only_on_the_same_host() {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (api, elsewhere) = (MockServer::start().await, MockServer::start().await);
    let away = format!("{}/repositories/9", elsewhere.uri());
    for (from, to) in [
        ("/repos/old/name/pulls/7", "/hop/0"),
        ("/repos/o/hops/pulls/3", "/hop/2"),
        ("/repos/o/hops/pulls/4", "/hop/3"),
        ("/repos/o/away/pulls/1", away.as_str()),
        ("/hop/3", "/hop/2"),
        ("/hop/2", "/hop/1"),
        ("/hop/1", "/hop/0"),
    ] {
        Mock::given(path(from))
            .respond_with(ResponseTemplate::new(301).insert_header("location", to))
            .mount(&api)
            .await;
    }
    Mock::given(path("/hop/0"))
        .respond_with(ResponseTemplate::new(200).set_body_string("found"))
        .mount(&api)
        .await;

    let base = api.uri();
    let read = |spec: &'static str| github_resource_at(&base, "pulls", spec, WEB_RESOURCE_TIMEOUT);
    assert_eq!(read("old/name/7").await.unwrap(), "found");
    assert_eq!(read("o/hops/3").await.unwrap(), "found");
    for spec in ["o/hops/4", "o/away/1"] {
        let refused = error_text(read(spec).await);
        assert!(refused.contains("GitHub returned 301"), "{spec}: {refused}");
    }
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn github_resources_stop_at_the_size_and_time_limits() {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let api = MockServer::start().await;
    let bodies = [MAX_GITHUB_RESOURCE_BYTES, MAX_GITHUB_RESOURCE_BYTES + 1];
    for (number, size) in bodies.into_iter().enumerate() {
        Mock::given(path(format!("/repos/o/size/issues/{number}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'a'; size]))
            .mount(&api)
            .await;
    }
    Mock::given(path("/repos/o/slow/issues/1"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(20)))
        .mount(&api)
        .await;

    let base = api.uri();
    let read = |spec: &'static str, limit| github_resource_at(&base, "issues", spec, limit);
    let whole = read("o/size/0", WEB_RESOURCE_TIMEOUT).await.unwrap();
    assert_eq!(whole.len(), MAX_GITHUB_RESOURCE_BYTES);
    let refused = error_text(read("o/size/1", WEB_RESOURCE_TIMEOUT).await);
    assert!(refused.contains("exceeded maximum size"), "{refused}");
    let stopped = error_text(read("o/slow/1", Duration::from_millis(200)).await);
    assert!(stopped.contains("GitHub request failed"), "{stopped}");
}

#[tokio::test]
async fn empty_and_missing_resources_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    for uri in ["", " "] {
        let read = read_resource(json!({"uri": uri}), &state).await;
        let search = search_resource(json!({"uri": uri, "pattern": "a"}), &state).await;
        for result in [read, search] {
            assert!(error_text(result).contains("uri cannot be empty"));
        }
    }
    let missing = read_resource(json!({"uri": tmp.path().join("absent.md")}), &state).await;
    let missing = error_text(missing);
    assert!(
        missing.contains("read path resource: file not found"),
        "{missing}"
    );
}

#[test]
fn skill_names_stay_below_the_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("skills");
    for folder in ["skills/kit", "skills/group/notes", "outside"] {
        fs::create_dir_all(tmp.path().join(folder)).unwrap();
        fs::write(tmp.path().join(folder).join("SKILL.md"), folder).unwrap();
    }
    let read = |name: &str| read_skill_from(vec![tmp.path().join("other"), root.clone()], name);
    let inside = root.join("kit");
    for (name, skill) in [
        ("kit", "skills/kit"),
        ("notes", "skills/group/notes"),
        ("group/notes", "skills/group/notes"),
        (inside.to_str().unwrap(), "skills/kit"),
    ] {
        assert_eq!(read(name).unwrap(), skill, "{name}");
    }
    let outside = tmp.path().join("outside");
    for name in ["../outside", "kit/../../outside", outside.to_str().unwrap()] {
        let refused = error_text(read(name));
        assert!(refused.contains("escapes skill roots"), "{name}: {refused}");
    }
    let missing = read("absent").unwrap_err();
    assert!(matches!(missing, ToolError::NotFound(_)), "{missing}");

    // The first production root is the `skills` folder of the work folder.
    let own = std::env::current_dir().unwrap().join("skills");
    assert_eq!(skill_roots()[0], own);

    crate::backends::file::link_dir(&outside, &root.join("linked"));
    assert_eq!(read("linked").unwrap(), "outside");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        fs::create_dir(tmp.path().join(".ssh")).unwrap();
        fs::write(tmp.path().join(".ssh/id_rsa"), "PRIVATE").unwrap();
        fs::create_dir(root.join("leak")).unwrap();
        symlink(tmp.path().join(".ssh/id_rsa"), root.join("leak/SKILL.md")).unwrap();
        let refused = error_text(read("leak"));
        assert!(refused.contains("Access denied"), "{refused}");
    }
}

#[test]
fn inherited_configs_are_read_through_links_but_not_from_credentials() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let files: [(&str, &[u8]); 5] = [
        ("AGENTS.md", b"rules"),
        (".claude/CLAUDE.md", &[0xff, 0xfe]),
        (".vscode/bad.json", &[0xff, 0xfe]),
        (".vscode/settings.json", b"{}"),
        (".ssh/id_rsa", b"PRIVATE"),
    ];
    for (file, content) in files {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
        fs::create_dir(root.join(".github")).unwrap();
        let leak = root.join(".github/copilot-instructions.md");
        symlink(root.join(".ssh/id_rsa"), leak).unwrap();
    }

    let findings = scan_agent_configs(&HostReadGuard::new(), &root, 100);
    let found: Vec<_> = findings
        .iter()
        .map(|finding| (finding.surface.as_str(), finding.excerpt.as_str()))
        .collect();
    let mut expected = vec![("codex-agents", "rules"), ("vscode", "{}")];
    if cfg!(unix) {
        expected.insert(1, ("claude", "rules"));
    }
    assert_eq!(found, expected);
}

#[tokio::test]
async fn folders_are_judged_by_folder_rules_and_their_files_by_name() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let source = "fn alpha() {}\n<<<<<<< a\nx\n=======\ny\n>>>>>>> b\n";
    for file in [
        "credential_guard/config.rs",
        "credential_guard/my_secret.rs",
        ".ssh/a.rs",
    ] {
        let path = tmp.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    for (folder, allowed) in [("credential_guard", true), (".ssh", false)] {
        let path = tmp.path().join(folder);
        let results = [
            resolve_conflict(json!({"action": "list", "path": path})).await,
            lsp_inspect(json!({"action": "workspace_symbols", "path": path})).await,
            ast_search(json!({"pattern": "alpha", "path": path})).await,
            search_resource(json!({"uri": path, "pattern": "alpha"}), &state).await,
            first_run_inherit(json!({"path": path}), &state).await,
        ];
        for (tool, result) in results.into_iter().enumerate() {
            if allowed {
                let found = result.unwrap();
                // The last tool looks only for agent configuration.
                assert_eq!(found.contains("config.rs"), tool < 4, "{tool}: {found}");
                assert!(!found.contains("my_secret"), "{tool}: {found}");
                let found: Value = serde_json::from_str(&found).unwrap();
                let skipped = found["skipped_files"].as_u64();
                assert_eq!(skipped, (tool < 4).then_some(1), "{tool}: {found}");
            } else {
                let refused = error_text(result);
                assert!(refused.contains("Access denied"), "{tool}: {refused}");
            }
        }
    }
    let folder = tmp.path().join("credential_guard");
    let file = folder.join("config.rs");
    let hit = json!({"path": file, "line": 3, "snippet": "x"});
    let find = || async {
        let found = search_resource(json!({"uri": folder, "pattern": "^x"}), &state).await;
        serde_json::from_str::<Value>(&found.unwrap()).unwrap()
    };
    assert_eq!(
        find().await,
        json!({"matches": [hit], "truncated": false, "skipped_files": 1})
    );
    fs::remove_file(folder.join("my_secret.rs")).unwrap();
    assert_eq!(find().await, json!({"matches": [hit], "truncated": false}));
}

#[tokio::test]
async fn scans_count_the_files_they_skip() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let root = tmp.path().join("src");
    fs::create_dir(&root).unwrap();
    // The refused file sorts first, so a scan that stops at its limit has met it.
    fs::write(root.join("a_secret.rs"), "fn alpha() {}\n").unwrap();
    fs::write(root.join("b.rs"), "fn alpha() {} // TODO {\n").unwrap();
    for limit in [1, 50] {
        for (tool, result) in [
            lsp_inspect(json!({"action": "diagnostics", "path": root})).await,
            lsp_inspect(json!({"action": "code_action_preview", "path": root})).await,
            lsp_inspect(json!({"action": "references", "path": root, "symbol": "alpha"})).await,
            lsp_inspect(json!({"action": "workspace_symbols", "path": root, "limit": limit})).await,
            ast_search(json!({"pattern": "alpha", "path": root, "limit": limit})).await,
            search_resource(
                json!({"uri": root, "pattern": "alpha", "limit": limit}),
                &state,
            )
            .await,
        ]
        .into_iter()
        .enumerate()
        {
            let found: Value = serde_json::from_str(&result.unwrap()).unwrap();
            assert_eq!(found["skipped_files"], 1, "{tool}: {found}");
        }
    }
}

#[tokio::test]
async fn replacing_names_lists_the_files_it_could_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    let (open, refused) = (
        tmp.path().join("lib.rs"),
        tmp.path().join("secret_store.rs"),
    );
    for apply in [false, true] {
        for tool in ["rename", "ast"] {
            fs::write(&open, "struct Thing;\n").unwrap();
            fs::write(&refused, "struct Thing;\n").unwrap();
            let reply = if tool == "rename" {
                let action = if apply {
                    "rename_apply"
                } else {
                    "rename_preview"
                };
                let params = json!({"action": action, "path": tmp.path(), "symbol": "Thing", "replacement": "Other"});
                lsp_inspect(params).await
            } else {
                let params = json!({"action": "replace", "path": tmp.path(), "pattern": "Thing", "replacement": "Other", "dry_run": !apply});
                ast_search(params).await
            };
            let reply: Value = serde_json::from_str(&reply.unwrap()).unwrap();
            let changed = if tool == "rename" { "files" } else { "touched" };
            assert_eq!(reply["applied"], apply, "{reply}");
            assert_eq!(reply[changed].as_array().unwrap().len(), 1, "{reply}");
            assert_eq!(reply[changed][0]["path"], json!(open), "{reply}");
            assert_eq!(reply["skipped"], json!([refused]), "{reply}");
            let name = if apply { "Other" } else { "Thing" };
            assert_eq!(
                fs::read_to_string(&open).unwrap(),
                format!("struct {name};\n")
            );
            assert_eq!(fs::read_to_string(&refused).unwrap(), "struct Thing;\n");
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_linked_file_is_renamed_where_it_leads() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    // The folder for temporary files is itself a link on macOS.
    let work = fs::canonicalize(tmp.path()).unwrap();
    let (real, link) = (work.join("shared/lib.rs"), work.join("lib.rs"));
    fs::create_dir(work.join("shared")).unwrap();
    symlink(&real, &link).unwrap();
    symlink(work.join("shared"), work.join("alias")).unwrap();
    for (root, reported) in [
        (link.clone(), real.clone()),
        (work.join("alias"), work.join("alias/lib.rs")),
    ] {
        fs::write(&real, "struct Thing;\n").unwrap();
        for action in ["rename_preview", "rename_apply"] {
            let params =
                json!({"action": action, "path": root, "symbol": "Thing", "replacement": "Other"});
            let reply = lsp_inspect(params).await.unwrap();
            let reply: Value = serde_json::from_str(&reply).unwrap();
            assert_eq!(reply["files"][0]["path"], json!(reported), "{reply}");
        }
        assert_eq!(fs::read_to_string(&real).unwrap(), "struct Other;\n");
    }
    assert!(link.is_symlink());
}

#[tokio::test]
async fn a_local_file_over_the_size_limit_is_left_to_read_file() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let path = tmp.path().join("build.log");
    let file = fs::File::create(&path).unwrap();
    file.set_len(MAX_LOCAL_RESOURCE_BYTES as u64).unwrap();
    let read = || read_resource(json!({"uri": path, "max_chars": 1}), &state);
    assert_eq!(read().await.unwrap(), "\0...");
    file.set_len(MAX_LOCAL_RESOURCE_BYTES as u64 + 1).unwrap();
    let refused = error_text(read().await);
    assert!(refused.contains("page it with read_file"), "{refused}");
}

#[tokio::test]
async fn replacing_words_reports_only_files_that_hold_one() {
    let tmp = tempfile::tempdir().unwrap();
    let (held, clean) = (tmp.path().join("a.rs"), tmp.path().join("b.rs"));
    fs::write(&held, "fn one() { two(); two(); }\n").unwrap();
    fs::write(&clean, "fn other() {}\n").unwrap();
    let words = vec![Regex::new("one").unwrap(), Regex::new("two").unwrap()];
    let entry = json!({
        "path": held,
        "replacements": 3,
        "old_hash": sha256_hex("fn one() { two(); two(); }\n"),
        "new_hash": sha256_hex("fn new() { new(); new(); }\n"),
    });
    for (apply, touched) in [
        (false, vec![entry.clone()]),
        (true, vec![entry]),
        (true, vec![]),
    ] {
        let root = tmp.path().to_path_buf();
        let replaced = replace_in_files(root, words.clone(), "new".into(), apply).await;
        assert_eq!(replaced.unwrap(), (touched, vec![]));
    }
    assert_eq!(
        fs::read_to_string(&held).unwrap(),
        "fn new() { new(); new(); }\n"
    );

    // The file may lose its last match before its turn comes.
    let gone = replace_in_file(clean.clone(), words, "new".into()).await;
    assert_eq!(gone.unwrap(), None);
    assert_eq!(fs::read_to_string(&clean).unwrap(), "fn other() {}\n");

    // A linked file is changed at its resolved path, which starts with `\\?\` on Windows.
    let resolved = fs::canonicalize(&held).unwrap();
    let words = vec![Regex::new("new").unwrap()];
    let changed = replace_in_file(resolved.clone(), words, "one".into()).await;
    assert_eq!(changed.unwrap().unwrap()["path"], json!(resolved));
    assert_eq!(
        fs::read_to_string(&held).unwrap(),
        "fn one() { one(); one(); }\n"
    );
}

#[test]
fn a_conflict_resource_tells_of_the_files_that_could_not_be_read() {
    let test = "a_conflict_resource_tells_of_the_files_that_could_not_be_read";
    if run_isolated_test(module_path!(), test) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("secret_store.rs"), "").unwrap();
    // The conflicts are those below the current folder.
    let before = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();
    let refused = error_text(read_conflict_resource("0"));
    std::env::set_current_dir(before).unwrap();
    assert!(
        refused.ends_with("conflict index 0 not found; files that could not be read: 1"),
        "{refused}"
    );
}

#[tokio::test]
async fn subagent_reads_refuse_credential_files() {
    let tmp = tempfile::tempdir().unwrap();
    let state = UltraFeatureState::new(tmp.path().join("state"));
    subagent_workspace(json!({"action": "create", "id": "x"}), &state)
        .await
        .unwrap();
    fs::write(state.agents_dir().join("x/.env"), "KEY=1").unwrap();
    let read = json!({"action": "read", "id": "x", "path": ".env"});
    let refused = error_text(subagent_workspace(read, &state).await);
    assert!(refused.contains("Access denied"), "{refused}");
}

#[test]
fn debug_adapters_must_be_on_this_machine() {
    let test = "debug_adapters_must_be_on_this_machine";
    if run_isolated_test(module_path!(), test) {
        return;
    }
    with_private_urls("false", |_| async move {
        for (host, reason) in [
            ("", "invalid DAP host"),
            (" ", "invalid DAP host"),
            ("[]", "invalid DAP host"),
            ("a b", "invalid DAP host"),
            ("a\u{7}b", "invalid DAP host"),
            ("Metadata.Google.Internal", "is a blocked metadata hostname"),
            ("169.254.169.254", "resolved to blocked address"),
            ("10.0.0.1", "is non-loopback"),
        ] {
            let refused = error_text(resolve_vetted_dap_addrs(host, 4711).await);
            assert!(refused.contains(reason), "{host}: {refused}");
        }
        for (host, address) in [(" 127.0.0.1 ", "127.0.0.1:4711"), ("[::1]", "[::1]:4711")] {
            let found = resolve_vetted_dap_addrs(host, 4711).await.unwrap();
            let address: std::net::SocketAddr = address.parse().unwrap();
            assert_eq!(found, vec![address], "{host}");
        }
        for port in [0, 65_536] {
            let params = json!({"action": "connect_initialize", "port": port});
            let refused = error_text(debug_probe(params).await);
            assert!(refused.contains("requires port 1..=65535"), "{refused}");
        }

        // `localhost` may name ::1 first, whilst the adapter listens on 127.0.0.1 alone.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut found = resolve_vetted_dap_addrs("localhost", port).await.unwrap();
        let named = tokio::net::lookup_host(("localhost", port)).await.unwrap();
        let mut named: Vec<_> = named.collect();
        found.sort();
        named.sort();
        assert_eq!(found, named);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut stream, _) = listener.accept().await.unwrap();
            assert!(stream.read(&mut [0; 4096]).await.unwrap() > 0);
            stream.write_all(b"ready").await.unwrap();
        });
        let params = json!({"action": "connect_initialize", "host": "localhost", "port": port});
        let reply: Value = serde_json::from_str(&debug_probe(params).await.unwrap()).unwrap();
        assert_eq!(reply, json!({"connected": true, "response": "ready"}));
    });
}

#[test]
fn looking_up_a_debug_adapter_counts_towards_the_time_limit() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        // Names are looked up on the blocking thread, so a busy one stands for a slow lookup.
        let (_free, busy) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || {
            let _ = busy.recv_timeout(Duration::from_secs(10));
        });
        let params = json!({"action": "connect_initialize", "host": "localhost", "port": 4711});
        let probe = tokio::spawn(debug_probe(params));
        let let_probe_run = || async {
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        };
        let_probe_run().await;
        tokio::time::advance(Duration::from_secs(6)).await;
        let_probe_run().await;
        assert!(probe.is_finished());
        let stopped = error_text(probe.await.unwrap());
        assert!(stopped.contains("DAP initialize timed out"), "{stopped}");
    });
}

#[test]
fn debug_adapters_may_be_private_when_private_urls_are_allowed() {
    let test = "debug_adapters_may_be_private_when_private_urls_are_allowed";
    if run_isolated_test(module_path!(), test) {
        return;
    }
    with_private_urls("true", |_| async move {
        let found = resolve_vetted_dap_addrs("10.0.0.1", 4711).await.unwrap();
        let address: std::net::SocketAddr = "10.0.0.1:4711".parse().unwrap();
        assert_eq!(found, vec![address]);
        let refused = error_text(resolve_vetted_dap_addrs("169.254.169.254", 80).await);
        assert!(refused.contains("resolved to blocked address"), "{refused}");
    });
}
