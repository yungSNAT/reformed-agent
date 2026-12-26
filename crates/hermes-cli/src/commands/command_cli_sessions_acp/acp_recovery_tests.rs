use super::*;
use hermes_acp::{
    AcpEventKind, AcpHandler, AcpRequest, EventSink, HermesAcpHandler, PermissionStore,
};
use serde_json::{json, Value};
use std::sync::Arc;

fn request(method: &str, params: Value) -> AcpRequest {
    AcpRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: method.into(),
        params: Some(params),
    }
}

fn handler(sessions: Arc<SessionManager>, sink: Arc<EventSink>) -> HermesAcpHandler {
    HermesAcpHandler::new(sessions, sink, Arc::new(PermissionStore::new()))
}

#[tokio::test]
async fn restart_replays_once_on_load_and_resume_preserves_the_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let id = {
        let sessions = Arc::new(open(home, "test-model").unwrap());
        assert!(open(home, "test-model").is_err());
        let server = handler(sessions.clone(), Arc::default());
        let created = server
            .handle_request(request("session/new", json!({"cwd":"/test"})))
            .await;
        let id = created.result.unwrap()["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        let prompt = json!({"sessionId":id, "prompt":[{"type":"text","text":"fixture"}]});
        let response = server
            .handle_request(request("session/prompt", prompt))
            .await;
        assert!(response.error.is_none());
        let mut history = sessions.get_session(&id).unwrap().history;
        assert_eq!(history.len(), 2);
        history.push(json!({"role":"user","content":"incomplete"}));
        sessions.set_history(&id, history);
        sessions.push_queued_prompt(&id, "queued");
        sessions.set_interrupted_prompt_text(&id, Some("interrupted".into()));
        sessions.update_mode(&id, "plan");
        id
    };
    assert!(open(&home.join("other"), "test-model")
        .unwrap()
        .list_sessions()
        .is_empty());
    {
        let sessions = Arc::new(open(home, "test-model").unwrap());
        assert!(sessions.get_session(&id).is_none());
        let sink = Arc::new(EventSink::default());
        let server = handler(sessions.clone(), sink.clone());
        let listed = server
            .handle_request(request("session/list", json!({})))
            .await;
        assert_eq!(listed.result.unwrap()["sessions"][0]["sessionId"], id);
        for extra in [
            json!({"cwd":"/elsewhere"}),
            json!({"model":"different"}),
            json!({"profile":"other"}),
            json!({"provider":"different"}),
            json!({"apiMode":"other"}),
            json!({"homeDir":"/elsewhere"}),
            json!({"baseUrl":"https://other.example"}),
        ] {
            let mut params = extra;
            params["sessionId"] = json!(id);
            let refused = server.handle_request(request("session/load", params)).await;
            assert!(refused.error.is_some());
            assert!(sessions.get_session(&id).is_none());
        }
        let resume = server
            .handle_request(request(
                "session/resume",
                json!({"sessionId":id,"cwd":"/test","model":"test-model"}),
            ))
            .await;
        assert!(resume.error.is_none());
        let state = sessions.get_session(&id).unwrap();
        assert_eq!(state.model.as_deref(), Some("test-model"));
        assert_eq!(state.history.len(), 2);
        assert_eq!(state.mode.as_deref(), Some("plan"));
        assert_eq!(state.prompts_received, 0);
        assert!(state.interrupted_prompt_text.is_none() && state.queued_prompts.is_empty());
        assert!(state.turn_seq.is_none());
        for (method, count) in [
            ("session/resume", 0),
            ("session/load", 2),
            ("resume_session", 0),
        ] {
            let response = server
                .handle_request(request(method, json!({"sessionId":id})))
                .await;
            assert!(response.error.is_none());
            let messages = sink
                .drain_for_session(&id)
                .into_iter()
                .filter(|event| {
                    matches!(
                        event.kind,
                        AcpEventKind::UserMessageChunk | AcpEventKind::AgentMessageChunk
                    )
                })
                .count();
            assert_eq!(messages, count);
            let current = sessions.get_session(&id).unwrap();
            assert_eq!(current.history, state.history);
            assert_eq!(current.cwd, "/test");
        }
        let closed = server
            .handle_request(request("session/close", json!({"sessionId":id})))
            .await;
        assert!(closed.error.is_none());
        assert!(sessions.get_session(&id).is_none());
        sessions.save_session(&id);
    }
    let sessions = Arc::new(open(home, "test-model").unwrap());
    let server = handler(sessions.clone(), Arc::default());
    let response = server
        .handle_request(request("session/resume", json!({"sessionId":id})))
        .await;
    assert!(response.error.is_none());
    assert_eq!(sessions.get_session(&id).unwrap().history.len(), 2);
    assert_eq!(sessions.list_sessions().len(), 1);
}

#[tokio::test]
async fn failed_write_refuses_success_and_further_requests() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = Arc::new(open(dir.path(), "test-model").unwrap());
    let db = Connection::open(dir.path().join("sessions.db")).unwrap();
    db.execute("DROP TABLE acp_checkpoints_v1", []).unwrap();
    let server = handler(sessions.clone(), Arc::default());
    for _ in 0..2 {
        let response = server
            .handle_request(request("session/new", json!({"cwd":"/test"})))
            .await;
        assert_eq!(response.error.unwrap().code, -32603);
    }
    assert_eq!(sessions.list_sessions().len(), 1);
}

struct Interrupted(Arc<SessionManager>);

#[async_trait::async_trait]
impl hermes_acp::AcpPromptExecutor for Interrupted {
    async fn execute_prompt(
        &self,
        session: &SessionState,
        _user_text: &str,
        _history: &[Value],
    ) -> Result<hermes_acp::PromptExecutionOutput, String> {
        self.0.request_cancel(&session.session_id);
        Ok(hermes_acp::PromptExecutionOutput {
            response_text: "earlier reply".into(),
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn an_interruption_never_reuses_the_previous_answer() {
    let dir = tempfile::tempdir().unwrap();
    let id;
    let history = vec![
        json!({"role":"user","content":"earlier question"}),
        json!({"role":"assistant","content":"earlier reply"}),
    ];
    {
        let manager = Arc::new(open(dir.path(), "test-model").unwrap());
        id = manager.create_session("/fixture").session_id;
        manager.set_history(&id, history.clone());
        manager.save_session(&id);
        let server = handler(manager.clone(), Arc::default())
            .with_prompt_executor(Arc::new(Interrupted(manager.clone())));
        let params = json!({"sessionId":id,"prompt":[{"type":"text","text":"unfinished"}]});
        let response = server
            .handle_request(request("session/prompt", params))
            .await;
        assert_eq!(response.result.unwrap()["stopReason"], "cancelled");
        assert_eq!(manager.get_session(&id).unwrap().history, history);
    }
    let manager = Arc::new(open(dir.path(), "test-model").unwrap());
    let server = handler(manager.clone(), Arc::default());
    let params = json!({"sessionId":id,"cwd":"/fixture","mcpServers":[]});
    let response = server.handle_request(request("session/load", params)).await;
    assert!(response.error.is_none());
    assert_eq!(manager.get_session(&id).unwrap().history, history);
}

#[tokio::test]
async fn editor_refuses_unconfigured_servers_before_opening_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = Arc::new(open(dir.path(), "test-model").unwrap());
    let server = handler(sessions.clone(), Arc::default());
    for params in [
        json!({"mcpServers":[{"name":"untrusted","command":"never-run"}]}),
        json!({"mcp_servers":[{}]}),
        json!({"mcpServers":"invalid"}),
    ] {
        let response = server.handle_request(request("session/new", params)).await;
        assert_eq!(response.error.unwrap().code, -32602);
        assert!(sessions.list_sessions().is_empty());
    }
    let response = server
        .handle_request(request("session/new", json!({"mcpServers":[]})))
        .await;
    assert!(response.error.is_none());
}

#[tokio::test]
async fn malformed_rows_are_never_silently_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let state = open(home, "test-model").unwrap().create_session("/fixture");
    let db = Connection::open(home.join("sessions.db")).unwrap();
    db.execute("UPDATE acp_checkpoints_v1 SET id = 'wrong'", [])
        .unwrap();
    let sessions = Arc::new(open(home, "test-model").unwrap());
    let server = handler(sessions.clone(), Arc::default());
    let listed = server
        .handle_request(request("session/list", json!({})))
        .await;
    assert_eq!(listed.error.unwrap().code, -32603);
    db.execute(
        "UPDATE acp_checkpoints_v1 SET id = ?1, snapshot = 'broken'",
        [&state.session_id],
    )
    .unwrap();
    let loaded = server
        .handle_request(request(
            "session/load",
            json!({"sessionId":state.session_id}),
        ))
        .await;
    assert_eq!(loaded.error.unwrap().code, -32603);
    assert!(sessions.list_sessions().is_empty());
}
