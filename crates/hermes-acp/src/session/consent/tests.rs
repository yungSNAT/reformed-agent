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
    let manager = Arc::new(SessionManager::with_checkpoints(Memory, None));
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

#[tokio::test]
async fn only_a_recovery_transport_consumes_permission_replies() {
    use crate::{AcpServer, EventSink, HermesAcpHandler, PermissionStore};
    for recovery in [true, false] {
        let sessions = if recovery {
            setup().0
        } else {
            Arc::new(SessionManager::new())
        };
        let sink = Arc::new(EventSink::default());
        let permissions = Arc::new(PermissionStore::new());
        let handler = HermesAcpHandler::new(sessions.clone(), sink.clone(), permissions.clone());
        let server = AcpServer::with_components(Arc::new(handler), sessions, sink, permissions);
        let mut output = Vec::new();
        let input = br#"{"jsonrpc":"2.0","id":"permission-late","result":{}}"#;
        server.run_on(&input[..], &mut output).await.unwrap();
        if recovery {
            assert!(output.is_empty());
        } else {
            let response: Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(response["error"]["code"], -32700);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn consent_is_single_use_and_requires_the_requested_option() {
    let (m, id, seq) = setup();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let _client = m.connect_editor(tx).unwrap();
    assert!(!m.permission_reply("invalid"));
    assert!(!m.current_turn(&id, seq + 1));
    assert!(!m.approve_tool(&id, seq + 1, "read", &Value::Null));
    assert!(rx.try_recv().is_err());
    assert!(!m.permission_reply(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    assert!(!m.permission_reply(r#"{"jsonrpc":"2.0","id":"other","result":{}}"#));
    let allow = json!({"outcome":"selected","optionId":"allow-once"});
    for (version, error, reply, expected) in [
        ("2.0", Value::Null, allow.clone(), true),
        ("1.0", Value::Null, allow.clone(), false),
        ("2.0", json!({"code":-1, "message":"error"}), allow, false),
        (
            "2.0",
            Value::Null,
            json!({"outcome":"selected","optionId":"reject-once"}),
            false,
        ),
        (
            "2.0",
            Value::Null,
            json!({"outcome":"cancelled","optionId":"allow-once"}),
            false,
        ),
        (
            "2.0",
            Value::Null,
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
        let reply =
            json!({"jsonrpc":version,"id":req["id"],"error":error,"result":{"outcome":reply}})
                .to_string();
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
    let line = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let req: Value = serde_json::from_str(&line).unwrap();
    drop(client);
    let stale = json!({
        "jsonrpc":"2.0", "id":req["id"],
        "result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}
    });
    assert!(m.permission_reply(&stale.to_string()));
    assert!(m.client.lock_or_recover().send.is_none());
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
    let late = json!({
        "jsonrpc":"2.0", "id":req["id"],
        "result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}
    });
    assert!(m.permission_reply(&late.to_string()));
    assert!(!m.current_turn(&id, seq));
    assert!(!waiting.await.unwrap());
    assert!(!m.approve_tool(&id, seq, "read", &Value::Null));
    assert!(m.client.lock_or_recover().pending.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reset_invalidates_a_pending_decision_but_compaction_preserves_it() {
    for reset in [false, true] {
        let (m, id, seq) = setup();
        m.start_prompt(&id, json!({"role":"user","content":"read"}))
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _editor = m.connect_editor(tx).unwrap().unwrap();
        let waiting = request(&m, &id, seq);
        let line = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let req: Value = serde_json::from_str(&line).unwrap();
        if reset {
            m.set_history(&id, vec![]);
        } else {
            m.set_history(&id, vec![json!({"role":"system","content":"summary"})]);
        }
        let reply = json!({
            "jsonrpc":"2.0", "id":req["id"],
            "result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}
        });
        assert!(m.permission_reply(&reply.to_string()));
        assert_eq!(waiting.await.unwrap(), !reset);
        assert_eq!(m.current_turn(&id, seq), !reset);
        assert!(m.client.lock_or_recover().pending.is_empty());
    }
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

#[test]
fn a_queued_approval_expires_even_if_it_arrives_during_the_final_receive() {
    let (m, id, seq) = setup();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let _editor = m.connect_editor(tx).unwrap();
    for initial in [Duration::ZERO, Duration::from_millis(1)] {
        let (tx, rx) = mpsc::channel();
        tx.send(true).unwrap();
        let remaining = std::cell::Cell::new(initial);
        m.client
            .lock_or_recover()
            .pending
            .insert("permission-expired".into(), None);
        assert!(!m.await_decision(&id, seq, "permission-expired", rx, || remaining.take()));
        assert!(m.client.lock_or_recover().pending.is_empty());
    }
}

#[test]
fn an_approval_cannot_cross_editor_connections() {
    let (m, id, seq) = setup();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let first = m.connect_editor(tx.clone()).unwrap().unwrap();
    assert!(m.connect_editor(tx.clone()).is_err());
    let (decision, rx) = mpsc::channel();
    let key = "permission-first";
    m.client
        .lock_or_recover()
        .pending
        .insert(key.into(), Some(decision));
    let reply = json!({
        "jsonrpc":"2.0", "id":key,
        "result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}
    });
    assert!(m.permission_reply(&reply.to_string()));
    assert!(matches!(
        m.client.lock_or_recover().pending.get(key),
        Some(None)
    ));
    first.stop_reading();
    assert!(m.connect_editor(tx.clone()).is_err());
    assert!(m.client.lock_or_recover().send.is_none());
    assert!(m.client.lock_or_recover().pending.is_empty());
    assert!(!m.approve_tool(&id, seq, "read", &Value::Null));
    drop(first);
    let _second = m.connect_editor(tx).unwrap().unwrap();
    assert!(!m.await_decision(&id, seq, key, rx, || Duration::from_secs(1)));
}

#[tokio::test]
async fn a_single_threaded_host_cannot_block_its_own_transport() {
    let (m, id, seq) = setup();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    assert!(SessionManager::new()
        .connect_editor(tx.clone())
        .unwrap()
        .is_none());
    let _client = m.connect_editor(tx).unwrap();
    assert!(!m.approve_tool(&id, seq, "read", &Value::Null));
    assert_eq!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    );
    assert!(m.client.lock_or_recover().pending.is_empty());
}
