use super::*;
use crate::session::{CheckpointStore, SessionState, TurnStart};
use std::sync::Arc;

struct Memory;
impl CheckpointStore for Memory {
    fn read(&self, _: Option<&str>) -> Result<Vec<SessionState>, String> {
        Ok(Vec::new())
    }
    fn save(&self, _: SessionState) -> Result<(), String> {
        Ok(())
    }
}

fn setup() -> (Arc<SessionManager>, String, u64) {
    let manager = Arc::new(SessionManager::with_checkpoints(Memory));
    let id = manager.create_session("/workspace").session_id;
    let TurnStart::Started(seq) = manager.begin_turn(&id, None) else {
        panic!("no turn")
    };
    (manager, id, seq)
}

fn request(manager: &Arc<SessionManager>, id: &str, seq: u64) -> tokio::task::JoinHandle<bool> {
    let m = manager.clone();
    let id = id.to_owned();
    tokio::spawn(async move {
        m.approve_tool(
            &id,
            seq,
            "read_file",
            &json!({"path":"note.txt","_hermes_session":"private","_hermes_call":"internal"}),
        )
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn consent_is_single_use_and_requires_the_requested_option() {
    let (m, id, seq) = setup();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let _client = m.connect_editor(tx).unwrap();
    assert!(!m.permission_reply("invalid"));
    assert!(!m.permission_reply(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    assert!(!m.permission_reply(r#"{"jsonrpc":"2.0","id":"other","result":{}}"#));
    for (reply, expected) in [
        (json!({"outcome":"selected","optionId":"allow-once"}), true),
        (
            json!({"outcome":"selected","optionId":"reject-once"}),
            false,
        ),
        (
            json!({"outcome":"cancelled","optionId":"allow-once"}),
            false,
        ),
        (
            json!({"outcome":"selected","optionId":"allow-always"}),
            false,
        ),
    ] {
        let task = request(&m, &id, seq);
        let line = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let req: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(req["method"], "session/request_permission");
        assert_eq!(req["params"]["sessionId"], id);
        let tool = &req["params"]["toolCall"];
        assert_eq!(tool["rawInput"], json!({"path":"note.txt"}));
        assert!(tool["title"].as_str().unwrap().contains("note.txt"));
        let reply = json!({"jsonrpc":"2.0","id":req["id"],"result":{"outcome":reply}}).to_string();
        assert!(m.permission_reply(&reply));
        assert!(m.permission_reply(&reply));
        assert_eq!(task.await.unwrap(), expected);
        assert!(m.client.lock_or_recover().pending.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_transport_or_cancelled_turn_never_grants_permission() {
    let (m, id, seq) = setup();
    assert!(!m.approve_tool(&id, seq, "read", &Value::Null));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let client = m.connect_editor(tx.clone()).unwrap();
    let dropped = request(&m, &id, seq);
    let _ = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .unwrap()
        .unwrap();
    drop(client);
    assert!(!dropped.await.unwrap());
    let _client = m.connect_editor(tx).unwrap();
    let waiting = request(&m, &id, seq);
    let line = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let req: Value = serde_json::from_str(&line).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!waiting.is_finished());
    m.request_cancel(&id);
    let late = json!({"jsonrpc":"2.0","id":req["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}});
    assert!(m.permission_reply(&late.to_string()));
    assert!(!waiting.await.unwrap());
    assert!(!m.approve_tool(&id, seq, "read", &Value::Null));
    assert!(m.client.lock_or_recover().pending.is_empty());
}

#[test]
fn a_closed_output_rejects_the_call_without_leaving_a_waiter() {
    let (m, id, seq) = setup();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let _client = m.connect_editor(tx).unwrap();
    drop(rx);
    assert!(!m.approve_tool(&id, seq, "read", &Value::Null));
    assert!(m.client.lock_or_recover().pending.is_empty());
}

#[tokio::test]
async fn a_single_threaded_host_cannot_block_its_own_transport() {
    let (m, id, seq) = setup();
    assert!(!m.approve_tool(&id, seq, "read", &Value::Null));
    let (tx, _) = tokio::sync::mpsc::unbounded_channel();
    assert!(SessionManager::new().connect_editor(tx).is_none());
}
