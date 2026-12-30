// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[test]
fn only_the_todo_tool_sends_its_whole_call_and_result_to_the_screen() {
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    let callbacks =
        App::stream_callbacks(Arc::new(StdMutex::new(Some(StreamHandle::from(sender)))));
    let start = callbacks.on_tool_start.as_ref().unwrap();
    let complete = callbacks.on_tool_complete.as_ref().unwrap();
    let mut sent = || {
        let crate::tui::Event::StreamChunk(chunk) = events.try_recv().unwrap() else {
            panic!("expected a stream chunk");
        };
        chunk.delta.unwrap().extra.unwrap()
    };
    // Longer than the previews.
    let title = "Water the garden ".repeat(20);
    let args = serde_json::json!({"action": "create", "title": title});
    let result = serde_json::json!({"status": "ok", "id": "t1", "title": title});
    for tool in ["todo", "terminal"] {
        start(tool, &args);
        complete(tool, &result.to_string());
        for (kind, whole) in [("tool_start", &args), ("tool_complete", &result)] {
            let event = sent();
            assert_eq!(event["ui_event"], kind);
            assert_eq!(event.get("todo"), (tool == "todo").then_some(whole));
        }
    }
    complete("todo", "Not found");
    assert!(sent()["todo"].is_null());
    callbacks.on_step_complete.as_ref().unwrap()(1);
    assert_eq!(sent()["ui_event"], "step");
}
