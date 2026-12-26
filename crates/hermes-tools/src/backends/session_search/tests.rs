// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[cfg(test)]
mod tests {
    use super::SqliteSessionSearchBackend;
    use crate::tools::session_search::SessionSearchBackend;
    use rusqlite::Connection;
    use serde_json::Value;
    use tempfile::TempDir;

    #[test]
    fn truncation_keeps_the_match_when_lowercasing_changes_length() {
        // U+0130 is 2 bytes and lowercases to 3, so byte offsets from the
        // lowercased copy pointed past the match in the original.
        let text = format!("{}needle{}", "\u{130}".repeat(30), "x".repeat(30));
        let cut = SqliteSessionSearchBackend::truncate_around_matches(&text, "NEEDLE", 20);
        let body = cut
            .trim_start_matches("...[earlier conversation truncated]...\n\n")
            .trim_end_matches("\n\n...[later conversation truncated]...");
        assert!(body.contains("needle"), "{cut}");
        assert_eq!(body.chars().count(), 20);
    }

    fn backend_with_db() -> (TempDir, SqliteSessionSearchBackend) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("sessions.db");
        let backend =
            SqliteSessionSearchBackend::new(db_path.to_str().expect("utf8 path")).expect("backend");
        (tmp, backend)
    }

    fn db_conn(tmp: &TempDir) -> Connection {
        Connection::open(tmp.path().join("sessions.db")).expect("open db")
    }

    fn no_fts_backend_with_seeded_db() -> SqliteSessionSearchBackend {
        let conn = Connection::open_in_memory().expect("open memory db");
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                model TEXT,
                platform TEXT DEFAULT 'cli',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                title TEXT,
                message_count INTEGER DEFAULT 0,
                parent_session_id TEXT,
                model_config TEXT,
                end_reason TEXT,
                ended_at TEXT,
                rewind_count INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT,
                tool_call_id TEXT,
                tool_calls TEXT,
                created_at TEXT NOT NULL,
                active INTEGER NOT NULL DEFAULT 1
            );
            CREATE INDEX idx_messages_session ON messages(session_id);",
        )
        .expect("schema");
        insert_session(
            &conn,
            "nofts-session",
            None,
            None,
            None,
            None,
            "2026-01-01T00:00:00Z",
        );
        insert_message(
            &conn,
            "nofts-session",
            "user",
            "uniquephrase only exists in plain messages",
        );
        SqliteSessionSearchBackend::from_open_connection(conn, false)
    }

    fn insert_session(
        conn: &Connection,
        id: &str,
        parent: Option<&str>,
        model_config: Option<&str>,
        end_reason: Option<&str>,
        ended_at: Option<&str>,
        created_at: &str,
    ) {
        conn.execute(
            "INSERT INTO sessions (
                id, model, platform, created_at, updated_at, title, message_count,
                parent_session_id, model_config, end_reason, ended_at
             )
             VALUES (?1, 'test/model', 'cli', ?6, ?6, ?1, 0, ?2, ?3, ?4, ?5)",
            rusqlite::params![id, parent, model_config, end_reason, ended_at, created_at],
        )
        .expect("insert session");
    }

    fn insert_message(conn: &Connection, session_id: &str, role: &str, content: &str) {
        insert_message_at(conn, session_id, role, content, "2026-01-01T00:00:30Z");
    }

    fn insert_message_at(
        conn: &Connection,
        session_id: &str,
        role: &str,
        content: &str,
        timestamp: &str,
    ) {
        conn.execute(
            "INSERT INTO messages (session_id, role, content, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![session_id, role, content, timestamp],
        )
        .expect("insert message");
        conn.execute(
            "UPDATE sessions SET message_count = (
                SELECT COUNT(*) FROM messages WHERE session_id = ?1 AND active = 1
             ) WHERE id = ?1",
            rusqlite::params![session_id],
        )
        .expect("update message count");
    }

    fn update_session_model_config(conn: &Connection, session_id: &str, model_config: &str) {
        conn.execute(
            "UPDATE sessions SET model_config = ?1 WHERE id = ?2",
            rusqlite::params![model_config, session_id],
        )
        .expect("update model_config");
    }

    fn update_session_platform(conn: &Connection, session_id: &str, platform: &str) {
        conn.execute(
            "UPDATE sessions SET platform = ?1 WHERE id = ?2",
            rusqlite::params![platform, session_id],
        )
        .expect("update platform");
    }

    fn insert_inactive_message(conn: &Connection, session_id: &str, role: &str, content: &str) {
        insert_message(conn, session_id, role, content);
        conn.execute(
            "UPDATE messages SET active = 0
             WHERE id = (SELECT MAX(id) FROM messages WHERE session_id = ?1)",
            rusqlite::params![session_id],
        )
        .expect("mark inactive");
        conn.execute(
            "UPDATE sessions SET message_count = (
                SELECT COUNT(*) FROM messages WHERE session_id = ?1 AND active = 1
             ) WHERE id = ?1",
            rusqlite::params![session_id],
        )
        .expect("update active count");
    }

    fn result_ids(output: &str) -> Vec<String> {
        let parsed: Value = serde_json::from_str(output).expect("json output");
        parsed["results"]
            .as_array()
            .expect("results")
            .iter()
            .filter_map(|item| {
                item.get("session_id")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
            })
            .collect()
    }

    fn parsed(output: &str) -> Value {
        serde_json::from_str(output).expect("json output")
    }

    #[test]
    fn format_timestamp_handles_none() {
        assert_eq!(
            SqliteSessionSearchBackend::format_timestamp(None),
            "unknown"
        );
    }

    #[test]
    fn format_timestamp_handles_unix_number() {
        let out = SqliteSessionSearchBackend::format_timestamp(Some("1700000000"));
        assert!(out.contains("2023") || out.contains("2024"));
        assert!(out.contains(" at "));
    }

    #[test]
    fn format_timestamp_handles_rfc3339() {
        let out = SqliteSessionSearchBackend::format_timestamp(Some("2026-01-02T03:04:05Z"));
        assert!(out.contains("2026"));
        assert!(out.contains(" at "));
    }

    #[test]
    fn legacy_epoch_timestamps_preserve_sign_and_reject_non_finite_values() {
        let before_epoch = "1969-12-31T23:59:59.75Z";
        let expected = hermes_core::time::parse_rfc3339(before_epoch).unwrap();
        assert_eq!(
            SqliteSessionSearchBackend::parse_timestamp_utc(Some(" -0.25 ")),
            Some(expected),
        );
        assert_eq!(
            SqliteSessionSearchBackend::format_timestamp(Some(" -0.25 ")),
            SqliteSessionSearchBackend::format_timestamp(Some(before_epoch)),
        );
        for raw in ["NaN", "inf", "-inf"] {
            assert!(SqliteSessionSearchBackend::parse_timestamp_utc(Some(raw)).is_none());
            assert_eq!(SqliteSessionSearchBackend::format_timestamp(Some(raw)), raw);
        }
    }

    #[test]
    fn out_of_range_epoch_stays_visible_without_becoming_a_session_timestamp() {
        let raw = " 1700000000000 ";
        assert!(SqliteSessionSearchBackend::parse_timestamp_utc(Some(raw)).is_none());
        assert_eq!(
            SqliteSessionSearchBackend::format_timestamp(Some(raw)),
            "1700000000000"
        );
    }

    #[test]
    fn transcript_keeps_assistant_text_when_tool_metadata_is_not_an_array() {
        let messages = [
            (
                "assistant".into(),
                "Recorded description".into(),
                Some(r#"{"name":"legacy-note"}"#.into()),
            ),
            (
                "assistant".into(),
                "Reported result".into(),
                Some(r#"[{"function":{"name":"report"}}]"#.into()),
            ),
        ];
        assert_eq!(
            SqliteSessionSearchBackend::format_conversation(&messages),
            "[ASSISTANT]: Recorded description\n\n[ASSISTANT]: [Called: report]\n\n[ASSISTANT]: Reported result"
        );
    }

    #[tokio::test]
    async fn recent_mode_keeps_marked_branch_visible_after_parent_reended() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "parent",
            None,
            None,
            Some("tui_shutdown"),
            Some("2026-01-01T00:00:20Z"),
            "2026-01-01T00:00:00Z",
        );
        insert_session(
            &conn,
            "branch",
            Some("parent"),
            Some(r#"{"_branched_from":"parent"}"#),
            None,
            None,
            "2026-01-01T00:00:10Z",
        );
        insert_message(&conn, "branch", "user", "branch work must stay visible");

        let output = backend.search(None, None, 5, None).await.expect("recent");
        let ids = result_ids(&output);

        assert!(ids.contains(&"branch".to_string()), "{output}");
    }

    #[tokio::test]
    async fn recent_mode_keeps_legacy_branch_visible() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "parent",
            None,
            None,
            Some("branched"),
            Some("2026-01-01T00:00:05Z"),
            "2026-01-01T00:00:00Z",
        );
        insert_session(
            &conn,
            "legacy-branch",
            Some("parent"),
            None,
            None,
            None,
            "2026-01-01T00:00:06Z",
        );
        insert_message(&conn, "legacy-branch", "user", "legacy branch work");

        let output = backend.search(None, None, 5, None).await.expect("recent");
        let ids = result_ids(&output);

        assert!(ids.contains(&"legacy-branch".to_string()), "{output}");
    }

    #[tokio::test]
    async fn recent_mode_hides_unmarked_child_sessions() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "parent",
            None,
            None,
            Some("completed"),
            Some("2026-01-01T00:00:05Z"),
            "2026-01-01T00:00:00Z",
        );
        insert_session(
            &conn,
            "subagent-child",
            Some("parent"),
            None,
            None,
            None,
            "2026-01-01T00:00:01Z",
        );
        insert_message(&conn, "subagent-child", "assistant", "internal child work");

        let output = backend.search(None, None, 5, None).await.expect("recent");
        let ids = result_ids(&output);

        assert!(!ids.contains(&"subagent-child".to_string()), "{output}");
    }

    #[tokio::test]
    async fn search_keeps_marked_branch_result_on_branch_session() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "parent",
            None,
            None,
            Some("tui_shutdown"),
            Some("2026-01-01T00:00:20Z"),
            "2026-01-01T00:00:00Z",
        );
        insert_message(&conn, "parent", "user", "parent only message");
        insert_session(
            &conn,
            "branch",
            Some("parent"),
            Some(r#"{"_branched_from":"parent"}"#),
            None,
            None,
            "2026-01-01T00:00:10Z",
        );
        insert_message(&conn, "branch", "user", "unique branch phrase");

        let output = backend
            .search(Some("unique"), None, 5, None)
            .await
            .expect("search");
        let ids = result_ids(&output);

        assert_eq!(ids.first().map(String::as_str), Some("branch"), "{output}");
    }

    #[tokio::test]
    async fn search_matches_session_id_before_content_hits() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "20260603_090200_exact",
            None,
            None,
            None,
            None,
            "2026-06-03T09:02:00Z",
        );
        insert_message(
            &conn,
            "20260603_090200_exact",
            "user",
            "ordinary message without the numeric query",
        );
        insert_session(
            &conn,
            "content-session",
            None,
            None,
            None,
            None,
            "2026-06-03T09:03:00Z",
        );
        insert_message(
            &conn,
            "content-session",
            "assistant",
            "20260603 appears only in this transcript",
        );

        let output = backend
            .search(Some("20260603"), None, 2, None)
            .await
            .expect("search");
        let ids = result_ids(&output);

        assert_eq!(
            ids,
            vec![
                "20260603_090200_exact".to_string(),
                "content-session".to_string()
            ],
            "{output}"
        );
    }

    #[tokio::test]
    async fn search_sanitizes_colon_queries_for_fts5() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "colon-search-session",
            None,
            None,
            None,
            None,
            "2026-06-03T09:02:00Z",
        );
        insert_message(
            &conn,
            "colon-search-session",
            "user",
            "workspace:hermes contains a literal colon token",
        );

        let output = backend
            .search(Some("workspace:hermes"), None, 5, None)
            .await
            .expect("colon query should not be parsed as an FTS5 column filter");
        let ids = result_ids(&output);

        assert_eq!(ids, vec!["colon-search-session".to_string()], "{output}");
    }

    #[tokio::test]
    async fn empty_model_summaries_keep_raw_session_previews() {
        use std::net::SocketAddr;
        use std::time::Duration;
        use wiremock::matchers::{body_string_contains, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        const CHILD: &str = "REFORMED_SESSION_SUMMARY_FIXTURE_CHILD";
        const SHORT_NOTE: &str = "fixturetopic retains a short note";
        const LONG_ENDING: &str = "ending-outside-preview";
        let Ok(address) = std::env::var(CHILD) else {
            let server = MockServer::start().await;
            let empty = ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "  "}}]
            }));
            for content in [SHORT_NOTE, LONG_ENDING] {
                Mock::given(method("POST"))
                    .and(path("/chat/completions"))
                    .and(body_string_contains(content))
                    .and(body_string_contains("fixture-summary-model"))
                    .respond_with(empty.clone())
                    .expect(3)
                    .mount(&server)
                    .await;
            }

            let (_, module) = module_path!().split_once("::").unwrap();
            let test = format!("{module}::empty_model_summaries_keep_raw_session_previews");
            let executable = std::env::current_exe().unwrap(); // nosemgrep: rust.lang.security.current-exe.current-exe
            let mut child = tokio::process::Command::new(executable);
            child
                .env_clear()
                .env(CHILD, server.address().to_string())
                .env("NO_PROXY", "127.0.0.1,::1")
                .env("HERMES_SESSION_SEARCH_SUMMARY_BASE_URL", server.uri())
                .env("HERMES_SESSION_SEARCH_SUMMARY_API_KEY", "fixture-only")
                .envs(std::env::var_os("LLVM_PROFILE_FILE").map(|mut file| {
                    let pattern = file.to_string_lossy();
                    if !pattern.contains("%p") && !pattern.contains("%m") {
                        file.push(".%p.profraw");
                    }
                    ("LLVM_PROFILE_FILE", file)
                }))
                .envs(["TMPDIR", "TEMP", "TMP", "SystemRoot"].into_iter().filter_map(|name| {
                    std::env::var_os(name).map(|value| (name, value))
                }))
                .kill_on_drop(true)
                .args(["--exact", &test, "--color", "never"]);
            let output = tokio::time::timeout(Duration::from_secs(20), child.output())
                .await
                .expect("session search fixture deadline")
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains(&format!("test {test} ... ok")),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let address: SocketAddr = address.parse().expect("summary fixture socket address");
        assert!(address.ip().is_loopback());
        hermes_core::runtime_env::set("HERMES_SESSION_SEARCH_SUMMARY_MODEL", "fixture-summary-model");
        assert!(std::env::var("HERMES_SESSION_SEARCH_SUMMARY_BASE_URL")
            .is_ok_and(|url| url == format!("http://{address}")));

        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        let long = format!("fixturetopic {}{LONG_ENDING}", "notes ".repeat(100));
        for (id, text) in [("short-fixture", SHORT_NOTE), ("long-fixture", long.as_str())] {
            insert_session(&conn, id, None, None, None, None, "2026-01-01T00:00:00Z");
            insert_message(&conn, id, "user", text);
        }
        let output = backend.search(Some("fixturetopic"), None, 5, None).await.unwrap();
        let response: Value = serde_json::from_str(&output).unwrap();
        let results = response["results"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        let preview = |id: &str| {
            let row = results.iter().find(|row| row["session_id"] == id).unwrap();
            let summary = row["summary"].as_str().unwrap();
            summary.strip_prefix("[Raw preview — summarization unavailable]\n").unwrap()
        };
        assert!(preview("short-fixture").contains(SHORT_NOTE));
        let truncated = preview("long-fixture");
        assert!(truncated.starts_with("[USER]: fixturetopic"));
        assert!(truncated.ends_with("…[truncated]"));
        assert!(!truncated.contains(LONG_ENDING));
    }

    /// Searches with a summary service at `address`, on a profile that forbids the cloud.
    fn summary_under_a_forbidden_cloud(address: &str, model: &str) -> String {
        let vars = [
            ("HERMES_SESSION_SEARCH_SUMMARY_BASE_URL", address),
            ("HERMES_SESSION_SEARCH_SUMMARY_API_KEY", "fixture"),
            ("HERMES_SESSION_SEARCH_SUMMARY_MODEL", model),
        ];
        crate::cloud_guard::tests::with_cloud_forbidden(&vars, async {
            let (tmp, backend) = backend_with_db();
            let conn = db_conn(&tmp);
            insert_session(&conn, "old", None, None, None, None, "2026-01-01T00:00:00Z");
            insert_message(&conn, "old", "user", "fixturetopic is private");
            let started = std::time::Instant::now();
            let found = backend.search(Some("fixturetopic"), None, 5, None).await.unwrap();
            // The waits between the tries of a summary that fails add up to 3 seconds.
            assert!(started.elapsed() < std::time::Duration::from_secs(3));
            let found: Value = serde_json::from_str(&found).unwrap();
            found["results"][0]["summary"].as_str().unwrap().to_string()
        })
    }

    #[test]
    fn chat_search_shows_plain_extracts_when_the_cloud_is_forbidden() {
        let shown = summary_under_a_forbidden_cloud(crate::cloud_guard::tests::ELSEWHERE, "gemma4");
        assert!(shown.starts_with("[Raw preview"), "{shown}");
        assert!(shown.contains("fixturetopic is private"), "{shown}");
    }

    #[test]
    fn chat_search_keeps_its_summaries_from_a_service_on_this_computer() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let reply = serde_json::json!({"choices": [{"message": {"content": "A summary."}}]});
        let server = runtime.block_on(crate::cloud_guard::tests::stand_in(reply));
        assert_eq!(summary_under_a_forbidden_cloud(&server.uri(), "gemma4"), "A summary.");
    }

    #[tokio::test]
    async fn damaged_ranked_index_falls_back_to_active_messages_with_the_requested_role() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        for id in ["fox-river", "assistant-session", "rewound-session"] {
            insert_session(&conn, id, None, None, None, None, "2026-01-01T00:00:00Z");
        }
        insert_message(&conn, "fox-river", "user", "orphanword survivor");
        let row_id = conn.last_insert_rowid();
        insert_message(&conn, "assistant-session", "assistant", "orphanword reply");
        insert_inactive_message(&conn, "rewound-session", "user", "orphanword rewind");
        // Removing only one indexed token leaves the other posting without its docsize row.
        conn.execute(
            "INSERT INTO messages_fts(messages_fts, rowid, content) VALUES ('delete', ?1, 'survivor')",
            [row_id],
        )
        .expect("damage the index without changing the message");

        let output = backend
            .search(Some("orphanword"), Some("user"), 5, None)
            .await
            .expect("search with a damaged full-text index");
        assert_eq!(result_ids(&output), ["fox-river"], "{output}");
        assert_eq!(parsed(&output)["search_degraded"], "fts5_corrupt");
    }

    #[test]
    fn deleted_and_edited_messages_keep_the_index_matching_them() {
        let (tmp, _backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(&conn, "edited", None, None, None, None, "2026-01-01T00:00:00Z");
        insert_message(&conn, "edited", "user", "kilo nectarine");
        insert_message(&conn, "edited", "user", "lima olive");
        conn.execute(
            "UPDATE messages SET content = 'mike peach' WHERE content = 'kilo nectarine'",
            [],
        )
        .expect("edit a message");
        conn.execute("DELETE FROM messages WHERE content = 'lima olive'", [])
            .expect("delete a message");

        conn.execute(
            "INSERT INTO messages_fts(messages_fts, rank) VALUES('integrity-check', 1)",
            [],
        )
        .expect("the index matches messages");
    }

    #[tokio::test]
    async fn no_fts_backend_still_supports_session_id_lookup() {
        let backend = no_fts_backend_with_seeded_db();

        let output = backend
            .search(Some("nofts-session"), None, 5, None)
            .await
            .expect("search");
        let value = parsed(&output);

        assert_eq!(result_ids(&output), vec!["nofts-session".to_string()]);
        assert_eq!(value["search_degraded"], "fts5_unavailable");
    }

    #[tokio::test]
    async fn no_fts_backend_degrades_content_search_to_empty_success() {
        let backend = no_fts_backend_with_seeded_db();

        let output = backend
            .search(Some("uniquephrase"), None, 5, None)
            .await
            .expect("search");
        let value = parsed(&output);

        assert_eq!(value["success"], true);
        assert_eq!(value["count"], 0);
        assert_eq!(value["search_degraded"], "fts5_unavailable");
    }

    #[tokio::test]
    async fn an_index_that_cannot_be_used_is_not_searched() {
        let (tmp, _backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(&conn, "indexed", None, None, None, None, "2026-01-01T00:00:00Z");
        insert_message(&conn, "indexed", "user", "kilo nectarine");
        let backend = SqliteSessionSearchBackend::from_open_connection(conn, false);

        let output = backend
            .search(Some("nectarine"), None, 5, None)
            .await
            .expect("search");
        assert_eq!(parsed(&output)["count"], 0, "{output}");
        assert_eq!(parsed(&output)["search_degraded"], "fts5_unavailable");
    }

    #[tokio::test]
    async fn search_ignores_inactive_rewound_messages() {
        let (_tmp, backend) = backend_with_db();
        backend.with_open_conn(|conn| {
            insert_session(
                conn,
                "rewound-search",
                None,
                None,
                None,
                None,
                "2026-01-01T00:00:00Z",
            );
            insert_message(conn, "rewound-search", "user", "visible active phrase");
            insert_inactive_message(conn, "rewound-search", "user", "hiddenrewoundphrase");
        });

        let output = backend
            .search(Some("hiddenrewoundphrase"), None, 5, None)
            .await
            .expect("search");
        let value = parsed(&output);

        assert_eq!(value["success"], true);
        assert_eq!(value["count"], 0);
    }

    #[tokio::test]
    async fn recent_preview_uses_latest_active_message() {
        let (_tmp, backend) = backend_with_db();
        backend.with_open_conn(|conn| {
            insert_session(
                conn,
                "rewound-recent",
                None,
                None,
                None,
                None,
                "2026-01-01T00:00:00Z",
            );
            insert_message(conn, "rewound-recent", "user", "visible preview");
            insert_inactive_message(conn, "rewound-recent", "user", "hidden preview");
        });

        let output = backend.search(None, None, 5, None).await.expect("recent");
        let value = parsed(&output);
        let preview = value["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["session_id"] == "rewound-recent")
            .and_then(|row| row["preview"].as_str())
            .unwrap();

        assert_eq!(preview, "visible preview");
    }

    #[tokio::test]
    async fn search_dedupes_session_id_and_content_hits_by_logical_session() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "20260603_090200_exact",
            None,
            None,
            None,
            None,
            "2026-06-03T09:02:00Z",
        );
        insert_message(
            &conn,
            "20260603_090200_exact",
            "user",
            "20260603 also appears in the content hit",
        );

        let output = backend
            .search(Some("20260603"), None, 5, None)
            .await
            .expect("search");
        let ids = result_ids(&output);

        assert_eq!(ids, vec!["20260603_090200_exact".to_string()], "{output}");
    }

    #[tokio::test]
    async fn search_session_id_resolves_compression_root_to_tip() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "20260602_235959_root99",
            None,
            None,
            Some("compression"),
            Some("2026-06-03T00:00:05Z"),
            "2026-06-02T23:59:59Z",
        );
        insert_message(&conn, "20260602_235959_root99", "user", "root segment");
        insert_session(
            &conn,
            "20260603_010000_tip01",
            Some("20260602_235959_root99"),
            None,
            None,
            None,
            "2026-06-03T00:00:06Z",
        );
        insert_message(&conn, "20260603_010000_tip01", "user", "continued segment");

        let output = backend
            .search(Some("root99"), None, 1, None)
            .await
            .expect("search");
        let ids = result_ids(&output);

        assert_eq!(ids, vec!["20260603_010000_tip01".to_string()], "{output}");
    }

    #[tokio::test]
    async fn search_session_id_resolves_compression_tip_created_before_parent_end() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "race-root",
            None,
            None,
            Some("compression"),
            Some("2026-06-03T00:00:30Z"),
            "2026-06-03T00:00:00Z",
        );
        insert_message(&conn, "race-root", "user", "root segment");
        insert_session(
            &conn,
            "race-cont",
            Some("race-root"),
            None,
            None,
            None,
            "2026-06-03T00:00:10Z",
        );
        insert_message_at(
            &conn,
            "race-cont",
            "user",
            "continuation persisted before parent ended_at",
            "2026-06-03T00:00:40Z",
        );

        let output = backend
            .search(Some("race-root"), None, 1, None)
            .await
            .expect("search");
        let ids = result_ids(&output);

        assert_eq!(ids, vec!["race-cont".to_string()], "{output}");
    }

    #[tokio::test]
    async fn search_session_id_prefers_live_race_continuation_over_closed_stale_sibling() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "stale-root",
            None,
            None,
            Some("compression"),
            Some("2026-06-03T00:00:30Z"),
            "2026-06-03T00:00:00Z",
        );
        insert_session(
            &conn,
            "stale-real",
            Some("stale-root"),
            None,
            None,
            None,
            "2026-06-03T00:00:10Z",
        );
        insert_message_at(
            &conn,
            "stale-real",
            "user",
            "live continuation",
            "2026-06-03T00:00:40Z",
        );
        insert_session(
            &conn,
            "stale-closed",
            Some("stale-root"),
            None,
            None,
            Some("2026-06-03T00:00:50Z"),
            "2026-06-03T00:00:45Z",
        );
        insert_message_at(
            &conn,
            "stale-closed",
            "user",
            "stale closed sibling with later message",
            "2026-06-03T00:00:55Z",
        );

        let output = backend
            .search(Some("stale-root"), None, 1, None)
            .await
            .expect("search");
        let ids = result_ids(&output);

        assert_eq!(ids, vec!["stale-real".to_string()], "{output}");
    }

    #[tokio::test]
    async fn search_session_id_excludes_branch_delegate_and_tool_children_from_tip() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "exclude-root",
            None,
            None,
            Some("compression"),
            Some("2026-06-03T00:00:10Z"),
            "2026-06-03T00:00:00Z",
        );
        insert_session(
            &conn,
            "exclude-cont",
            Some("exclude-root"),
            None,
            None,
            None,
            "2026-06-03T00:00:20Z",
        );
        insert_message_at(
            &conn,
            "exclude-cont",
            "user",
            "real continuation",
            "2026-06-03T00:01:00Z",
        );
        for (id, config, source, message_at) in [
            (
                "exclude-branch",
                Some(r#"{"_branched_from":"exclude-root"}"#),
                "cli",
                "2026-06-03T00:02:00Z",
            ),
            (
                "exclude-delegate",
                Some(r#"{"_delegate_from":"exclude-root"}"#),
                "cli",
                "2026-06-03T00:03:00Z",
            ),
            ("exclude-tool", None, "tool", "2026-06-03T00:04:00Z"),
        ] {
            insert_session(
                &conn,
                id,
                Some("exclude-root"),
                None,
                None,
                None,
                message_at,
            );
            if let Some(config) = config {
                update_session_model_config(&conn, id, config);
            }
            update_session_platform(&conn, id, source);
            insert_message_at(&conn, id, "user", "must not become tip", message_at);
        }

        let output = backend
            .search(Some("exclude-root"), None, 1, None)
            .await
            .expect("search");
        let ids = result_ids(&output);

        assert_eq!(ids, vec!["exclude-cont".to_string()], "{output}");
    }

    #[tokio::test]
    async fn search_session_id_treats_like_wildcards_literally() {
        let (tmp, backend) = backend_with_db();
        let conn = db_conn(&tmp);
        insert_session(
            &conn,
            "literal%id",
            None,
            None,
            None,
            None,
            "2026-06-03T09:02:00Z",
        );
        insert_message(&conn, "literal%id", "user", "literal percent id");
        insert_session(
            &conn,
            "literalXid",
            None,
            None,
            None,
            None,
            "2026-06-03T09:03:00Z",
        );
        insert_message(&conn, "literalXid", "user", "wildcard should not match");

        let output = backend
            .search(Some("%"), None, 1, None)
            .await
            .expect("search");
        let ids = result_ids(&output);

        assert_eq!(ids, vec!["literal%id".to_string()], "{output}");
    }

    fn fts_hits(tmp: &TempDir, word: &str) -> i64 {
        db_conn(tmp)
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                [word],
                |row| row.get(0),
            )
            .expect("fts count")
    }

    fn reopen(tmp: &TempDir) -> Result<SqliteSessionSearchBackend, hermes_core::ToolError> {
        SqliteSessionSearchBackend::new(tmp.path().join("sessions.db").to_str().expect("utf8"))
    }

    /// An index made by search over a store that already holds messages, such as one whose
    /// index was never made because FTS5 was missing, holds those messages.
    #[test]
    fn messages_saved_before_the_index_existed_are_indexed_when_search_makes_it() {
        let (tmp, backend) = backend_with_db();
        drop(backend);
        let conn = db_conn(&tmp);
        conn.execute_batch(
            "DROP TRIGGER messages_ai; DROP TRIGGER messages_ad; DROP TRIGGER messages_au;
             DROP TABLE messages_fts;",
        )
        .expect("drop index");
        insert_session(&conn, "kept", None, None, None, None, "2026-01-01T00:00:00Z");
        insert_message(&conn, "kept", "user", "foxtrot grape");
        reopen(&tmp).expect("backend");
        assert_eq!(fts_hits(&tmp, "foxtrot"), 1);
    }

    /// Search restores a missing insert trigger only together with the rebuild that indexes
    /// the messages saved without it; the store would otherwise never see the gap.
    #[test]
    fn search_restores_the_insert_trigger_only_with_a_rebuild() {
        let (tmp, backend) = backend_with_db();
        drop(backend);
        let conn = db_conn(&tmp);
        conn.execute_batch("DROP TRIGGER messages_ai")
            .expect("drop trigger");
        insert_session(&conn, "kept", None, None, None, None, "2026-01-01T00:00:00Z");
        insert_message(&conn, "kept", "user", "golf melon");
        reopen(&tmp).expect("backend");
        assert_eq!(fts_hits(&tmp, "golf"), 1);
    }

    /// Opening search waits on another process's commit for longer than rusqlite's default 5 s.
    #[test]
    fn search_opens_whilst_another_connection_writes() {
        let (tmp, backend) = backend_with_db();
        drop(backend);
        let writer = db_conn(&tmp);
        writer.execute_batch("BEGIN EXCLUSIVE").expect("lock");
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(6));
            writer.execute_batch("COMMIT").expect("unlock");
        });
        let opened = reopen(&tmp);
        release.join().expect("writer");
        assert!(opened.is_ok(), "an open during another write fails at once");
    }

    #[test]
    fn schema_ready_requires_all_objects_and_messages_active() {
        let conn = Connection::open_in_memory().expect("in-memory sqlite");
        assert!(
            !SqliteSessionSearchBackend::schema_ready(&conn).expect("check empty"),
            "empty db must not be ready"
        );
        assert!(
            SqliteSessionSearchBackend::init_schema_in_tx(&conn, "mem").expect("batched init"),
            "batched init must enable fts5"
        );
        assert!(
            SqliteSessionSearchBackend::schema_ready(&conn).expect("check ready"),
            "initialised db must be ready"
        );
        // Dropping any required index must fail readiness even when all columns exist.
        conn.execute("DROP INDEX idx_messages_session_active", [])
            .expect("drop index");
        assert!(
            !SqliteSessionSearchBackend::schema_ready(&conn).expect("check missing index"),
            "missing index must fail readiness"
        );
        // Missing messages.active column must fail readiness even when all 8 objects exist.
        // Recreating `messages` drops its triggers, so reinstall FTS triggers before asserting.
        conn.execute_batch(
            "DROP TABLE messages;
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT, created_at TEXT NOT NULL);
             CREATE INDEX idx_messages_session ON messages(session_id);
             CREATE INDEX idx_messages_session_active ON messages(session_id, id);",
        )
        .expect("recreate messages without active");
        conn.execute_batch(SqliteSessionSearchBackend::FTS_SCHEMA_SQL)
            .expect("reinstall triggers so all 8 objects exist");
        assert!(
            !SqliteSessionSearchBackend::schema_ready(&conn).expect("check missing active"),
            "missing messages.active must fail readiness"
        );
    }

    #[test]
    fn schema_ready_requires_session_compat_columns_and_handles_read_only() {
        let (tmp, initial) = backend_with_db();
        assert!(initial.is_fts_enabled(), "cold init must enable fts5");
        drop(initial);
        let warm = reopen(&tmp).expect("warm reopen");
        assert!(warm.is_fts_enabled());
        drop(warm);

        let legacy = Connection::open_in_memory().expect("legacy sqlite");
        legacy
            .execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, parent_session_id TEXT, model_config TEXT, end_reason TEXT, ended_at TEXT);
                 CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT, created_at TEXT NOT NULL, active INTEGER NOT NULL DEFAULT 1);
                 CREATE INDEX idx_messages_session ON messages(session_id);
                 CREATE INDEX idx_messages_session_active ON messages(session_id, active, id);",
            )
            .expect("seed legacy without rewind_count");
        assert!(
            SqliteSessionSearchBackend::ensure_fts_schema(&legacy, "legacy").expect("fts helper"),
            "ensure_fts_schema must install fts5 on existing tables"
        );
        assert!(
            !SqliteSessionSearchBackend::schema_ready(&legacy).expect("check missing rewind_count"),
            "missing sessions.rewind_count must fail readiness"
        );
        assert!(
            SqliteSessionSearchBackend::ensure_fts_schema(&legacy, "legacy")
                .expect("idempotent fts"),
            "already-complete fts must remain enabled"
        );

        let ro = Connection::open_in_memory().expect("ro sqlite");
        ro.execute_batch("PRAGMA query_only = ON;")
            .expect("enable query_only");
        assert!(
            SqliteSessionSearchBackend::init_schema_in_tx(&ro, "ro").is_err(),
            "read-only init must propagate error"
        );
        assert!(
            SqliteSessionSearchBackend::ensure_fts_schema(&ro, "ro").is_err(),
            "read-only fts helper must propagate error"
        );
    }

    #[tokio::test]
    async fn new_lazy_defers_db_open_and_matches_eager_search() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("sessions.db");
        let lazy = SqliteSessionSearchBackend::new_lazy(db_path.clone()).unwrap();
        assert!(!db_path.exists());
        assert!(lazy.conn.lock().unwrap().is_none());

        let empty_out = lazy.search(None, None, 5, None).await.unwrap();
        assert!(db_path.is_file());
        let empty = parsed(&empty_out);
        assert_eq!(empty["mode"], "recent");
        assert_eq!(empty["count"], 0);

        lazy.with_open_conn(|conn| {
            insert_session(
                conn,
                "lazy-s1",
                None,
                None,
                None,
                None,
                "2026-01-01T00:00:00Z",
            );
        });
        lazy.index_message(
            "lazy-s1",
            "user",
            "quasar telemetry calibration",
            "2026-01-01T00:00:01Z",
        )
        .unwrap();

        let warm_lazy = SqliteSessionSearchBackend::new_lazy(db_path.clone()).unwrap();
        assert!(warm_lazy.conn.lock().unwrap().is_none());
        let lazy_out = warm_lazy
            .search(Some("quasar"), None, 5, None)
            .await
            .unwrap();
        let eager = SqliteSessionSearchBackend::new(db_path.to_str().unwrap()).unwrap();
        let eager_out = eager.search(Some("quasar"), None, 5, None).await.unwrap();
        assert_eq!(result_ids(&lazy_out), result_ids(&eager_out));
        assert_eq!(parsed(&lazy_out)["count"], 1);
    }

    #[tokio::test]
    async fn new_lazy_rejects_directory_and_surfaces_deferred_open_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_db = tmp.path().join("dir.db");
        std::fs::create_dir(&dir_db).unwrap();
        let dir_err = SqliteSessionSearchBackend::new_lazy(dir_db).err().unwrap();
        assert!(dir_err.to_string().contains("Failed to open sessions DB"));

        let blocker = tmp.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let blocked_db = blocker.join("sub").join("sessions.db");
        let lazy = SqliteSessionSearchBackend::new_lazy(blocked_db).unwrap();
        let err = lazy.search(None, None, 5, None).await.unwrap_err();
        assert!(err
            .to_string()
            .contains("Failed to create session db directory"));
    }
}
