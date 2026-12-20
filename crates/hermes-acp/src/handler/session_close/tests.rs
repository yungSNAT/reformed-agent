use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::events::EventSink;
use crate::handler::{AcpHandler, AcpPromptExecutor, HermesAcpHandler, PromptExecutionOutput};
use crate::permissions::PermissionStore;
use crate::protocol::{AcpRequest, AcpResponse};
use crate::session::{SessionManager, SessionPhase, SessionState, TurnStart};

const LONG: Duration = Duration::from_secs(5);

/// Runs a prompt until the test releases it or, when `honours_cancel`, until
/// `cancel_prompt` interrupts it.
#[derive(Default)]
struct GatedExecutor {
    honours_cancel: bool,
    started: Notify,
    cancel: Notify,
    release: Notify,
    cancels: AtomicUsize,
    exited: AtomicBool,
}

#[async_trait::async_trait]
impl AcpPromptExecutor for GatedExecutor {
    async fn execute_prompt(
        &self,
        _session: &SessionState,
        _user_text: &str,
        _history: &[Value],
    ) -> Result<PromptExecutionOutput, String> {
        self.started.notify_one();
        if self.honours_cancel {
            self.cancel.notified().await;
        } else {
            self.release.notified().await;
        }
        self.exited.store(true, Ordering::SeqCst);
        Ok(PromptExecutionOutput {
            response_text: "partial".to_string(),
            ..PromptExecutionOutput::default()
        })
    }

    fn cancel_prompt(&self, _session: &SessionState) {
        self.cancels.fetch_add(1, Ordering::SeqCst);
        self.cancel.notify_one();
    }
}

/// Answers after yielding a few times, so a racing close can land anywhere
/// in the turn.
struct YieldingExecutor;

#[async_trait::async_trait]
impl AcpPromptExecutor for YieldingExecutor {
    async fn execute_prompt(
        &self,
        _session: &SessionState,
        _user_text: &str,
        _history: &[Value],
    ) -> Result<PromptExecutionOutput, String> {
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        Ok(PromptExecutionOutput::default())
    }
}

/// Counts the warnings the close handler logs on this thread.
struct CloseWarnings(Arc<AtomicUsize>);

impl tracing::Subscriber for CloseWarnings {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let meta = event.metadata();
        if *meta.level() == tracing::Level::WARN
            && meta.module_path() == Some("hermes_acp::handler::session_close")
        {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Records the close handler's warnings until the guard drops.
fn count_close_warnings() -> (Arc<AtomicUsize>, tracing::subscriber::DefaultGuard) {
    let warnings = Arc::new(AtomicUsize::new(0));
    let guard = tracing::subscriber::set_default(CloseWarnings(warnings.clone()));
    (warnings, guard)
}

fn handler_with(
    manager: Arc<SessionManager>,
    executor: Option<Arc<dyn AcpPromptExecutor>>,
) -> Arc<HermesAcpHandler> {
    let handler = HermesAcpHandler::new(
        manager,
        Arc::new(EventSink::default()),
        Arc::new(PermissionStore::new()),
    );
    Arc::new(match executor {
        Some(executor) => handler.with_prompt_executor(executor),
        None => handler,
    })
}

fn request(method: &str, params: Option<Value>) -> AcpRequest {
    AcpRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: method.into(),
        params,
    }
}

fn close(session_id: &str) -> AcpRequest {
    request("session/close", Some(json!({"sessionId": session_id})))
}

fn prompt(session_id: &str) -> AcpRequest {
    request(
        "session/prompt",
        Some(json!({"sessionId": session_id, "prompt": [{"type": "text", "text": "hello"}]})),
    )
}

async fn new_session(handler: &HermesAcpHandler) -> String {
    let resp = handler
        .handle_request(request("session/new", Some(json!({"cwd": "/tmp"}))))
        .await;
    resp.result.unwrap()["sessionId"]
        .as_str()
        .unwrap()
        .to_string()
}

fn stop_reason(resp: &AcpResponse) -> &str {
    resp.result.as_ref().unwrap()["stopReason"]
        .as_str()
        .unwrap()
}

fn spawn_prompt(
    handler: &Arc<HermesAcpHandler>,
    session_id: &str,
) -> tokio::task::JoinHandle<AcpResponse> {
    let (handler, session_id) = (handler.clone(), session_id.to_string());
    tokio::spawn(async move { handler.handle_request(prompt(&session_id)).await })
}

fn spawn_close(
    handler: &Arc<HermesAcpHandler>,
    session_id: &str,
) -> tokio::task::JoinHandle<AcpResponse> {
    let (handler, session_id) = (handler.clone(), session_id.to_string());
    tokio::spawn(async move { handler.handle_request(close(&session_id)).await })
}

#[tokio::test]
async fn initialize_advertises_session_close() {
    let handler = handler_with(Arc::new(SessionManager::new()), None);
    let resp = handler.handle_request(request("initialize", None)).await;
    let caps = &resp.result.unwrap()["agentCapabilities"]["sessionCapabilities"];
    assert_eq!(caps["close"], true);
}

#[tokio::test]
async fn close_of_an_idle_session_answers_empty_and_later_prompts_are_refused() {
    let manager = Arc::new(SessionManager::new());
    let handler = handler_with(manager.clone(), None);
    let id = new_session(&handler).await;
    assert_eq!(
        stop_reason(&handler.handle_request(prompt(&id)).await),
        "end_turn"
    );

    let closed = handler.handle_request(close(&id)).await;
    assert!(closed.error.is_none());
    assert_eq!(closed.result, Some(json!({})));
    assert!(manager.get_session(&id).is_none());
    assert_eq!(
        stop_reason(&handler.handle_request(prompt(&id)).await),
        "refusal"
    );
}

#[tokio::test]
async fn close_of_an_unknown_or_closed_session_answers_empty() {
    let manager = Arc::new(SessionManager::new());
    let handler = handler_with(manager.clone(), None);
    let id = new_session(&handler).await;
    for session_id in ["no-such-session", id.as_str(), id.as_str()] {
        let resp = handler.handle_request(close(session_id)).await;
        assert_eq!(resp.result, Some(json!({})), "{session_id}");
    }
    let legacy = request("close_session", Some(json!({"session_id": "gone"})));
    assert_eq!(handler.handle_request(legacy).await.result, Some(json!({})));
}

#[tokio::test]
async fn close_without_a_string_session_id_is_invalid_params() {
    let handler = handler_with(Arc::new(SessionManager::new()), None);
    for params in [None, Some(json!({})), Some(json!({"sessionId": 7}))] {
        let resp = handler
            .handle_request(request("session/close", params))
            .await;
        assert_eq!(resp.error.unwrap().code, -32602);
    }
}

#[tokio::test]
async fn close_of_a_path_like_session_id_touches_no_session_or_storage() {
    let persisted = Arc::new(AtomicUsize::new(0));
    let manager = Arc::new(SessionManager::new().with_persist_callback({
        let persisted = persisted.clone();
        move |_| {
            persisted.fetch_add(1, Ordering::SeqCst);
        }
    }));
    let handler = handler_with(manager.clone(), None);
    let id = new_session(&handler).await;
    let before = persisted.load(Ordering::SeqCst);

    for session_id in ["../../etc/passwd", "..\\..\\x", "/etc/passwd", "", "a/../b"] {
        let resp = handler.handle_request(close(session_id)).await;
        assert_eq!(resp.result, Some(json!({})), "{session_id:?}");
    }
    assert!(
        manager.get_session(&id).is_some(),
        "other sessions stay open"
    );
    handler.handle_request(close(&id)).await;
    assert_eq!(
        persisted.load(Ordering::SeqCst),
        before,
        "close writes nothing"
    );
}

#[tokio::test]
async fn close_during_a_running_prompt_cancels_it_and_waits_for_it() {
    let manager = Arc::new(SessionManager::new());
    let executor = Arc::new(GatedExecutor {
        honours_cancel: true,
        ..GatedExecutor::default()
    });
    let handler = handler_with(manager.clone(), Some(executor.clone()));
    let id = new_session(&handler).await;
    let running = spawn_prompt(&handler, &id);
    executor.started.notified().await;

    let (warnings, _guard) = count_close_warnings();
    let closed = tokio::time::timeout(LONG, handler.handle_request(close(&id))).await;
    assert_eq!(closed.expect("close answered").result, Some(json!({})));
    assert_eq!(warnings.load(Ordering::SeqCst), 0, "the turn ended in time");
    // When the close answers, the turn's work is over.
    assert!(executor.exited.load(Ordering::SeqCst));
    assert_eq!(executor.cancels.load(Ordering::SeqCst), 1);
    assert!(!manager.cancel_pending(&id), "nothing is left of the turn");
    let reply = tokio::time::timeout(LONG, running).await.unwrap().unwrap();
    assert_eq!(stop_reason(&reply), "cancelled");
}

#[tokio::test]
async fn close_answers_after_its_limit_when_the_turn_ignores_the_cancel() {
    let manager = Arc::new(SessionManager::new());
    let executor = Arc::new(GatedExecutor::default());
    let handler = handler_with(manager.clone(), Some(executor.clone()));
    let id = new_session(&handler).await;
    let running = spawn_prompt(&handler, &id);
    executor.started.notified().await;

    let (warnings, _guard) = count_close_warnings();
    let closed = handler
        .close_session_within(close(&id), Duration::from_millis(20))
        .await;
    assert_eq!(closed.result, Some(json!({})));
    assert_eq!(
        warnings.load(Ordering::SeqCst),
        1,
        "the busy turn is logged"
    );
    assert!(!executor.exited.load(Ordering::SeqCst));
    assert!(
        manager.cancel_pending(&id),
        "the late turn is still covered"
    );

    executor.release.notify_one();
    let reply = tokio::time::timeout(LONG, running).await.unwrap().unwrap();
    assert_eq!(stop_reason(&reply), "cancelled");
    assert!(!manager.cancel_pending(&id));
    assert!(manager.get_session(&id).is_none());
}

#[tokio::test]
async fn close_without_an_executor_waits_for_the_running_turn() {
    let manager = Arc::new(SessionManager::new());
    let handler = handler_with(manager.clone(), None);
    let id = new_session(&handler).await;
    let TurnStart::Started(seq) = manager.begin_turn(&id, None) else {
        panic!("turn did not start");
    };

    let closing = spawn_close(&handler, &id);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!closing.is_finished(), "the close waits for the turn");
    assert!(manager.finish_turn(&id, seq, SessionPhase::Idle));
    let closed = tokio::time::timeout(LONG, closing).await.unwrap().unwrap();
    assert_eq!(closed.result, Some(json!({})));
    assert!(!manager.cancel_pending(&id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_closes_of_a_running_session_both_succeed() {
    let manager = Arc::new(SessionManager::new());
    let executor = Arc::new(GatedExecutor {
        honours_cancel: true,
        ..GatedExecutor::default()
    });
    let handler = handler_with(manager.clone(), Some(executor.clone()));
    let id = new_session(&handler).await;
    let running = spawn_prompt(&handler, &id);
    executor.started.notified().await;

    let closes = [0, 1].map(|_| spawn_close(&handler, &id));
    for task in closes {
        let resp = tokio::time::timeout(LONG, task).await.unwrap().unwrap();
        assert_eq!(resp.result, Some(json!({})));
    }
    assert_eq!(executor.cancels.load(Ordering::SeqCst), 1);
    let reply = tokio::time::timeout(LONG, running).await.unwrap().unwrap();
    assert_eq!(stop_reason(&reply), "cancelled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_racing_a_new_prompt_never_panics_hangs_or_leaves_a_turn() {
    let manager = Arc::new(SessionManager::new());
    let handler = handler_with(manager.clone(), Some(Arc::new(YieldingExecutor)));
    for _ in 0..200 {
        let id = new_session(&handler).await;
        let running = spawn_prompt(&handler, &id);
        let closing = spawn_close(&handler, &id);
        let closed = tokio::time::timeout(LONG, closing).await.unwrap().unwrap();
        assert_eq!(closed.result, Some(json!({})));
        let reply = tokio::time::timeout(LONG, running).await.unwrap().unwrap();
        match (&reply.result, &reply.error) {
            (Some(_), None) => assert!(
                ["end_turn", "cancelled", "refusal"].contains(&stop_reason(&reply)),
                "{reply:?}"
            ),
            (None, Some(error)) => assert!(error.message.contains("Session not found")),
            _ => panic!("malformed reply {reply:?}"),
        }
        assert!(manager.get_session(&id).is_none());
        assert!(!manager.cancel_pending(&id), "no turn outlives the race");
    }
}
