// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use serde_json::json;

use super::*;

#[tokio::test]
async fn about_reports_gate_results_and_the_latest_local_sync_evidence() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::evidence_reports_contract::about_reports_gate_results_and_the_latest_local_sync_evidence",
    ) {
        return;
    }
    let home = hermes_config::hermes_home();
    let mut app = build_test_app_with_stream(&home).await;
    let source = home.join("fixture-source");
    let parity = source.join("docs/parity");
    let reports = source.join(".sync-reports");
    std::fs::create_dir_all(&parity).unwrap();
    std::env::set_var("HERMES_REPO_ROOT", &source);
    let empty = command_output(&mut app, "/about", &[]).await;
    assert!(empty.contains("Gate status (release/ci): unknown/unknown"));
    assert!(empty.contains("Latest sync report: none"));

    for (name, value) in [
        (
            "workstream-status.json",
            json!({"upstream_ref":"fixture-ref", "upstream_sha":"fixture-upstream", "generated_at_utc":"fixture-generated"}),
        ),
        (
            "upstream-missing-queue.json",
            json!({"summary":{"by_disposition":{"pending":2, "ported":4, "superseded":1}}}),
        ),
        (
            "global-parity-proof.json",
            json!({"release_gate":{"pass":true}, "ci_gate":{"pass":false}}),
        ),
    ] {
        std::fs::write(parity.join(name), value.to_string()).unwrap();
    }
    std::fs::create_dir_all(&reports).unwrap();
    std::fs::write(reports.join("upstream-sync-01.txt"), "origin_sha: obsolete").unwrap();
    std::fs::write(reports.join("upstream-sync-zz.json"), "irrelevant").unwrap();
    std::fs::write(
        reports.join("upstream-sync-02.txt"),
        "origin_sha: fixture-origin\nupstream_sha: fixture-target\ntimestamp_utc: fixture-timestamp\n\n## Pending Upstream Commits\n\n```\na fixture one\n\nb fixture two\n```\nignored",
    )
    .unwrap();
    let about = command_output(&mut app, "/about", &[]).await;
    for expected in [
        "Upstream ref: fixture-ref",
        "Upstream sha: fixture-upstream",
        "Workstream report generated_at: fixture-generated",
        "Queue (pending/ported/superseded): 2/4/1",
        "Gate status (release/ci): yes/no",
        "Latest sync report: upstream-sync-02.txt",
        "Latest sync timestamp_utc: fixture-timestamp",
        "Latest report origin_sha: fixture-origin",
        "Latest report upstream_sha: fixture-target",
        "Pending upstream commits in latest report: 2",
    ] {
        assert!(about.contains(expected), "{about}");
    }
}

#[tokio::test]
async fn session_usage_and_compaction_commands_report_runtime_state() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::evidence_reports_contract::session_usage_and_compaction_commands_report_runtime_state",
    ) {
        return;
    }
    let home = hermes_config::hermes_home();
    let mut app = build_test_app_with_stream(&home).await;
    app.messages = vec![
        hermes_core::Message::user("question"),
        hermes_core::Message::assistant("response"),
    ];
    let usage = command_output(&mut app, "/usage", &[]).await;
    assert!(usage.contains("provider usage metadata unavailable"));
    assert!(usage.contains("unavailable until a provider returns usage metadata"));
    app.last_usage = Some(hermes_core::UsageStats {
        prompt_tokens: 11,
        completion_tokens: 7,
        total_tokens: 18,
        ..Default::default()
    });
    app.session_usage = Some(hermes_core::UsageStats {
        prompt_tokens: 30,
        completion_tokens: 20,
        total_tokens: 50,
        ..Default::default()
    });
    let usage = command_output(&mut app, "/usage", &[]).await;
    assert!(usage.contains("Last response: 11 prompt / 7 completion / 18 total tokens"));
    assert!(usage.contains("Actual session: 30 prompt / 20 completion / 50 total tokens"));
    let status = command_output(&mut app, "/status", &[]).await;
    for (label, value) in [("Turns", "1"), ("Messages", "2"), ("Est. tokens", "~4")] {
        assert!(status.lines().any(|line| {
            line.split_once(':')
                .is_some_and(|(key, field)| key.trim() == label && field.trim() == value)
        }));
    }
    for (args, expected) in [
        (&[][..], "ContextLattice governance: advisory."),
        (&["governance"], "Usage: `/autocompact governance"),
        (&["governance", "STRICT"], "mode set to `enforce`"),
        (&["status"], "ContextLattice governance: enforce."),
        (&["governance", "typo"], "Unknown governance mode 'typo'"),
        (&["governance", "off"], "mode set to `off`"),
        (&["show"], "ContextLattice governance: off."),
        (&["now"], "Context too small to compress (2 messages)."),
        (&["help"], "run immediate compaction pass"),
        (&["typo"], "Unknown /autocompact action 'typo'"),
    ] {
        let output = command_output(&mut app, "/autocompact", args).await;
        assert!(output.contains(expected), "{args:?}: {output}");
    }

    let rest = "\nIt compresses the conversation when it passes 80% of the context limit.\n\
         It checks before the first model call of a turn and after tool calls.\n\
         ContextLattice governance: off.\n\
         To compress now, use `/autocompact now` or `/compress`.";
    assert_eq!(
        command_output(&mut app, "/autocompact", &["status"]).await,
        format!("Automatic compression: on.{rest}")
    );
    {
        let mut watch = app.agent.refill_watch();
        for _ in 0..4 {
            watch.note_compacted();
            watch.note_reading(9_990, 10_000);
            watch.gate(10_001, 10_000, 12_500);
        }
    }
    assert_eq!(
        command_output(&mut app, "/autocompact", &["status"]).await,
        format!(
            "Automatic compression: paused, because the last few runs freed little space. Use `/compress <topic>` or `/new`.{rest}"
        )
    );
}

#[tokio::test]
async fn studio_verifies_replay_logs_and_diffs_export_hash_sets() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::evidence_reports_contract::studio_verifies_replay_logs_and_diffs_export_hash_sets",
    ) {
        return;
    }
    let home = hermes_config::hermes_home();
    let mut app = build_test_app_with_stream(&home).await;
    let replay_dir = home.join("logs/replay");
    let log = replay_dir.join(format!("{}.jsonl", app.session_id));
    let status = command_output(&mut app, "/studio", &["replay"]).await;
    assert!(
        status.contains(&format!("session={}", app.session_id)),
        "{status}"
    );
    assert!(
        status.contains(&format!("replay_log={}", log.display())),
        "{status}"
    );
    assert!(status.contains("replay_exists=false"), "{status}");
    assert_eq!(
        command_output(&mut app, "/studio", &["replay", "verify"]).await,
        format!("Replay file not found: {}", log.display())
    );
    std::fs::create_dir_all(&replay_dir).unwrap();
    let first = json!({"seq":1,"event":"start","prev_hash":"root","event_hash":"h1"});
    let second = json!({"seq":2,"event":"end","prev_hash":"h1","event_hash":"h2"});
    std::fs::write(&log, format!("{first}\n{second}\n")).unwrap();
    let status = command_output(&mut app, "/studio", &["replay", "verify"]).await;
    assert!(
        status.ends_with("entries=2\nparse_errors=0\nchain_breaks=0\nstatus=pass"),
        "{status}"
    );
    let a = home.join("export-a.json");
    let b = home.join("export-b.json");
    let a_arg = a.to_str().unwrap();
    let b_arg = b.to_str().unwrap();
    let output = command_output(&mut app, "/raw", &["trace", "export", "2", a_arg]).await;
    assert!(output.contains("rows: 2"), "{output}");
    std::fs::write(
        &b,
        json!({"rows":[second.clone(),second,{"event_hash":"h3"},{"event_hash":3}]}).to_string(),
    )
    .unwrap();
    assert_eq!(
        command_output(&mut app, "/studio", &["replay", "verify", b_arg]).await,
        format!("Replay export verification\npath={b_arg}\nrows=4\nstatus=ok")
    );
    let diff = command_output(&mut app, "/studio", &["replay", "diff", a_arg, b_arg]).await;
    assert_eq!(
        diff,
        format!("Replay diff\nA={a_arg} rows=2 hashes=2\nB={b_arg} rows=4 hashes=2\noverlap_hashes=1\nonly_in_a=1\nonly_in_b=1")
    );
    std::fs::write(&b, json!({"rows":[]}).to_string()).unwrap();
    let empty = command_output(&mut app, "/studio", &["replay", "verify", b_arg]).await;
    assert!(empty.ends_with("rows=0\nstatus=empty"), "{empty}");
    std::fs::write(
        &log,
        format!(
            "{first}\ninvalid row\n{}\n",
            json!({"prev_hash":"wrong","event_hash":"h2"})
        ),
    )
    .unwrap();
    let status = command_output(&mut app, "/studio", &["replay", "verify"]).await;
    assert!(
        status.ends_with("entries=2\nparse_errors=1\nchain_breaks=1\nstatus=fail"),
        "{status}"
    );
    let usage = command_output(&mut app, "/studio", &["replay", "diff", a_arg]).await;
    assert_eq!(
        usage,
        "Usage: /studio replay diff <export_a.json> <export_b.json>"
    );
}

#[tokio::test]
async fn specpatch_reports_failed_candidates_and_stops_at_the_first_verified_fixture() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::evidence_reports_contract::specpatch_reports_failed_candidates_and_stops_at_the_first_verified_fixture",
    ) {
        return;
    }
    let home = hermes_config::hermes_home();
    let mut app = build_test_app_with_stream(&home).await;
    let verify = r#"if test -f "$HERMES_HOME/selected-fixture.txt"; then printf 'verified fixture\n'; else printf 'missing fixture\n' >&2; exit 3; fi"#;
    let failed = "printf 'apply output\\n'; printf 'apply diagnostic\\n' >&2; exit 7";
    let selected = r#"printf 'selected fixture\n' > "$HERMES_HOME/selected-fixture.txt""#;
    let later = r#"printf 'later fixture\n' > "$HERMES_HOME/later-fixture.txt""#;

    app.input_history
        .push(format!("/specpatch {verify} | {failed}"));
    let output = command_output(&mut app, "/specpatch", &[]).await;
    assert!(
        output.contains(
            "apply_exit=7\n    apply_stdout=apply output\n    apply_stderr=apply diagnostic"
        ),
        "{output}"
    );
    assert!(
        output.contains("verify_exit=3\n    verify_stderr=missing fixture\n    Anything this candidate changed is still in place, and later candidates run on top of it.\n"),
        "{output}"
    );
    assert!(
        output.ends_with("No candidate passed verify command."),
        "{output}"
    );
    assert!(!output.lines().any(|line| line.starts_with("winner=")));
    assert!(!home.join("selected-fixture.txt").exists());

    app.input_history.push(format!(
        "/specpatch {verify} | {failed} | {selected} | {later}"
    ));
    let output = command_output(&mut app, "/specpatch", &[]).await;
    assert!(output.contains("[2] candidate:"), "{output}");
    assert!(
        output.contains("verify_exit=0\n    verify_stdout=verified fixture"),
        "{output}"
    );
    assert!(output.ends_with(&format!("winner={selected}")), "{output}");
    assert_eq!(output.matches("still in place").count(), 1, "{output}");
    assert!(!output.contains("[3] candidate:"), "{output}");
    assert_eq!(
        std::fs::read_to_string(home.join("selected-fixture.txt")).unwrap(),
        "selected fixture\n"
    );
    assert!(!home.join("later-fixture.txt").exists());

    // A quoted command keeps its pipe instead of losing half of it to a candidate.
    let piped = r#"printf 'one\ntwo\n' | grep two > "$HERMES_HOME/piped-fixture.txt""#;
    app.input_history.push(format!(
        r#"/specpatch 'test -s "$HERMES_HOME/piped-fixture.txt"' | "{}""#,
        piped.replace('"', "\\\"")
    ));
    let output = command_output(&mut app, "/specpatch", &[]).await;
    assert!(output.ends_with(&format!("winner={piped}")), "{output}");
    assert_eq!(
        std::fs::read_to_string(home.join("piped-fixture.txt")).unwrap(),
        "two\n"
    );

    app.input_history
        .push(format!("/specpatch false | 'touch \"{}\"", home.join("unrun").display()));
    assert_eq!(
        command_output(&mut app, "/specpatch", &[]).await,
        "A quote is not closed, so nothing was run. Close it, then run /specpatch again."
    );
    assert!(!home.join("unrun").exists());
    app.input_history.push("/specpatch".to_string());
    assert_eq!(
        command_output(&mut app, "/specpatch", &[]).await,
        "Usage: /specpatch <verify_cmd> | <candidate_cmd_1> | <candidate_cmd_2> ...\nPut quotes around a command that has a | in it: \"cargo test | tee test.log\" | \"git apply fix.patch\""
    );
}

#[test]
fn specpatch_splits_only_at_bars_between_commands() {
    for (line, expected) in [
        ("a | b|c", &["a", "b", "c"][..]),
        (" | a || b || c | | d", &["a || b || c", "d"]),
        (r#""a | b" | 'c | "d'"#, &["a | b", r#"c | "d"#]),
        (r#"echo "a | \" | b" | c"#, &[r#"echo "a | \" | b""#, "c"]),
        (r"grep a\|b | grep \' | c", &[r"grep a\|b", r"grep \'", "c"]),
        (r"echo '\' | b", &[r"echo '\'", "b"]),
        (r#""a b" c | "d""#, &[r#""a b" c"#, "d"]),
        ("a b", &["a b"]),
        // Quotes around only part of a command stay on it.
        (r#""a b">c | "d e"&&f"#, &[r#""a b">c"#, r#""d e"&&f"#]),
        (r#""a b"'c' | d="e f""#, &[r#""a b"'c'"#, r#"d="e f""#]),
        // An inner single quote does not end them.
        (r"'a '\''b|c'\'' d' | e", &["a 'b|c' d", "e"]),
        (r#""a"\''b' | c"#, &[r#""a"\''b'"#, "c"]),
    ] {
        assert_eq!(split_specpatch_commands(line).unwrap(), expected, "{line}");
    }
    for line in ["a | 'b", r#"a | "b' | c"#] {
        assert_eq!(split_specpatch_commands(line), None, "{line}");
    }
}

#[tokio::test]
async fn heatmap_counts_git_files_and_ranks_transcript_and_ledger_evidence() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::evidence_reports_contract::heatmap_counts_git_files_and_ranks_transcript_and_ledger_evidence",
    ) {
        return;
    }
    let home = hermes_config::hermes_home();
    let mut app = build_test_app_with_stream(&home).await;
    let repo = home.join("repo");
    let repo_arg = repo.to_str().unwrap();
    assert_eq!(
        command_output(&mut app, "/heatmap", &[repo_arg]).await,
        format!("Repo path does not exist: {repo_arg}")
    );
    std::fs::create_dir_all(&repo).unwrap();
    std::env::set_var("GIT_CONFIG_GLOBAL", home.join("unused-gitconfig"));
    std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    std::env::set_var("GIT_ATTR_NOSYSTEM", "1");
    std::env::set_var("GIT_ALLOW_PROTOCOL", "file");
    let git = |args: &[&str]| run_git(&repo, args);
    git(&["init", "-q", "--template="]);
    for file in [
        "covered.rs",
        "untouched-a.rs",
        "untouched-b.rs",
        "also-covered.rs",
    ] {
        std::fs::write(repo.join(file), "Synthetic source").unwrap();
    }
    git(&[
        "add",
        "--",
        "covered.rs",
        "untouched-a.rs",
        "untouched-b.rs",
        "also-covered.rs",
    ]);
    let (tracked, percent) = if hermes_core::git::read_only_git(&repo).is_some() {
        (4, "50.00")
    } else {
        (0, "0.00")
    };
    let empty = command_output(&mut app, "/heatmap", &[repo_arg]).await;
    assert!(
        empty.contains(&format!("tracked_files={tracked}")),
        "{empty}"
    );
    assert!(
        empty.ends_with("- no evidence paths recorded yet"),
        "{empty}"
    );

    let ledger = home.join("alpha/objective_runtime_ledger.jsonl");
    std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
    std::fs::write(
        ledger,
        format!(
            "invalid row\n{}\n",
            json!({"evidence_files":[repo.join("covered.rs"),"also-covered.rs","absent.rs",home.join("outside.rs"),12]})
        ),
    )
    .unwrap();
    app.messages.push(hermes_core::Message::assistant(
        "Reviewed path=covered.rs and file=absent.rs; confirmed path=covered.rs",
    ));
    std::env::set_var("HERMES_REPO_ROOT", &repo);
    let report = command_output(&mut app, "/heatmap", &[]).await;
    assert!(report.contains(&format!("repo_root={repo_arg}\ntracked_files={tracked}\nobserved_paths=3\nverified_existing_paths=2 ({percent}% coverage of tracked files)")), "{report}");
    let evidence = report
        .lines()
        .filter(|line| line.starts_with("- hits="))
        .collect::<Vec<_>>();
    assert_eq!(
        evidence,
        [
            "- hits=3    exists=true path=covered.rs",
            "- hits=2    exists=false path=absent.rs",
            "- hits=1    exists=true path=also-covered.rs",
        ]
    );
}

fn run_git(repo: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
