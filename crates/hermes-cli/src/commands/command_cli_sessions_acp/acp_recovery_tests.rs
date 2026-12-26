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
        for method in ["session/resume", "resume_session", "session/load"] {
            let unknown = server
                .handle_request(request(method, json!({"sessionId":"absent"})))
                .await;
            assert_eq!(unknown.error.unwrap().code, -32602);
            assert!(unknown.result.is_none());
            assert!(sessions.list_sessions().is_empty());
        }
        let created = server
            .handle_request(request("session/new", json!({"cwd":"/test"})))
            .await;
        let id = created.result.unwrap()["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            sessions.get_session(&id).unwrap().model.as_deref(),
            Some("test-model")
        );
        let live = server
            .handle_request(request(
                "session/resume",
                json!({"sessionId":id, "model":"test-model"}),
            ))
            .await;
        assert!(live.error.is_none());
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
    let active = sessions.list_session_states();
    assert_eq!(active.len(), 1);
    db.execute(
        "CREATE TABLE acp_checkpoints_v1 (id TEXT PRIMARY KEY, snapshot TEXT)",
        [],
    )
    .unwrap();
    sessions.save_session(&active[0].session_id);
    let saved: i64 = db
        .query_row("SELECT count(*) FROM acp_checkpoints_v1", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(saved, 0);
}

fn editor_read_tool(
    sessions: &Arc<SessionManager>,
    id: &str,
) -> hermes_agent::agent_loop::ToolRegistry {
    use hermes_core::ToolHandler;

    let config = hermes_config::GatewayConfig::default();
    let backend = crate::terminal_backend::build_terminal_backend(&config);
    let reader = hermes_tools::ReadFileHandler::new(backend.clone());
    let schema = reader.schema();
    let tools = Arc::new(hermes_tools::ToolRegistry::new());
    tools.register(
        "read_file",
        "file",
        schema.clone(),
        Arc::new(reader),
        Arc::new(|| true),
        vec![],
        true,
        "",
        "",
        None,
    );
    let cron =
        hermes_tools::CronjobHandler::new(Arc::new(hermes_tools::SignalCronjobBackend::new()));
    tools.register(
        "cronjob",
        "cronjob",
        cron.schema(),
        Arc::new(cron),
        Arc::new(|| true),
        vec![],
        true,
        "",
        "",
        None,
    );
    let mut config = config;
    config
        .platform_toolsets
        .insert("cli".into(), vec!["file".into(), "cronjob".into()]);
    let mut executor = super::super::CliAcpPromptExecutor {
        config: Arc::new(config),
        tool_registry: tools,
        terminal_backend: backend,
        interrupts: Arc::default(),
        event_sink: Arc::default(),
        session_manager: Arc::new(SessionManager::new()),
    };
    let ordinary = executor.current_tool_schemas();
    assert!(ordinary.iter().any(|tool| tool.name == "cronjob"));
    executor.session_manager = sessions.clone();
    let offered = executor.current_tool_schemas();
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].name, schema.name);
    executor.tools_for_prompt(&sessions.get_session(id).unwrap(), &offered)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn editor_decisions_reach_the_offered_tool_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("fixture.txt");
    std::fs::write(&file, "approved fixture").unwrap();
    let sessions = Arc::new(open(dir.path(), "test-model").unwrap());
    let id = sessions
        .create_session(&dir.path().to_string_lossy())
        .session_id;
    assert!(matches!(
        sessions.begin_turn(&id, None),
        hermes_acp::TurnStart::Started(_)
    ));
    let tools = editor_read_tool(&sessions, &id);
    let sink = Arc::default();
    let server = hermes_acp::AcpServer::with_components(
        Arc::new(handler(sessions.clone(), Arc::clone(&sink))),
        sessions,
        sink,
        Arc::new(PermissionStore::new()),
    );
    let (editor, agent) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(agent);
    let task = tokio::spawn(async move { server.run_on(reader, writer).await.unwrap() });
    let timeout = std::time::Duration::from_secs(10);
    tokio::time::timeout(timeout, check_decisions(editor, &tools, &file, &id))
        .await
        .unwrap();
    tokio::time::timeout(timeout, task).await.unwrap().unwrap();
}

async fn check_decisions(
    editor: tokio::io::DuplexStream,
    tools: &hermes_agent::agent_loop::ToolRegistry,
    file: &Path,
    id: &str,
) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (input, mut output) = tokio::io::split(editor);
    let mut lines = BufReader::new(input).lines();
    output
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"session/list\",\"id\":1}\n")
        .await
        .unwrap();
    let ready = lines.next_line().await.unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&ready).unwrap()["id"], 1);
    for option in ["allow-once", "reject-once"] {
        let read = tools.get("read_file").unwrap().handler.clone();
        let args = json!({"path":file});
        let result = tokio::spawn(async move { read(args) });
        let line = lines.next_line().await.unwrap().unwrap();
        let req: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(req["method"], "session/request_permission");
        assert_eq!(req["params"]["sessionId"], id);
        let answer = json!({"jsonrpc":"2.0","id":req["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}});
        output
            .write_all(format!("{answer}\n").as_bytes())
            .await
            .unwrap();
        let result = result.await.unwrap();
        if option == "allow-once" {
            assert!(result.unwrap().contains("approved fixture"));
        } else {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("Editor permission denied"));
        }
    }
    output.shutdown().await.unwrap();
}

struct ResetDuringFailure(Arc<SessionManager>);

#[async_trait::async_trait]
impl hermes_acp::AcpPromptExecutor for ResetDuringFailure {
    async fn execute_prompt(
        &self,
        session: &SessionState,
        _user_text: &str,
        _history: &[Value],
    ) -> Result<hermes_acp::PromptExecutionOutput, String> {
        self.0.set_history(&session.session_id, vec![]);
        self.0.save_session(&session.session_id);
        Err("upstream unavailable".into())
    }
}

#[tokio::test]
async fn a_failed_prompt_cannot_restore_a_cleared_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(open(dir.path(), "test-model").unwrap());
    let id = manager.create_session("/fixture").session_id;
    manager.set_history(&id, vec![json!({"role":"assistant","content":"old reply"})]);
    let server = handler(manager.clone(), Arc::default())
        .with_prompt_executor(Arc::new(ResetDuringFailure(manager.clone())));
    let params = json!({"sessionId":id,"prompt":[{"type":"text","text":"unfinished"}]});
    let response = server
        .handle_request(request("session/prompt", params))
        .await;
    assert_eq!(response.result.unwrap()["stopReason"], "cancelled");
    assert!(manager.get_session(&id).unwrap().history.is_empty());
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
