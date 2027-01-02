// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A compaction's summary is all a chat has left of the turns it replaced, so every later
//! request holds it, whatever the model and wherever the chat began.

use hermes_agent::context::ContextCompressor;

use super::admissions_tests::{canonical, create, gateway, submit};
use super::tools_tests::{model, turn_events, Model};
use super::*;

const PROMPT: &str = "the saved prompt";
const OLD_FACT: &str = "My dog is called Zebulon";

/// The result of a run that compacted away the turn with [`OLD_FACT`].
fn compacted() -> AgentResult {
    let rows = vec![
        Message::system(PROMPT),
        Message::user(OLD_FACT),
        Message::assistant("Noted"),
        Message::user("Q"),
        Message::assistant("A"),
    ];
    let messages = ContextCompressor::new(2).compress(&rows);
    assert!(messages
        .iter()
        .all(|m| m.content.as_deref() != Some(OLD_FACT)));
    AgentResult {
        messages,
        compressed_transcripts: vec![rows],
        ..AgentResult::default()
    }
}

/// How often request `n` holds `text`.
fn times(model: &Model, n: usize, text: &str) -> usize {
    model
        .messages(n)
        .iter()
        .filter_map(|m| m["content"].as_str())
        .map(|content| content.matches(text).count())
        .sum()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_model_still_gets_the_summary_of_compacted_turns() {
    let home = tempfile::tempdir().unwrap();
    let script = model(Vec::new());
    let chat = gateway(home.path(), &script.api);
    let (mut conn, mut events) = canonical(1);
    conn.origin = Origin::Local;
    conn.host_read = true;
    let session = create(&chat, &conn).await;
    SessionPersistence::new(home.path())
        .persist_desktop_result(&session, &compacted(), chat.model().unwrap().into())
        .unwrap();

    for turn in 0..4 {
        if turn == 2 {
            let other = json!({
                "session_id": session, "expected_revision": 0, "model": "local:other",
            });
            chat.call(&conn, "session.defaults.update", other)
                .await
                .unwrap();
        }
        submit(&chat, &conn, &session, "next", &format!("s-{turn}"))
            .await
            .unwrap();
        turn_events(&mut events).await;
        assert_eq!(times(&script, turn, OLD_FACT), 1, "turn {turn}");
        // The first 2 turns reuse the saved prompt; the new model gets one of its own.
        let saved = usize::from(turn < 2);
        assert_eq!(times(&script, turn, PROMPT), saved, "turn {turn}");
    }
}

/// A chat begun in the terminal has no saved prompt that the gateway reuses.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_begun_in_the_terminal_keeps_the_summary_of_compacted_turns() {
    let home = tempfile::tempdir().unwrap();
    let script = model(Vec::new());
    let chat = gateway(home.path(), &script.api);
    let (conn, mut events) = canonical(1);
    SessionPersistence::new(home.path())
        .persist_session(
            "terminal-1",
            &compacted().messages,
            chat.model(),
            Some("cli"),
            None,
            None,
        )
        .unwrap();
    let resume = json!({"session_id": "terminal-1"});
    chat.call(&conn, "session.resume", resume).await.unwrap();

    for turn in 0..2 {
        submit(&chat, &conn, "terminal-1", "next", &format!("s-{turn}"))
            .await
            .unwrap();
        turn_events(&mut events).await;
        assert_eq!(times(&script, turn, OLD_FACT), 1, "turn {turn}");
        assert_eq!(times(&script, turn, PROMPT), 0, "turn {turn}");
    }
}
