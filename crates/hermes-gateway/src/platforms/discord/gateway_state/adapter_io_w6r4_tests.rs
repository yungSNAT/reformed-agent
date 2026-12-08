use super::*;

#[test]
fn non_conversational_marks_survive_a_failed_save() {
    let tmp = tempfile::tempdir().unwrap();
    let blocker = tmp.path().join("not-a-directory");
    std::fs::write(&blocker, "fixture").unwrap();
    let config: DiscordConfig =
        serde_json::from_value(serde_json::json!({"token": "test-token"})).unwrap();
    let adapter = DiscordAdapter::new(config).unwrap();
    *adapter.non_conversational_messages.lock().unwrap() =
        DiscordNonConversationalMessageTracker::from_path(blocker.join("ids.json"), 3);

    adapter.mark_non_conversational_messages(["123"]);

    assert!(adapter.non_conversational_message_contains("123"));
    assert_eq!(std::fs::read_to_string(&blocker).unwrap(), "fixture");
}
