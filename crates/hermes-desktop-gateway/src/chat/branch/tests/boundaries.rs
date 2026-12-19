use super::*;

#[test]
fn stopping_marks_only_a_final_text_reply() {
    use crate::chat::mark_stopped_reply;
    for mut rows in [vec![], history()[..2].to_vec(), history()[..3].to_vec()] {
        let before = rows.clone();
        mark_stopped_reply(&mut rows);
        assert_eq!(rows, before);
    }
    let mut rows = vec![Message::user("hello"), Message::assistant(" ")];
    mark_stopped_reply(&mut rows);
    assert_eq!(rows, [Message::user("hello")]);
    rows.push(Message::assistant("partial"));
    mark_stopped_reply(&mut rows);
    assert_eq!(rows[1].name.as_deref(), Some(Message::PARTIAL_REPLY_NAME));
    assert_eq!(rows[1].content.as_deref(), Some("partial"));
}

#[tokio::test]
async fn a_failed_stream_stays_visible_but_is_never_a_branch_point() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path());
    let mut rows = history();
    rows.pop();
    let turn = crate::chat::tests::test_turn(&chat, PARENT);
    let error = turn
        .save_failed_turn(rows, "local".into(), "unfinished".into(), "failed".into())
        .await;
    assert_eq!(error, "failed");
    let reopened = gateway(home.path());
    assert_eq!(
        reopened.history(PARENT).unwrap().unwrap().last().unwrap()["content"],
        "unfinished"
    );
    let page = answers(&reopened).await;
    assert_eq!(page["points"].as_array().unwrap().len(), 1);
    assert_eq!(page["points"][0]["answer"], "First answer");
    // A later save replaces every physical row.
    let mut rows = SessionPersistence::new(home.path())
        .load_session(PARENT)
        .unwrap();
    rows.extend([Message::user("again"), Message::assistant("later")]);
    let store = save(home.path(), &rows);
    let page = answers(&reopened).await;
    assert_eq!(page["points"].as_array().unwrap().len(), 1);
    let db = connection(&store).unwrap();
    let partial: i64 = db
        .query_row(
            "SELECT id FROM messages WHERE session_id=?1 AND content='unfinished'",
            [PARENT],
            |row| row.get(0),
        )
        .unwrap();
    let mut req = selection(&page["points"][0]);
    req["through_message_id"] = partial.into();
    assert_eq!(
        reopened
            .call(&caller(|_| {}), "session.branch", req)
            .await
            .unwrap_err(),
        stale()
    );
}

#[tokio::test]
async fn an_oversized_copy_leaves_no_rows_or_receipt_and_a_shorter_prefix_works() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path());
    let mut rows = history();
    // Escaped bytes count towards the frame even when the raw content would fit.
    *rows.last_mut().unwrap() = Message::assistant("\"".repeat(crate::MAX_MESSAGE_BYTES / 2));
    let store = save(home.path(), &rows);
    let page = answers(&chat).await;
    assert_eq!(page["points"].as_array().unwrap().len(), 2);
    assert_eq!(page["points"][0]["question"], "Later question");
    let conn = caller(|_| {});
    let long = selection(&page["points"][0]);
    let error = chat.call(&conn, "session.branch", long).await.unwrap_err();
    assert_eq!(error, (4001, "saved_chat_too_large".into()));
    let db = connection(&store).unwrap();
    let counts: (i64, i64, i64) = db
        .query_row(
            "SELECT (SELECT COUNT(*) FROM sessions), (SELECT COUNT(*) FROM messages),
                (SELECT COUNT(*) FROM state_meta WHERE key LIKE 'desktop.branch.%')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(counts, (1, rows.len() as i64, 0));
    let short = selection(&page["points"][1]);
    let receipt = chat.call(&conn, "session.branch", short).await.unwrap();
    let snapshot = chat.call(&conn, "session.resume", json!({
        "session_id":receipt["branched_session_id"], "session_instance":receipt["session_instance"],
        "expected_seq":0
    })).await.unwrap();
    assert_eq!(snapshot["messages"][2]["content"], "First answer");
    assert_eq!(snapshot["messages"][2]["id"], 4);
    assert_eq!(snapshot["tool_activity_omitted"], true);
}
