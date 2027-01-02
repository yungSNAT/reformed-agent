// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

mod requested_read_tests {
    use super::{finalizer_task_focus_requires_retry, Message, ToolCall};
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

    fn lookup(request: &str, path: &str, data: &str) -> Vec<Message> {
        let mut messages = vec![Message::user(request)];
        messages.extend(read("read1", path, data));
        messages
    }

    fn retry(messages: &[Message], reply: &str) -> bool {
        finalizer_task_focus_requires_retry(messages, reply, 0)
    }

    #[test]
    fn an_unrelated_read_cannot_supply_the_requested_value() {
        let prompt = "Use read_file on colour.txt. Return only the value.";
        let mut messages = lookup(prompt, "colour.txt", "west=BLUE");
        messages.extend(read("other", "value", "west=GREEN"));
        assert!(retry(&messages, "GREEN"));
        assert!(!retry(&messages, "BLUE"));
        let bare = lookup(
            "Use read_file on VERSION. Reply with just the version.",
            "VERSION",
            "1.2",
        );
        assert!(!retry(&bare, "1.2"));
        let prompt = "Use read_file to check VERSION. Reply with just the version.";
        assert!(!retry(&lookup(prompt, "VERSION", "1.2"), "1.2"));
    }

    #[test]
    fn a_version_in_the_question_is_not_a_second_file() {
        for version in ["v1.2", "1.2.3", "v1.2.3-rc.1", "v1.2.3-rc.1+build.5"] {
            let prompt =
                format!("Use read_file on ./stock.tsv for {version}. Return only the code.");
            let messages = lookup(&prompt, "stock.tsv", &format!("{version},AB-123"));
            assert!(!retry(&messages, "AB-123"), "{version}");
            assert!(retry(&messages, "AB"));
        }
        for file in ["./v1.2", "v1.2.3.tsv", "v1.2"] {
            let prompt = format!("Use read_file on stock.tsv and {file}. Return only the code.");
            let mut messages = lookup(&prompt, "stock.tsv", "AB-123");
            assert!(retry(&messages, "AB-123"), "{file}");
            messages.extend(read("second", file, "stock"));
            assert!(!retry(&messages, "AB-123"), "{file}");
        }
    }

    #[test]
    fn a_list_can_include_files_without_extensions() {
        for (list, first, second) in [
            ("colours.txt and SELECTION", "colours.txt", "SELECTION"),
            ("selection and colours.txt", "colours.txt", "selection"),
            ("colours.txt, 'my selection'", "colours.txt", "my selection"),
            ("colours and selection", "colours", "selection"),
        ] {
            let prompt = format!("Use read_file on {list}. Return only the selected colour.");
            let mut messages = lookup(&prompt, first, "west=BLUE");
            assert!(retry(&messages, "BLUE"), "{list}");
            messages.extend(read("second", second, "chosen=west"));
            assert!(!retry(&messages, "BLUE"), "{list}");
        }
        for instruction in ["return only", "reply with just", "respond with only"] {
            let prompt =
                format!("Use read_file on colours.txt and {instruction} the selected colour.");
            assert!(
                !retry(&lookup(&prompt, "colours.txt", "west=BLUE"), "BLUE"),
                "{instruction}"
            );
        }
        let prompt = "Read colours.txt and SELECTION with read_file. Return only the colour.";
        assert!(retry(&lookup(prompt, "colours.txt", "west=BLUE"), "BLUE"));
    }

    #[test]
    fn follow_up_reads_can_refer_to_files_already_named() {
        for instruction in [
            "Read it",
            "Consult it",
            "Read it again",
            "Read them",
            "Read both",
        ] {
            let prompt =
                format!("Use read_file on colours.txt. {instruction} and return only the colour.");
            let messages = lookup(&prompt, "colours.txt", "west=BLUE");
            assert!(!retry(&messages, "BLUE"), "{instruction}");
            assert!(retry(&messages, "RED"), "{instruction}");
        }
        let prompt = "Use read_file on colours.txt. Read it. Return only the colour.";
        assert!(!retry(&lookup(prompt, "colours.txt", "west=BLUE"), "BLUE"));
        for request in [
            "it and colours.txt",
            "colours.txt and it",
            "colours.txt. Read 'it'",
            "colours.txt. Read ./it",
            "colours.txt. Read the file it",
            "colours.txt. Read it and SELECTION",
            "colours.txt. Read SELECTION",
        ] {
            let prompt = format!("Use read_file on {request}. Return only the colour.");
            assert!(
                retry(&lookup(&prompt, "colours.txt", "west=BLUE"), "BLUE"),
                "{request}"
            );
        }
    }

    #[test]
    fn bare_filenames_still_require_a_completed_read() {
        for name in ["labels.ini", "`label list.ini`"] {
            let prompt = format!(
                "Use read_file on ./selection.txt and {name}. Return only the selected value."
            );
            let mut messages = lookup(&prompt, "./selection.txt", "west=BLUE");
            assert!(retry(&messages, "BLUE"));
            messages.extend(read("other", "Labels.ini", "chosen=west"));
            assert!(retry(&messages, "BLUE"));
            messages.extend(read("labels", name.trim_matches('`'), "chosen=west"));
            assert!(!retry(&messages, "BLUE"));
        }
        let mut messages = lookup("Use read_file on one.ini and two.txt.", "one.ini", "a");
        assert!(retry(&messages, "From one.ini."));
        messages.extend(read("two", "two.txt", "b"));
        assert!(!retry(&messages, "From one.ini."));
    }

    #[test]
    fn punctuation_is_part_of_a_complete_field() {
        let prompt = "Use read_file on ./stock.tsv. Return only the code for 71.";
        for value in ["AB-123", "42.75", "E_17"] {
            let data = format!("17,ABC-012\n71,{value}\n");
            let messages = lookup(prompt, "./stock.tsv", &data);
            assert!(!retry(&messages, value));
            assert!(retry(&messages, "ABC-012"));
            assert!(retry(&messages, &value[..2]));
            assert!(retry(&messages, &format!("{value}.")));
        }
        let cut = "71,AB-123\n\n[... truncated 95 characters ...]\n\n23";
        assert!(retry(&lookup(prompt, "./stock.tsv", cut), "AB-123"));
        assert!(retry(&lookup(prompt, "./stock.tsv", "71,---"), "---"));
    }

    #[test]
    fn a_short_answer_needs_every_requested_file() {
        let request = "Consult ./selection.txt and ./labels.ini with read_file. Return only the selected value.";
        let mut messages = lookup(request, "./labels.ini", "east=\"FOREST\"\nwest=\"BLUE\"");
        assert!(retry(&messages, "BLUE"));
        messages.extend(read("unrelated", "./other/selection.txt", "chosen=west"));
        assert!(retry(&messages, "BLUE"));
        messages.extend(read("selection", "./selection.txt", "chosen=west"));
        assert!(!retry(&messages, "BLUE"));
        assert!(retry(&messages, "BL"));
        assert!(retry(&messages, "MOSS"));
        let mut repeated = messages.clone();
        repeated.extend(read("second", "./labels.ini", "west=BLUE"));
        assert!(!retry(&repeated, "BLUE"));
        messages[2].content = Some(json!({"result": "west=BLUEBELL"}).to_string());
        assert!(retry(&messages, "BLUE"));
    }

    #[test]
    fn a_short_answer_can_be_grounded_in_the_requested_read() {
        let prompt =
            "Use read_file on ./stock.tsv. Which shelf holds item 71? Reply with just the code.";
        let data = "item\tshelf\n170\tRED\n71\tAMBER\n";
        let file = std::env::var_os("TERMINAL_CWD")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().expect("test directory"))
            .join("stock.tsv");
        for path in [
            "./stock.tsv",
            "stock.tsv",
            &file.to_string_lossy().replace('\\', "/"),
        ] {
            let messages = lookup(prompt, path, data);
            for answer in ["AMBER", " AMBER\n"] {
                assert!(!retry(&messages, answer), "{path}: {answer:?}");
            }
            for answer in [
                "RED",
                "AM",
                "BER",
                "amber",
                "AMBER RED",
                "RAIN",
                "It is AMBER.",
            ] {
                assert!(retry(&messages, answer), "{path}: {answer:?}");
            }
        }
        let messages = lookup(
            "Read /reports/key.txt and return only the value.",
            "/reports/key.txt",
            "0123",
        );
        assert!(!retry(&messages, "0123"));
        assert!(retry(&messages, "123"));
    }

    #[test]
    fn a_tool_result_cannot_stand_in_for_an_earlier_call() {
        let prompt = "Use read_file on ./records.csv. Return only the code for 23.";
        let mut messages = lookup(prompt, "./records.csv", "23,BIRCH");
        assert!(!retry(&messages, "BIRCH"));
        messages.swap(1, 2);
        assert!(retry(&messages, "BIRCH"));
        messages.swap(1, 2);
        messages[2].role = super::MessageRole::Assistant;
        assert!(retry(&messages, "BIRCH"));
        messages[2].role = super::MessageRole::Tool;
        messages[1].role = super::MessageRole::System;
        assert!(retry(&messages, "BIRCH"));
        for (id, path) in [("", "./records.csv"), ("ok", " ")] {
            let mut invalid = vec![Message::user(prompt)];
            invalid.extend(read(id, path, "23,BIRCH"));
            assert!(retry(&invalid, "BIRCH"));
        }
    }

    #[test]
    fn a_short_answer_still_needs_a_matching_current_read_and_request() {
        let prompt = "Read ./data/list.txt using read_file. Return only the colour for 27.";
        let data = "27,BLUE\n127,BLACK";
        let mut messages = lookup(prompt, "./data/list.txt", data);
        assert!(!retry(&messages, "BLUE"));
        assert!(retry(&messages, "BLACK"));
        for path in [
            "./other/list.txt",
            "list.txt",
            "./data/list.txt.bak",
            "./Data/list.txt",
        ] {
            assert!(retry(&lookup(prompt, path, data), "BLUE"), "{path}");
        }
        for other in [
            "Read ./data/list.txt using read_file and explain the colour for 27.",
            "Read ./data/list.txt using read_file. Compare with my_flag. Return only the colour.",
            "Read ./data/list.txt using read_file. Reply with just the colour for 9.",
            "Read ./data/list.txt using read_file. Return only the common colour of 27 and 127.",
            "Read ./data/list.txt using read_file. Return only the colour for 027.",
        ] {
            assert!(
                retry(&lookup(other, "./data/list.txt", data), "BLUE"),
                "{other}"
            );
        }
        messages.push(Message::user(prompt));
        assert!(retry(&messages, "BLUE"));
        messages.pop();
        messages[2].tool_call_id = Some("other".into());
        assert!(retry(&messages, "BLUE"));
        messages[2].tool_call_id = Some("read1".into());
        messages[2].content = Some(json!({"error": "partial read", "result": data}).to_string());
        assert!(retry(&messages, "BLUE"));
    }

    fn search(
        id: &str,
        pattern: &str,
        path: Option<&str>,
        body: serde_json::Value,
    ) -> [Message; 2] {
        let args = match path {
            Some(p) => json!({"pattern": pattern, "path": p}),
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

    #[test]
    fn hyphenated_filenames_stay_anchors_whilst_prose_tokens_do_not() {
        for prompt in [
            "Inspect package-lock.json and summarize its dependencies.",
            "Check docker-compose.yml for exposed ports.",
        ] {
            assert!(retry(&[Message::user(prompt)], "OK"), "{prompt}");
        }
        assert!(!retry(
            &[Message::user(
                "Please reply OK for short-0000 and v1.2.3-rc1."
            )],
            "OK"
        ));
    }

    #[test]
    fn wrong_search_pattern_and_searched_required_file_still_retry() {
        let prompt = "Use search_files with pattern CASE412 in /work/routes. Use read_file on the report it points to. Reply with just the uppercase code.";
        let hit = json!({"result": "CASE412=/work/report-b.txt"});
        let mut wrong_pat = vec![Message::user(prompt)];
        wrong_pat.extend(search(
            "s1",
            "CASE413",
            Some("/work/routes"),
            json!({"result": "CASE413=/work/report-b.txt"}),
        ));
        wrong_pat.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(retry(&wrong_pat, "ACORN"));

        let mut regex_pat = vec![Message::user(prompt)];
        regex_pat.extend(search(
            "s1",
            r"\bCASE412\b",
            Some("/work/routes"),
            hit.clone(),
        ));
        regex_pat.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(!retry(&regex_pat, "ACORN"));

        let extra_prompt = "Use search_files with pattern CASE412 in /work/routes. Use read_file on the report it points to. Read /work/other.txt too. Reply with just the uppercase code.";
        let mut searched_extra = vec![Message::user(extra_prompt)];
        searched_extra.extend(search("s1", "CASE412", Some("/work/routes"), hit));
        searched_extra.extend(search(
            "s2",
            "CASE412",
            Some("/work/other.txt"),
            json!({"result": "/work/other.txt:1:CASE412"}),
        ));
        searched_extra.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(retry(&searched_extra, "ACORN"));
    }

    #[test]
    fn wrong_text_or_json_index_entry_still_retries() {
        let prompt = "Use read_file on /work/index.txt to find the report for CASE412. Use read_file on the report it points to. Reply with just the uppercase code.";
        let text_idx = "CASE412=/work/a.txt\nCASE413=/work/b.txt\n";
        let mut wrong = lookup(prompt, "/work/index.txt", text_idx);
        wrong.extend(read("r2", "/work/b.txt", "result=MAPLE\n"));
        assert!(retry(&wrong, "MAPLE"));
        let mut right = lookup(prompt, "/work/index.txt", text_idx);
        right.extend(read("r2", "/work/a.txt", "result=CEDAR\n"));
        assert!(!retry(&right, "CEDAR"));

        let keyed_json = r#"{"CASE412":"/work/a.txt","CASE413":"/work/b.txt"}"#;
        let mut wrong_k = lookup(prompt, "/work/index.txt", keyed_json);
        wrong_k.extend(read("r2", "/work/b.txt", "result=MAPLE\n"));
        assert!(retry(&wrong_k, "MAPLE"));
        let mut right_k = lookup(prompt, "/work/index.txt", keyed_json);
        right_k.extend(read("r2", "/work/a.txt", "result=CEDAR\n"));
        assert!(!retry(&right_k, "CEDAR"));

        let num_prompt = "Use read_file on /work/index.json for record 412. Read the report it points to. Reply with just the uppercase code.";
        let arr_json = r#"{"entries":[{"id":412,"active":true,"report":"/work/a.txt"},{"id":413,"active":false,"report":"/work/b.txt"}]}"#;
        let mut wrong_n = lookup(num_prompt, "/work/index.json", arr_json);
        wrong_n.extend(read("r2", "/work/b.txt", "result=MAPLE\n"));
        assert!(retry(&wrong_n, "MAPLE"));
        let mut right_n = lookup(num_prompt, "/work/index.json", arr_json);
        right_n.extend(read("r2", "/work/a.txt", "result=CEDAR\n"));
        assert!(!retry(&right_n, "CEDAR"));

        let str_arr = r#"{"title":"Index for \"CASE412\" and CASE413","entries":[{"id":"CASE412","report":"/work/a.txt"},{"id":"CASE413","report":"/work/b.txt"}]}"#;
        let mut wrong_s = lookup(prompt, "/work/index.txt", str_arr);
        wrong_s.extend(read("r2", "/work/b.txt", "result=MAPLE\n"));
        assert!(retry(&wrong_s, "MAPLE"));
        let mut right_s = lookup(prompt, "/work/index.txt", str_arr);
        right_s.extend(read("r2", "/work/a.txt", "result=CEDAR\n"));
        assert!(!retry(&right_s, "CEDAR"));

        let def_json = r#"{"default":"CASE412","CASE412":{"paths":["/work/a.txt",1]},"CASE413":"/work/b.txt"}"#;
        let mut wrong_d = lookup(prompt, "/work/index.txt", def_json);
        wrong_d.extend(read("r2", "/work/b.txt", "result=MAPLE\n"));
        assert!(retry(&wrong_d, "MAPLE"));
        let mut right_d = lookup(prompt, "/work/index.txt", def_json);
        right_d.extend(read("r2", "/work/a.txt", "result=CEDAR\n"));
        assert!(!retry(&right_d, "CEDAR"));
    }

    #[test]
    fn glob_clause_pattern_connector_matched_file_and_duplicate_read_token() {
        let glob_prompt = "Use search_files for *.txt with pattern is CASE412 in /work/routes. Use read_file on the report it points to. Return only 1 uppercase code.";
        let mut matched = vec![Message::user(glob_prompt)];
        matched.extend(search(
            "s1",
            "CASE412",
            Some("/work/routes"),
            json!({"matches": [{"file": "/work/routes/b.txt", "content": "CASE412 result=ACORN"}]}),
        ));
        matched.extend(read("r1", "/work/routes/b.txt", "CASE412 result=ACORN\n"));
        assert!(!retry(&matched, "ACORN"));

        let dup_prompt = "Use search_files for /work/other.txt in /work/routes. Then read /work/other.txt. Return only the code.";
        let mut dup = vec![Message::user(dup_prompt)];
        dup.extend(search(
            "s1",
            "/work/other.txt",
            Some("/work/routes"),
            json!({"files": ["/work/routes/hit.txt"]}),
        ));
        dup.extend(read("r1", "/work/routes/hit.txt", "result=ACORN\n"));
        assert!(retry(&dup, "ACORN"));

        let nested_prompt = "Use search_files with pattern CASE412 in /work/routes. Use read_file on /work/routes/report-b.txt. Reply with just the uppercase code.";
        let mut nested = vec![Message::user(nested_prompt)];
        nested.extend(search(
            "s1",
            "CASE412",
            Some("/work/routes"),
            json!({"matches": [{"file": "/work/routes/report-b.txt", "content": "CASE412"}]}),
        ));
        nested.extend(read("r1", "/work/routes/report-b.txt", "result=ACORN\n"));
        assert!(!retry(&nested, "ACORN"));

        let verb_pat_prompt = "Use search_files with pattern read in /work/routes. Use read_file on the report it points to. Return only the code.";
        let mut verb_pat = vec![Message::user(verb_pat_prompt)];
        verb_pat.extend(search(
            "s1",
            "read",
            Some("/work/routes"),
            json!({"result": "read -> /work/report-b.txt"}),
        ));
        verb_pat.extend(read("r1", "/work/report-b.txt", "result=ACORN\n"));
        assert!(!retry(&verb_pat, "ACORN"));
    }

    #[test]
    fn multi_row_reports_and_emphasized_filenames_stay_grounded() {
        let row_prompt = "Use read_file on /work/index.txt for record 412. Read the report it points to. Return only the code.";
        let mut multi_row = lookup(row_prompt, "/work/index.txt", "412=/work/a.txt\n");
        multi_row.extend(read("r2", "/work/a.txt", "412,CEDAR\n413,MAPLE\n"));
        assert!(retry(&multi_row, "MAPLE"));
        assert!(!retry(&multi_row, "CEDAR"));

        let mut hdr_row = lookup(row_prompt, "/work/index.txt", "412=/work/a.txt\n");
        hdr_row.extend(read("r2", "/work/a.txt", "record=412\nresult=CEDAR\n"));
        assert!(!retry(&hdr_row, "CEDAR"));

        let alpha_prompt = "Use read_file on /work/index.txt for CASE412. Read the report it points to. Return only the code.";
        let mut alpha_row = lookup(alpha_prompt, "/work/index.txt", "CASE412=/work/a.txt\n");
        alpha_row.extend(read(
            "r2",
            "/work/a.txt",
            "CASE412,7,CEDAR\nCASE413,MAPLE\n",
        ));
        assert!(retry(&alpha_row, "MAPLE"));
        assert!(!retry(&alpha_row, "CEDAR"));

        let mut emph = lookup(
            "Use read_file on colours.txt and **selection.txt**. Return only the colour.",
            "colours.txt",
            "west=BLUE\n",
        );
        assert!(retry(&emph, "BLUE"));
        emph.extend(read("r2", "selection.txt", "side=west\n"));
        assert!(!retry(&emph, "BLUE"));

        let just_id = lookup(
            "Use read_file on stock.tsv to look up just 71. Return only the code.",
            "stock.tsv",
            "17,RED\n71,AMBER\n",
        );
        assert!(retry(&just_id, "RED"));
        assert!(!retry(&just_id, "AMBER"));
    }
}
