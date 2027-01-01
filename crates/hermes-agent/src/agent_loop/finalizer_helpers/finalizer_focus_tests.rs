// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

mod finalizer_focus_tests {
    use super::{
        detect_web_research_intent, explicit_task_anchors, finalizer_task_focus_requires_retry,
        latest_real_user_content, Message, ToolCall,
    };
    use hermes_core::FunctionCall;
    use serde_json::json;

    fn read(id: &str, path: &str, data: &str) -> [Message; 2] {
        let call = ToolCall {
            id: id.into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: json!({"path": path}).to_string(),
            },
            extra_content: None,
        };
        [
            Message::assistant_with_tool_calls(None, vec![call]),
            Message::tool_result_with_name(id, "read_file", json!({"result": data}).to_string()),
        ]
    }

    fn search(
        id: &str,
        pattern: &str,
        path: Option<&str>,
        body: serde_json::Value,
    ) -> [Message; 2] {
        let args = match path {
            Some(dir) => json!({"pattern": pattern, "path": dir}),
            None => json!({"pattern": pattern}),
        };
        let call = ToolCall {
            id: id.into(),
            function: FunctionCall {
                name: "search_files".into(),
                arguments: args.to_string(),
            },
            extra_content: None,
        };
        [
            Message::assistant_with_tool_calls(None, vec![call]),
            Message::tool_result_with_name(id, "search_files", body.to_string()),
        ]
    }

    fn lookup(request: &str, path: &str, data: &str) -> Vec<Message> {
        let mut messages = vec![Message::user(request)];
        messages.extend(read("read1", path, data));
        messages
    }

    fn retry(messages: &[Message], reply: &str) -> bool {
        finalizer_task_focus_requires_retry(messages, reply, 0)
    }

    #[test]
    fn synthetic_retry_prompts_do_not_replace_real_user_turn() {
        let synthetic_prompts = [
            "Re-issue the final response with explicit evidence + confidence now.",
            "Re-issue the response now with concrete unique items and zero placeholders.",
            "Execute now. Do not narrate intent; return concrete evidence or explicit BLOCKED state.",
            "Re-issue the final response with required verified sections now.",
            "Run the required web research now and re-issue the answer with URLs.",
            "Run the Google Workspace setup/token probe now and re-issue the answer with exact blockers or email evidence.",
            "Re-issue the final response now, anchored to the explicit user task and verified evidence.",
            "Re-issue the final response with grounded repo research workstreams now.",
        ];
        for synthetic in synthetic_prompts {
            let messages = vec![
                Message::user("Say OK."),
                Message::assistant("OK"),
                Message::system("[SYSTEM] retry"),
                Message::user(synthetic),
            ];
            assert_eq!(
                latest_real_user_content(&messages).as_deref(),
                Some("Say OK.")
            );
            assert!(!detect_web_research_intent(&messages), "{synthetic}");
            assert!(explicit_task_anchors(&messages).is_empty(), "{synthetic}");
            assert!(!retry(&messages, "OK"), "{synthetic}");
        }
    }

    #[test]
    fn web_research_intent_ignores_non_url_http_and_partial_words() {
        for benign in [
            "cadence-http-0000",
            "Check http_status code handling.",
            "List curls and hurls.",
            "rebrowserless test runner",
            "Inspect extract_urls, allowed_urls, browser_config, file_browser and browse_dir.",
        ] {
            assert!(
                !detect_web_research_intent(&[Message::user(benign)]),
                "{benign}"
            );
        }
        for web in [
            "Check https://example.com/docs.",
            "Fetch http://example.com/status.",
            "Please browse the latest changelog.",
            "Open this in a browser.",
            "Provide the urls for these references.",
            "Run a web search on this topic.",
        ] {
            assert!(detect_web_research_intent(&[Message::user(web)]), "{web}");
        }
    }

    #[test]
    fn hyphenated_tokens_are_not_mandatory_task_anchors() {
        for prompt in [
            "short-0000",
            "cadence-http-0000",
            "Please fix-the-login-bug and reply OK.",
            "Is this a non-zero follow-up? Reply OK.",
        ] {
            let messages = [Message::user(prompt)];
            assert!(explicit_task_anchors(&messages).is_empty(), "{prompt}");
            assert!(!retry(&messages, "OK"), "{prompt}");
        }
        let anchored = [Message::user(
            "Check crates/hermes-agent/src/lib.rs and U1-abc",
        )];
        assert_eq!(
            explicit_task_anchors(&anchored),
            vec!["crates/hermes-agent/src/lib.rs", "u1-abc"]
        );
        assert!(retry(&anchored, "OK"));
        let version_only = [Message::user("Use V1.2.3-rc.1 and reply OK.")];
        assert!(explicit_task_anchors(&version_only).is_empty());
    }

    #[test]
    fn a_structured_read_can_supply_the_other_input() {
        let prompt = "Use read_file on bands.ini and sale.json. Return only the label.";
        let mut messages = lookup(prompt, "bands.ini", "small=LIME\nlarge=TEAL");
        messages.extend(read("sale", "sale.json", ""));
        for body in [r#"{"units":8}"#, r#"[{"units":8}]"#] {
            messages[4].content = Some(body.into());
            assert!(!retry(&messages, "TEAL"), "{body}");
            for unsupported in ["units", "TEA", "OCHRE"] {
                assert!(retry(&messages, unsupported), "{body}: {unsupported}");
            }
        }
        for body in [
            r#"{"units":8"#,
            r#"{"error":"read failed"}"#,
            r#"{"status":"failed"}"#,
            r#"{"success":false}"#,
            r#"{"result":"[cut]"}"#,
            "true",
        ] {
            messages[4].content = Some(body.into());
            assert!(retry(&messages, "TEAL"), "{body}");
        }
    }

    #[test]
    fn a_structured_input_cannot_supply_a_phrase_or_a_filename() {
        let mut single = lookup(
            "Use read_file on sale.json. Explain the record.",
            "sale.json",
            "",
        );
        for raw in [r#"{"units":8}"#, r#"[{"units":8}]"#] {
            single[2].content = Some(raw.into());
            assert!(retry(&single, "See sale.json"), "{raw}");
        }
        let mut pair = lookup(
            "Use read_file on bands.ini and sale.json. Return only the label.",
            "bands.ini",
            "large=BLUE",
        );
        pair.extend(read("sale", "sale.json", ""));
        pair[4].content = Some(r#"{"units":8,"result":"large=TEAL"}"#.into());
        assert!(retry(&pair, "TEAL"));
        assert!(!retry(&pair, "BLUE"));
        pair[4].content = Some(json!({"result": "{\"units\":8}"}).to_string());
        assert!(!retry(&pair, "BLUE"));
    }

    #[test]
    fn a_fallback_needs_a_prior_missing_file_and_a_supported_value() {
        let prompt =
            "Try read_file on live.cfg first. Only if missing, read old.cfg. Return only the region.";
        let mut messages = lookup(prompt, "live.cfg", "");
        messages.extend(read("backup", "old.cfg", "region=SOUTH"));
        let missing = |path: &str, reason: &str| {
            let error =
                format!("Tool execution failed: I/O error: Failed to read file '{path}': {reason}");
            Some(json!({"error": error}).to_string())
        };
        let absent = "No such file or directory (os error 2)";
        messages[2].content = missing("other/live.cfg", absent);
        assert!(retry(&messages, "SOUTH"));
        messages[2].content = missing("live.cfg", absent);
        assert!(!retry(&messages, "SOUTH"));
        assert!(retry(&messages, "NORTH"));
        assert!(retry(&messages[..3], "SOUTH"));
        messages[2].content = missing("live.cfg", "Permission denied (os error 13)");
        assert!(retry(&messages, "SOUTH"));
        messages[2].content = missing("live.cfg", absent);
        messages.swap(2, 3);
        assert!(retry(&messages, "SOUTH"));
    }

    #[test]
    fn a_successful_primary_satisfies_conditional_read_without_fallback() {
        let prompt =
            "Use read_file on `live.cfg`. If it is missing, read `old.cfg`. Return only the region for 8.";
        let mut messages = lookup(prompt, "live.cfg", "7=SOUTH\n8=NORTH");
        assert!(!retry(&messages, "NORTH"));
        assert!(retry(&messages, "SOUTH"));
        messages.extend(read("backup", "old.cfg", "8=SOUTH"));
        assert!(retry(&messages, "SOUTH"));
    }

    #[test]
    fn search_files_linked_read_chain_proves_find_and_read() {
        let prompt = "Use search_files with pattern CASE412 in /work/routes. Use read_file on the report it points to. What is the result? Reply with just the uppercase code.";
        let hit = json!({
            "pattern": "CASE412",
            "total": 1,
            "truncated": false,
            "matches": [{"file": "/work/routes/b.txt", "line": 1, "content": "CASE412 points to /work/report-b.txt"}]
        });
        let mut messages = vec![Message::user(prompt)];
        messages.extend(search("s1", "CASE412", Some("/work/routes"), hit.clone()));
        messages.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(!retry(&messages, "ACORN"));
        assert!(retry(&messages, "BIRCH"));

        // Omitted search_files still retries.
        let mut omitted = vec![Message::user(prompt)];
        omitted.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(retry(&omitted, "ACORN"));

        // Read before search still retries.
        let mut earlier = vec![Message::user(prompt)];
        earlier.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        earlier.extend(search("s1", "CASE412", Some("/work/routes"), hit.clone()));
        assert!(retry(&earlier, "ACORN"));

        // Wrong search scope or truncated search still retries.
        let mut wrong_scope = vec![Message::user(prompt)];
        wrong_scope.extend(search("s1", "CASE412", Some("/work/other"), hit.clone()));
        wrong_scope.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(retry(&wrong_scope, "ACORN"));

        let mut truncated = vec![Message::user(prompt)];
        truncated.extend(search(
            "s1",
            "CASE412",
            Some("/work/routes"),
            json!({"pattern": "CASE412", "truncated": true, "matches": []}),
        ));
        truncated.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(retry(&truncated, "ACORN"));

        // Extra unread explicit file stays binding.
        let extra_prompt = "Use search_files with pattern CASE412 in /work/routes. Use read_file on the report it points to. Read /work/other.txt too. Reply with just the uppercase code.";
        let mut extra = vec![Message::user(extra_prompt)];
        extra.extend(search("s1", "CASE412", Some("/work/routes"), hit));
        extra.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(retry(&extra, "ACORN"));
    }

    #[test]
    fn explicit_search_and_index_linked_reads_succeed_when_proven() {
        let hit = json!({"result": "/work/routes/b.txt:1: CASE412 points to /work/report-b.txt"});
        for prompt in [
            "Use search_files with pattern CASE412 in /work/routes. Use read_file on /work/report-b.txt. Reply with just the uppercase code.",
            "Use a content search with pattern CASE412 in /work/routes. Use read_file on /work/report-b.txt. Reply with just the uppercase code.",
            "Use search_files with pattern CASE412. Use read_file on /work/report-b.txt. Reply with just the uppercase code.",
        ] {
            let mut messages = vec![Message::user(prompt)];
            messages.extend(search("s1", "CASE412", Some("/work/routes"), hit.clone()));
            messages.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
            assert!(!retry(&messages, "ACORN"), "{prompt}");
        }

        // Index file pointing to report file (index_and_read).
        let index_prompt = "Use read_file on /work/index.txt to find the report for CASE412. Use read_file on the report it points to. Reply with just the uppercase code.";
        let mut indexed = lookup(
            index_prompt,
            "/work/index.txt",
            "CASE412 points to /work/report-b.txt\n",
        );
        indexed.extend(read("r2", "/work/report-b.txt", "result=CEDAR\n"));
        assert!(!retry(&indexed, "CEDAR"));
        assert!(retry(&indexed, "MAPLE"));

        // Synthetic retry prompt between tool read and reply does not hide current-turn reads.
        indexed.push(Message::user(
            "Re-issue the final response now, anchored to the explicit user task and verified evidence.",
        ));
        assert!(!retry(&indexed, "CEDAR"));
    }

    #[test]
    fn malformed_or_failed_search_and_unknown_conditions_still_retry() {
        let prompt = "Use search_files with pattern CASE412. Use read_file on the report it points to. Reply with just the uppercase code.";
        let hit = json!({"result": "CASE412 points to /work/report-b.txt"});
        let mut unscoped = vec![Message::user(prompt)];
        unscoped.extend(search("s1", "CASE412", None, hit.clone()));
        unscoped.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(!retry(&unscoped, "ACORN"));

        for failed in [
            json!({"status": "failed"}),
            json!({"success": false}),
            json!({"error": "denied"}),
        ] {
            let mut bad = vec![Message::user(prompt)];
            bad.extend(search("s1", "CASE412", None, failed));
            bad.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
            assert!(retry(&bad, "ACORN"));
        }

        // Unpaired search call id and malformed search arguments are ignored.
        let mut unpaired = vec![Message::user(prompt)];
        unpaired.extend(search("s1", "CASE412", None, hit));
        unpaired[2].tool_call_id = Some("other".into());
        unpaired.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(retry(&unpaired, "ACORN"));

        let bad_args = vec![
            Message::user(prompt),
            Message::assistant_with_tool_calls(
                None,
                vec![ToolCall {
                    id: "s1".into(),
                    function: FunctionCall {
                        name: "search_files".into(),
                        arguments: "{".into(),
                    },
                    extra_content: None,
                }],
            ),
            Message::tool_result_with_name(
                "s1",
                "search_files",
                r#"{"result":"/work/report-b.txt"}"#,
            ),
        ];
        let mut bad_args_full = bad_args;
        bad_args_full.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(retry(&bad_args_full, "ACORN"));
    }

    #[test]
    fn unfamiliar_conditional_read_still_retries() {
        for prompt in [
            "Use read_file on live.cfg. If outdated, read old.cfg. Return only the region.",
            "Use read_file on live.cfg. (If outdated, read old.cfg.) Return only the region.",
        ] {
            let mut m = lookup(prompt, "live.cfg", "region=NORTH");
            assert!(retry(&m, "NORTH"), "{prompt}");
            m.extend(read("backup", "old.cfg", "region=SOUTH"));
            assert!(retry(&m, "SOUTH"), "{prompt}");
        }
    }

    #[test]
    fn linked_reads_cannot_bypass_single_file_or_out_of_order_search() {
        // Unrequested search_files and incidental filename words cannot bypass single-file reads.
        let single = "Use read_file on colour.txt. Return only the value.";
        let mut unrequested = vec![Message::user(single)];
        unrequested.extend(search("s1", "west", None, json!({"files": ["other.txt"]})));
        unrequested.extend(read("r1", "colour.txt", "# value table\nwest=BLUE"));
        unrequested.extend(read("r2", "other.txt", "west=GREEN"));
        unrequested.extend(read("r3", "value", "west=GREEN"));
        assert!(retry(&unrequested, "GREEN"));
        assert!(!retry(&unrequested, "BLUE"));

        // Combined search + index rejects a search executed after the linked read.
        let combined = "Use search_files in /work/routes and read_file on /work/index.txt. Read the report it points to. Return only the code.";
        let mut late_search = lookup(combined, "/work/index.txt", "CASE412=/work/report-b.txt");
        late_search.extend(read("r2", "/work/report-b.txt", "result=ACORN"));
        late_search.extend(search(
            "s1",
            "CASE412",
            Some("/work/routes"),
            json!({"files": []}),
        ));
        assert!(retry(&late_search, "ACORN"));
    }

    #[test]
    fn files_only_object_search_delimited_and_json_indexes_and_failed_dir_read() {
        let prompt = "Use search_files with pattern CASE412 in /work/routes. Use read_file on the report it points to. Reply with just the uppercase code.";
        for body in [
            json!({"files": [r"C:\work\report-b.txt"]}),
            json!({"files": [{"path": r"C:\work\report-b.txt", "name": "report-b.txt", "is_dir": false}]}),
        ] {
            let mut m = vec![Message::user(prompt)];
            // Prior failed read_file on search directory recovers cleanly.
            let mut failed_dir = read("bad", "/work/routes", "");
            failed_dir[1].content = Some(json!({"error": "Is a directory"}).to_string());
            m.extend(failed_dir);
            m.extend(search("s1", "CASE412", Some("/work/routes"), body));
            m.extend(read("r1", "C:/work/report-b.txt", "result=ACORN\n"));
            assert!(!retry(&m, "ACORN"));
        }
        // Empty search pattern is ignored.
        let mut empty_pat = vec![Message::user(prompt)];
        empty_pat.extend(search(
            "s1",
            " ",
            Some("/work/routes"),
            json!({"files": ["/work/report-b.txt"]}),
        ));
        empty_pat.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(retry(&empty_pat, "ACORN"));

        // JSON index + delimited INI index with relative path both link cleanly.
        let idx_prompt =
            "Use read_file on index.json. Read the report it points to. Return only the code.";
        let mut json_idx = lookup(idx_prompt, "index.json", "");
        json_idx[2].content = Some(
            r#"{"report":"./report-b.txt","error":null,"status":"ok","note":"missing 'id'"}"#
                .into(),
        );
        json_idx.extend(read("r2", "report-b.txt", "result=CEDAR"));
        assert!(!retry(&json_idx, "CEDAR"));
    }

    #[test]
    fn structured_json_edge_cases_and_windows_os_error_3_and_cite_fallback() {
        // Wrapped array, {"units":8,"result":""}, malformed JSON, and '{'-prefixed plain text.
        let pair_prompt = "Use read_file on bands.ini and sale.json. Return only the label.";
        let mut pair = lookup(pair_prompt, "bands.ini", "large=TEAL");
        pair.extend(read("sale", "sale.json", ""));
        for ok_body in [
            json!({"result": "[{\"units\":8}]"}).to_string(),
            r#"{"units":8,"result":""}"#.to_string(),
            r#"{"units":8,"error":null}"#.to_string(),
        ] {
            pair[4].content = Some(ok_body);
            assert!(!retry(&pair, "TEAL"));
        }
        let plain = lookup(
            "Use read_file on ./stock.tsv. Return only the code for 71.",
            "./stock.tsv",
            "{note}\n71,AMBER\n",
        );
        assert!(!retry(&plain, "AMBER"));

        // Windows os error 3 + tail-read prefix + non-concise cite_file fallback + chunked branch.
        let fb_prompt = "Try read_file on sub/live.cfg first. Only if missing, read old.cfg. Explain the region.";
        let mut fb = lookup(fb_prompt, "sub/live.cfg", "");
        fb[2].content = Some(json!({"error": "Tool execution failed: Failed to read file 'sub/live.cfg': The system cannot find the path specified. (os error 3)"}).to_string());
        fb.extend(read("backup", "old.cfg", "region=SOUTH"));
        assert!(!retry(&fb, "From old.cfg: SOUTH."));
    }

    #[test]
    fn chunked_fallback_and_escaped_abs_paths_succeed() {
        let chunked_prompt =
            "Try read_file on live.cfg first. Only if missing, read old.cfg. Return only the region.";
        let mut chunked = lookup(chunked_prompt, "live.cfg", "header=1");
        chunked.extend(read("chunk2", "live.cfg", "region=NORTH"));
        assert!(!retry(&chunked, "NORTH"));

        // JSON-escaped Windows backslashes and relative read_file matching root-joined absolute path.
        let root = std::env::var_os("TERMINAL_CWD")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().expect("cwd"));
        let abs = root
            .join("report-b.txt")
            .to_string_lossy()
            .replace('\\', "/");
        let idx_prompt =
            "Use read_file on index.json. Read the report it points to. Return only the code.";
        for body in [
            json!({"report": abs}).to_string(),
            json!({"report": root.join("report-b.txt").to_string_lossy().replace('/', "\\")})
                .to_string(),
        ] {
            let mut m = lookup(idx_prompt, "index.json", "");
            m[2].content = Some(body);
            m.extend(read("r2", "report-b.txt", "result=CEDAR"));
            assert!(!retry(&m, "CEDAR"));
        }
        let punct =
            "Use read_file on index.txt. Read the report it points to. Return only the code.";
        let mut dot = lookup(punct, "index.txt", "See report-b.txt.");
        dot.extend(read("r2", "report-b.txt", "result=CEDAR"));
        assert!(!retry(&dot, "CEDAR"));
        let mut bak = lookup(punct, "index.txt", "See report-b.txt.bak");
        bak.extend(read("r2", "report-b.txt", "result=CEDAR"));
        assert!(retry(&bak, "CEDAR"));
    }
}
