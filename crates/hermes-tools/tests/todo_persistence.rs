// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::sync::Arc;

use hermes_core::{ToolError, ToolHandler};
use hermes_tools::backends::todo::FileTodoBackend;
use hermes_tools::tools::todo::TodoHandler;
use serde_json::{json, Value};

async fn todo_result(handler: &TodoHandler, params: Value) -> Value {
    let response = handler
        .execute(params)
        .await
        .expect("todo request succeeds");
    serde_json::from_str(&response).expect("todo returns JSON")
}

#[tokio::test]
async fn todo_tool_persists_edits_and_filters_after_reopen() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("state").join("todos.json");
    let handler = TodoHandler::new(Arc::new(FileTodoBackend::new(path.clone())));
    let original = todo_result(&handler, json!({"action": "create", "title": "First task"})).await;
    assert_eq!(original["status"], "ok");
    let id = original["id"].as_str().expect("created item ID");

    let reopened = TodoHandler::new(Arc::new(FileTodoBackend::new(path.clone())));
    let pending = todo_result(&reopened, json!({"action": "list", "status": "pending"})).await;
    assert_eq!(pending["total"], 1);
    assert_eq!(pending["todos"][0]["id"], id);
    assert_eq!(pending["todos"][0]["priority"], "medium");
    assert!(pending["todos"][0]["description"].is_null());
    let created_at = pending["todos"][0]["created_at"]
        .as_str()
        .filter(|value| !value.is_empty())
        .expect("creation timestamp");

    let result = todo_result(
        &reopened,
        json!({
            "action": "update",
            "id": id,
            "title": "Review notes",
            "description": "Read the fixture",
            "status": "completed",
            "priority": "high"
        }),
    )
    .await;
    assert_eq!(result, json!({"status":"ok","id":id,"action":"updated"}));
    let second = todo_result(
        &reopened,
        json!({"action": "create", "title": "Second task", "priority": "low"}),
    )
    .await;

    let persisted = TodoHandler::new(Arc::new(FileTodoBackend::new(path)));
    let completed = todo_result(&persisted, json!({"action": "list", "status": "completed"})).await;
    assert_eq!(completed["total"], 1);
    let item = &completed["todos"][0];
    assert_eq!(item["id"], id);
    assert_eq!(item["title"], "Review notes");
    assert_eq!(item["description"], "Read the fixture");
    assert_eq!(item["status"], "completed");
    assert_eq!(item["priority"], "high");
    assert_eq!(item["created_at"], created_at);

    let all = todo_result(&persisted, json!({"action": "list"})).await;
    assert_eq!(all["total"], 2);
    let second_id = second["id"].as_str().expect("second item ID");
    assert_ne!(second_id, id);
    let second_item = all["todos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == second_id)
        .expect("second item persisted");
    assert_eq!(second_item["status"], "pending");
    assert_eq!(second_item["priority"], "low");
}

#[tokio::test]
async fn todo_tool_reports_bad_requests_and_file_errors() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("todos.json");
    std::fs::create_dir(&path).unwrap();
    let sentinel = path.join("keep.txt");
    std::fs::write(&sentinel, b"preserved").unwrap();
    let handler = TodoHandler::new(Arc::new(FileTodoBackend::new(path.clone())));

    for (params, expected) in [
        (json!({}), "Missing 'action' parameter"),
        (json!({"action": "create"}), "Missing 'title' parameter"),
        (json!({"action": "update"}), "Missing 'id' parameter"),
        (
            json!({"action": "archive"}),
            "Unknown action: 'archive'. Use 'create', 'update', or 'list'.",
        ),
    ] {
        assert!(matches!(
            handler.execute(params).await.unwrap_err(),
            ToolError::InvalidParams(message) if message == expected
        ));
    }
    assert!(matches!(
        handler
            .execute(json!({"action": "create", "title": "Cannot replace a directory"}))
            .await
            .unwrap_err(),
        ToolError::ExecutionFailed(message) if message.starts_with("Cannot read the to-do list ")
    ));
    assert!(path.is_dir());
    assert_eq!(std::fs::read(sentinel).unwrap(), b"preserved");

    let handler = TodoHandler::new(Arc::new(FileTodoBackend::new(
        temporary.path().join("other.json"),
    )));
    assert!(matches!(
        handler
            .execute(json!({"action": "update", "id": "missing"}))
            .await
            .unwrap_err(),
        ToolError::NotFound(message) if message == "Todo 'missing' not found"
    ));
}

#[tokio::test]
async fn a_damaged_todo_file_is_reported_and_never_overwritten() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("todos.json");
    let handler = TodoHandler::new(Arc::new(FileTodoBackend::new(path.clone())));
    let item = todo_result(&handler, json!({"action": "create", "title": "Keep me"})).await;
    let whole = tokio::fs::read(&path).await.unwrap();
    for damaged in [&whole[..whole.len() / 2], b"", b"\xff"] {
        tokio::fs::write(&path, damaged).await.unwrap();
        for params in [
            json!({"action": "create", "title": "Second task"}),
            json!({"action": "update", "id": item["id"], "status": "completed"}),
            json!({"action": "list"}),
        ] {
            assert!(matches!(
                handler.execute(params).await.unwrap_err(),
                ToolError::ExecutionFailed(message) if message.contains("it was left unchanged")
            ));
        }
        assert_eq!(tokio::fs::read(&path).await.unwrap(), damaged);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn running_copies_keep_each_others_items() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("todos.json");
    // All open before any of them writes, as the terminal and the gateway are.
    let copies: Vec<_> = (0..8)
        .map(|_| TodoHandler::new(Arc::new(FileTodoBackend::new(path.clone()))))
        .collect();
    let writers: Vec<_> = copies
        .into_iter()
        .map(|copy| {
            tokio::spawn(async move {
                todo_result(&copy, json!({"action": "create", "title": "Task"})).await;
                copy
            })
        })
        .collect();
    for writer in writers {
        writer.await.unwrap();
    }
    let reader = TodoHandler::new(Arc::new(FileTodoBackend::new(path)));
    let all = todo_result(&reader, json!({"action": "list"})).await;
    assert_eq!(all["total"], 8);
}

#[tokio::test]
async fn a_blank_title_is_refused() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("todos.json");
    let handler = TodoHandler::new(Arc::new(FileTodoBackend::new(path)));
    let item = todo_result(&handler, json!({"action": "create", "title": "Named"})).await;
    for params in [
        json!({"action": "create", "title": ""}),
        json!({"action": "create", "title": " \n"}),
        json!({"action": "update", "id": item["id"], "title": " "}),
    ] {
        assert!(matches!(
            handler.execute(params).await.unwrap_err(),
            ToolError::InvalidParams(message) if message == "'title' cannot be blank"
        ));
    }
    let all = todo_result(&handler, json!({"action": "list"})).await;
    assert_eq!(all["total"], 1);
    assert_eq!(all["todos"][0]["title"], "Named");
}

#[tokio::test]
async fn fields_from_a_newer_version_survive_every_change() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("todos.json");
    let mut newer = json!([{
        "id": "a", "title": "Pay rent", "description": null, "status": "pending",
        "priority": "high", "created_at": "2027-01-01T00:00:00Z",
        "due": "2027-01-10", "labels": {"home": [1, 2.5]}
    }]);
    tokio::fs::write(&path, newer.to_string()).await.unwrap();
    let handler = TodoHandler::new(Arc::new(FileTodoBackend::new(path.clone())));
    let update = json!({"action": "update", "id": "a", "status": "completed"});
    todo_result(&handler, update).await;
    newer[0]["status"] = json!("completed");
    let read = async || -> Value {
        serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap()
    };
    assert_eq!(read().await, newer);
    todo_result(&handler, json!({"action": "create", "title": "Second"})).await;
    let saved = read().await;
    assert_eq!(saved[0], newer[0]);
    assert_eq!(saved[1]["title"], "Second");
    assert_eq!(saved[1].as_object().unwrap().len(), 6);
}

#[cfg(unix)]
#[tokio::test]
async fn homes_that_link_to_one_list_share_its_lock() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path().join("shared.json");
    for home in ["one", "two"] {
        let home = temporary.path().join(home);
        tokio::fs::create_dir(&home).await.unwrap();
        let link = home.join("todos.json");
        tokio::fs::symlink("../shared.json", &link).await.unwrap();
        let handler = TodoHandler::new(Arc::new(FileTodoBackend::new(link.clone())));
        todo_result(&handler, json!({"action": "create", "title": "Task"})).await;
        let kept = tokio::fs::symlink_metadata(&link).await.unwrap();
        assert!(kept.is_symlink());
        let own_lock = home.join("todos.json.lock");
        assert!(!tokio::fs::try_exists(own_lock).await.unwrap());
    }
    let lock = temporary.path().join("shared.json.lock");
    assert!(tokio::fs::try_exists(lock).await.unwrap());
    let reader = TodoHandler::new(Arc::new(FileTodoBackend::new(shared)));
    let all = todo_result(&reader, json!({"action": "list"})).await;
    assert_eq!(all["total"], 2);
}
