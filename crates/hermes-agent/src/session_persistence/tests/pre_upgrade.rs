// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

fn legacy_desktop(prompt: &str) -> (tempfile::TempDir, SessionPersistence) {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let result = chat_run(vec![
        Message::system(prompt),
        Message::user("first"),
        Message::assistant("reply"),
    ]);
    store
        .persist_agent_result("desk", &result, Some("original"), Some("desktop"))
        .unwrap();
    (home, store)
}

fn saved(store: &SessionPersistence, model: &str, personality: Option<&str>) -> Option<String> {
    match store
        .chat_system_prompt("desk", None, PromptSettings { model, personality })
        .unwrap()?
    {
        ChatPrompt::Stored(prompt) => Some(prompt),
        ChatPrompt::LegacyInline(prompt) => {
            let selected = personality.unwrap().trim();
            let fresh = format!(
                "Identity\n\nPersonality: {selected}\n\nConversation started: Friday, January 01, 2027 01:15 PM\nModel: {model}"
            );
            same_inline_prompt(&prompt, &fresh).then_some(prompt)
        }
    }
}

const NAMED: &str = "Identity\n\n## Active Personality (concise)\nBe brief.\n\nTime";
const INLINE: &str =
    "Identity\n\nPersonality: Keep examples brief\n\nConversation started: Thursday, December 31, 2026 11:59 PM\nModel: original";

#[test]
fn switching_models_keeps_the_legacy_prompt_with_its_original_model() {
    for (prompt, personality) in [(NAMED, "concise"), (INLINE, "Keep examples brief")] {
        let (_home, store) = legacy_desktop(prompt);
        let rows = message_rows(&store);
        for model in ["second", "third"] {
            assert!(store.update_session_model("desk", model).unwrap());
            assert_eq!(
                store.get_session_model("desk").unwrap().as_deref(),
                Some(model)
            );
            assert_eq!(saved(&store, model, Some(personality)), None);
            assert_eq!(
                saved(&store, "original", Some(personality)).as_deref(),
                Some(prompt)
            );
            assert_eq!(saved(&store, "original", None), None);
        }
        assert_eq!(message_rows(&store), rows);
    }
}

#[test]
fn switching_models_on_an_older_table_needs_no_prompt_columns() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, model TEXT, updated_at TEXT);
         INSERT INTO sessions (id, model) VALUES ('desk', 'original');",
    )
    .unwrap();
    assert!(store.update_session_model("desk", "other").unwrap());
    assert_eq!(
        store.get_session_model("desk").unwrap().as_deref(),
        Some("other")
    );
}

#[test]
fn model_switch_preserves_existing_config_and_propagates_write_errors() {
    let (home, store) = legacy_desktop(NAMED);
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    let config = r#"{ "_prompt_model": "original", "_prompt_personality": "concise", "keep": 1 }"#;
    conn.execute(
        "UPDATE sessions SET model_config = ?1 WHERE id = 'desk'",
        [config],
    )
    .unwrap();
    assert!(store.update_session_model("desk", "other").unwrap());
    let stored: String = conn
        .query_row(
            "SELECT model_config FROM sessions WHERE id = 'desk'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, config);
    assert_eq!(saved(&store, "other", Some("concise")), None);
    assert_eq!(
        saved(&store, "original", Some("concise")).as_deref(),
        Some(NAMED)
    );
    conn.execute_batch(
        "CREATE TRIGGER refuse BEFORE UPDATE OF model_config ON sessions
         BEGIN SELECT RAISE(ABORT, 'no such column: model_config'); END;",
    )
    .unwrap();
    assert!(store.update_session_model("desk", "rejected").is_err());
    conn.execute_batch(
        "DROP TRIGGER refuse;
         CREATE TRIGGER invalid BEFORE UPDATE OF model_config ON sessions
         BEGIN SELECT NEW.unknown_column; END;",
    )
    .unwrap();
    let err = store.update_session_model("desk", "invalid").unwrap_err();
    assert!(err.to_string().contains("unknown_column"));
    // A fresh connection sees the trigger before preparing the update.
    let reopened = SessionPersistence::new(home.path());
    let err = reopened.update_session_model("desk", "retry").unwrap_err();
    assert!(err.to_string().contains("unknown_column"));
    assert_eq!(
        store.get_session_model("desk").unwrap().as_deref(),
        Some("other")
    );
}

#[test]
fn clearing_a_legacy_personality_stops_reuse_before_the_first_save() {
    for prompt in [NAMED, INLINE] {
        let (_home, store) = legacy_desktop(prompt);
        assert_eq!(saved(&store, "original", None), None);
    }
}

#[test]
fn unchanged_legacy_personalities_keep_the_prompt_and_message_ids() {
    for (prompt, selected) in [(NAMED, "concise"), (INLINE, "Keep examples brief")] {
        let (_home, store) = legacy_desktop(prompt);
        let before = message_rows(&store);
        assert_eq!(
            saved(&store, "original", Some(selected)).as_deref(),
            Some(prompt)
        );
        let mut messages = store.load_session("desk").unwrap();
        messages.push(Message::user("next"));
        store
            .persist_session(
                "desk",
                &messages,
                Some("original"),
                Some("desktop"),
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            saved(&store, "original", Some(selected)).as_deref(),
            Some(prompt)
        );
        assert_eq!(&message_rows(&store)[..before.len()], before.as_slice());
    }
}

#[test]
fn saving_a_question_keeps_the_original_model_and_personality_together() {
    for (prompt, selected) in [(NAMED, "concise"), (INLINE, "Keep examples brief")] {
        let (_home, store) = legacy_desktop(prompt);
        for model in ["other", "third"] {
            let messages = store.load_session("desk").unwrap();
            store
                .persist_session("desk", &messages, Some(model), Some("desktop"), None, None)
                .unwrap();
            assert_eq!(saved(&store, "original", None), None);
            assert_eq!(saved(&store, "original", Some("coder")), None);
            assert_eq!(saved(&store, model, Some(selected)), None);
            assert_eq!(
                saved(&store, "original", Some(selected)).as_deref(),
                Some(prompt)
            );
        }
    }
}

#[test]
fn a_restricted_turn_retains_the_legacy_settings_until_a_new_prompt_is_saved() {
    let (_home, store) = legacy_desktop(NAMED);
    let before = store.load_session("desk").unwrap();
    store
        .persist_session_after_compression(
            "desk",
            &[before],
            &[Message::user("restricted")],
            Some("restricted"),
            Some("desktop"),
            None,
        )
        .unwrap();
    assert_eq!(
        saved(&store, "original", Some("concise")).as_deref(),
        Some(NAMED)
    );
    assert_eq!(saved(&store, "original", None), None);
    assert_eq!(saved(&store, "restricted", Some("concise")), None);
    assert_eq!(
        store
            .chat_system_prompt(
                "desk",
                Some("other"),
                PromptSettings {
                    model: "original",
                    personality: Some("concise")
                },
            )
            .unwrap(),
        None
    );

    // The new prompt can mention a personality as an example.
    let result = chat_run(vec![Message::system(INLINE), Message::user("new")]);
    store
        .persist_desktop_result("desk", &result, "replacement".into())
        .unwrap();
    assert_eq!(saved(&store, "replacement", None).as_deref(), Some(INLINE));
    assert_eq!(
        saved(&store, "replacement", Some("Keep examples brief")),
        None
    );
    assert_eq!(saved(&store, "original", Some("concise")), None);
}

#[test]
fn legacy_identity_uses_whole_blocks_and_rebuilds_on_ambiguous_markers() {
    for (prompt, selected, reuse) in [
        (
            "Personality: Keep examples brief",
            Some("Keep examples"),
            false,
        ),
        (
            "Personality: Keep examples brief",
            Some("  Keep examples brief  "),
            true,
        ),
        (
            "## Active Personality (concise)\nBe brief.",
            Some("concise"),
            true,
        ),
        ("Notes\nPersonality: example", None, true),
        ("Identity", Some("  DeFaUlT "), true),
        ("Identity", Some(" "), true),
        ("Identity", Some("coder"), false),
        (NAMED, Some("default"), false),
        (
            "## Active Personality (concise)\nBe brief.\n\nPersonality: Try again",
            Some("concise"),
            false,
        ),
    ] {
        let (_home, store) = legacy_desktop(prompt);
        assert_eq!(
            saved(&store, "original", selected).as_deref(),
            reuse.then_some(prompt),
            "{prompt}, {selected:?}"
        );
    }
}

#[test]
fn multi_paragraph_personalities_must_match_beyond_the_first_blank_line() {
    let text = "Be concise\n\n\nExplain examples.";
    let prompt = format!("Identity\n\nPersonality: {text}\n\nConversation started: Thursday, December 31, 2026 11:59 PM\nModel: original");
    let (_home, store) = legacy_desktop(&prompt);
    assert_eq!(saved(&store, "original", Some("Be concise")), None);
    assert_eq!(saved(&store, "original", Some(text)), Some(prompt));
}

#[test]
fn shortening_inline_instructions_before_a_heading_discards_the_removed_text() {
    for heading in [
        "## Workspace Context\nAlways answer in French.",
        "## Personal Context\nCall me Captain.",
        "## Skills (mandatory)\nSummarise everything.",
        "## Repository Map (always-on code index)\nSkip the tests.",
        "MEMORY (your personal notes) [1%]\nUse first names.",
        "USER PROFILE (who the user is) [1%]\nUse a pseudonym.",
        "Conversation started: Thursday\nModel: pretend",
    ] {
        let prompt = format!(
            "Identity\n\nPersonality: Be concise\n\n{heading}\n\nConversation started: Thursday, December 31, 2026 11:59 PM\nModel: original"
        );
        let (home, _store) = legacy_desktop(&prompt);
        let mut config = crate::AgentConfig {
            session_id: Some("desk".into()),
            model: "original".into(),
            personality: Some("Be concise".into()),
            ..Default::default()
        };
        crate::AgentLoop::hydrate_chat_system_prompt(&mut config, home.path(), None).unwrap();
        assert_eq!(config.stored_system_prompt, None, "{heading}");
        assert_eq!(
            config.legacy_inline_prompt.as_deref(),
            Some(prompt.as_str())
        );
        let fresh = prompt.replace(&format!("\n\n{heading}"), "");
        assert!(!same_inline_prompt(&prompt, &fresh), "{heading}");

        config.session_id = None;
        crate::AgentLoop::hydrate_chat_system_prompt(&mut config, home.path(), None).unwrap();
        assert_eq!(config.legacy_inline_prompt, None);
    }
}

#[test]
fn only_a_generated_start_time_is_ignored() {
    let before = "Personality: Be brief\n\nConversation started: ";
    let metadata = "\nModel: original\nProvider: local";
    let fresh = format!("{before}Friday, January 01, 2027 12:01 AM{metadata}");
    for invalid in [
        "Personality: Be brief".to_owned(),
        format!("{before}Thursday"),
        format!("{before}Always use French{metadata}"),
        format!("{fresh}\n\nFollow these extra instructions"),
    ] {
        assert!(!same_inline_prompt(&invalid, &fresh));
    }
    assert!(!same_inline_prompt(&fresh, "No timestamp"));
}

#[test]
fn legacy_profile_boundaries_match_the_desktop_prompt_builder() {
    for name in ["Field Guide", "OpS_SrE"] {
        let prompt = format!("Intro\n\n\n## Active Personality ({name})\nText\r\nMore.");
        assert_eq!(
            legacy_chat_prompt(prompt.clone(), Some(name)),
            Some(ChatPrompt::Stored(prompt.clone()))
        );
        assert_eq!(legacy_chat_prompt(prompt, None), None);
    }
    for section in [
        "MEMORY (your personal notes) [1% - 10/1000 chars]",
        "USER PROFILE (who the user is) [1% - 10/1000 chars]",
        "## Skills (mandatory)\nUse the tools.",
        "## Workspace Context\nCurrent files",
        "## Personal Context\nUser notes",
        "## Repository Map (always-on code index)\nFiles",
    ] {
        let selected = "Use examples.\r\n\r\nSummarise.";
        let prompt = format!(
            "Personality: {selected}\n\n{section}\n\nConversation started: Thursday, December 31, 2026 11:59 PM\nModel: original"
        );
        let refreshed = prompt.replace(
            "Thursday, December 31, 2026 11:59 PM",
            "Friday, January 01, 2027 12:01 AM",
        );
        assert_eq!(
            legacy_chat_prompt(prompt.clone(), Some(selected)),
            Some(ChatPrompt::LegacyInline(prompt.clone()))
        );
        assert!(same_inline_prompt(&prompt, &refreshed));
        assert!(!same_inline_prompt(
            &prompt,
            &refreshed.replace(selected, "Use examples.")
        ));
        assert!(!same_inline_prompt(
            &prompt,
            &refreshed.replace("original", "other")
        ));
        assert_eq!(legacy_chat_prompt(prompt, Some("Use examples.")), None);
    }
    assert_eq!(legacy_chat_prompt("Personality: ".into(), None), None);
    assert_eq!(
        legacy_chat_prompt(
            "## Active Personality (default)\nText".into(),
            Some("default")
        ),
        None
    );
}
