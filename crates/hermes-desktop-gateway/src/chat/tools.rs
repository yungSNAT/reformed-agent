// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Tools in desktop turns: each turn is offered the gateway's built-in tools for the `desktop`
//! platform's toolsets that are in [`OFFERED`], with a terminal bound to this session's command
//! approvals, and reports each call with `tool.start` and `tool.complete`.
//!
//! The model chooses these calls, so this module holds these properties, each tested in
//! `tools_tests.rs`, `tools_approval_tests.rs`, `tools_offered_tests.rs` or below:
//!
//! - Only the tools in [`OFFERED`] (read-only tools, file edits, a to-do list and the bound
//!   terminal) are offered; any other tool, including one added later or from MCP or a plugin,
//!   is withheld, and a call to it is refused as unknown before anything runs. The turn's agent
//!   starts no review agent once it ends.
//! - Confirmation is selective, as in the CLI: only a command matching the approval patterns
//!   needs one, and any other command runs at once. One that needs it never runs without a grant:
//!   a local desktop can approve the exact waiting call once. Other connections cannot answer.
//!   A command that runs without
//!   a prompt is not behind `read_file`'s guards: it can read any file the account can read,
//!   credential files included.
//! - A grant is one-use and bound to the exact parameters (`hermes_tools::gateway_approval`).
//! - A grant made before a turn began lapses when that turn ends (`Turn::run`).
//! - A session's approvals are its own: they are kept under a key made for its [`LiveSession`],
//!   whose drop retires its scope and clears them.
//! - `tool.start`'s `context` and `tool.complete`'s `summary` are one line without control,
//!   zero-width, filler, variation selector, tag or direction characters (the ranges in
//!   [`shown`]), at most 200 and 400 characters; known secret values are masked in both, after
//!   those characters are dropped, as the registry masks tool output.
//! - The tools keep their own data in the gateway's home, not the process's.
//!
//! A stop ends a running command or async non-terminal tool promptly: the terminal ends the
//! command's process tree and returns [`STOPPED_COMMAND`], whilst other async tools drop their
//! future and return `Ok(None)` so cancelled calls are omitted from history and closed with
//! `stopped before it finished`. Synchronous work already running inside `block_in_place`
//! finishes atomically before Stop returns so no side effect outlives the turn. The
//! terminal is offered without `background`, and a background command is refused
//! ([`NO_BACKGROUND`]): a stop could not end it, and nothing in the desktop can list or end it.
//! The refusal covers the `background` parameter and the terminal's own checks cover a trailing
//! `&`, `nohup`, `setsid` and `disown`; a foreground command that starts a process inside itself
//! (`sleep 600 >/dev/null 2>&1 & echo started`) passes both, and a stop does not end that process.
//!
//! The agent starts each batch's calls before they run and reports each finished call with its
//! internal call ID, which pairs `tool.start` and `tool.complete` without swapping same-name calls
//! whilst retaining the gateway's public `{turn_id}-{n}` `tool_id`. No `duration_s` is sent: a
//! finish is reported only when the whole batch ends.
//! A call the turn started and never finished (stopped before it ran, or dropped whilst it ran)
//! gets a `tool.complete` with an `error` when the turn ends ([`Unfinished`]). Any other
//! `tool.complete` has `is_error`, the agent's own verdict on the call: `summary` can be cut
//! short, so a client cannot always tell from it.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use hermes_agent::agent_loop::ToolRegistry as AgentTools;
use hermes_agent::{AgentCallbacks, InterruptController};
use hermes_config::GatewayConfig;
use hermes_core::secret_values::mask;
use hermes_core::{TerminalBackend, ToolError, ToolHandler, ToolSchema};
use hermes_tools::gateway_approval::{notify_with, GatewayApprovalBinding};
use hermes_tools::{ToolOverrides, ToolRegistry};
use serde_json::{json, Value};

use super::{Chat, LiveSession, Turn};

/// The platform whose toolsets a desktop turn is offered.
const PLATFORM: &str = "desktop";
/// The gateway's one user: every connection holds its one credential.
const USER: &str = "desktop";
/// The longest `context` a `tool.start` carries, in characters.
const CONTEXT_CHARS: usize = 200;
/// The longest `summary` a `tool.complete` carries, in characters.
const SUMMARY_CHARS: usize = 400;
/// The result of a command a stop ended.
pub(super) const STOPPED_COMMAND: &str = "[stopped by the user before it finished]";
/// The error a background command gets: nothing in the desktop could list or end it.
pub(super) const NO_BACKGROUND: &str = "background commands are not available in the desktop \
    yet; run only commands that finish in the foreground";
/// The `error` of a call a turn ended without finishing.
const UNFINISHED: &str = "stopped before it finished";

/// The gateway's tool registry and terminal, built when first needed.
pub(super) struct GatewayTools {
    pub(super) registry: Arc<ToolRegistry>,
    terminal: Arc<dyn TerminalBackend>,
    #[cfg(test)]
    pub(super) terminal_done: Arc<tokio::sync::Notify>,
}

impl GatewayTools {
    pub(super) fn new(chat: &Chat) -> Self {
        let terminal = hermes_environments::BackendManager::new(chat.config.terminal.clone())
            .terminal_backend();
        let store = Arc::new(hermes_skills::FileSkillStore::new(chat.skills_root()));
        let skills: Arc<dyn hermes_core::SkillProvider> =
            Arc::new(hermes_skills::SkillManager::new(store));
        let registry = Arc::new(ToolRegistry::new());
        hermes_tools::register_builtin_tools_with_data_dir(
            &registry,
            Arc::clone(&terminal),
            skills,
            chat.home.clone(),
            hermes_tools::unbound_browser(),
            false,
        );
        Self {
            registry,
            terminal,
            #[cfg(test)]
            terminal_done: Arc::new(tokio::sync::Notify::new()),
        }
    }
}

/// The only tools a desktop turn may be offered: each is read-only, edits files through the file
/// tools' guards (`patch`, `write_file`), keeps only its own list in the gateway's home (`todo`),
/// or (the terminal) is bound to the session's approvals and to the stop. Any other tool,
/// including one added later or from MCP or a plugin, is withheld: the desktop cannot yet ask
/// about it or stop it. Read-only is not enough:
/// `session_search` is withheld until sending session text to a summariser needs explicit consent
/// (the registry is built without it, so starting a session opens no sessions database).
pub(super) const OFFERED: &[&str] = &[
    "patch",
    "read_file",
    "search_files",
    "skill_view",
    "skills_list",
    "terminal",
    "todo",
    "web_search",
    "write_file",
];

/// The schemas a turn under `config` is offered: the platform's toolsets, kept to [`OFFERED`].
fn offered(tools: &GatewayTools, config: &GatewayConfig) -> Vec<ToolSchema> {
    let mut offered =
        hermes_tool_planning::resolve_platform_tool_schemas(config, PLATFORM, &tools.registry);
    offered.retain(|schema| OFFERED.contains(&schema.name.as_str()));
    for schema in offered
        .iter_mut()
        .filter(|schema| schema.name == "terminal")
    {
        if let Some(properties) = schema.parameters.properties.as_mut() {
            properties.shift_remove("background");
        }
    }
    offered
}

/// The names of the tools a turn under `config` is offered, sorted, by toolset.
pub(super) fn offered_by_toolset(
    tools: &GatewayTools,
    config: &GatewayConfig,
) -> BTreeMap<String, Vec<String>> {
    let offered = offered(tools, config);
    let mut by_toolset: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for schema in offered {
        let toolset = tools
            .registry
            .get_tool(&schema.name)
            .map(|tool| tool.toolset);
        by_toolset
            .entry(toolset.unwrap_or_default())
            .or_default()
            .push(schema.name);
    }
    by_toolset
}

/// `/tools`'s listing of `offered` ([`offered_by_toolset`]).
pub(super) fn listing(offered: &BTreeMap<String, Vec<String>>) -> String {
    let count: usize = offered.values().map(Vec::len).sum();
    if count == 0 {
        return "No tools are offered to this backend's turns.".to_string();
    }
    let mut text = format!("Tools offered to this backend's turns ({count}):");
    for (toolset, names) in offered {
        text.push_str(&format!("\n  {toolset}: {}", names.join(", ")));
    }
    text
}

/// Count of desktop tool calls currently executing, so Stop waits until
/// synchronous `block_in_place` calls return before dropping the turn future.
#[derive(Clone, Default)]
pub(super) struct ActiveTools {
    count: Arc<AtomicUsize>,
    idle: Arc<tokio::sync::Notify>,
}

struct ActiveGuard(ActiveTools);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if self.0.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

impl ActiveTools {
    fn enter(&self) -> ActiveGuard {
        self.count.fetch_add(1, Ordering::AcqRel);
        // Total order with InterruptController's store/load on ARM64 (Dekker).
        std::sync::atomic::fence(Ordering::SeqCst);
        ActiveGuard(self.clone())
    }

    pub(super) async fn wait_idle(&self) {
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            std::sync::atomic::fence(Ordering::SeqCst);
            if self.count.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }
}

/// What one turn's agent gets: its tools, the schemas the model is offered, and the callbacks
/// that report each call; the calls they started and have not finished; and the in-flight tracker.
pub(super) struct TurnTools {
    pub(super) agent: AgentTools,
    pub(super) offered: Vec<ToolSchema>,
    pub(super) callbacks: AgentCallbacks,
    pub(super) unfinished: Unfinished,
    pub(super) active: ActiveTools,
}

/// One started tool call awaiting its completion event.
struct PendingCall {
    call_id: String,
    tool_id: String,
    name: String,
}

/// A turn's calls reported started and not yet finished, oldest first.
#[derive(Clone, Default)]
pub(super) struct Unfinished(Arc<Mutex<VecDeque<PendingCall>>>);

impl Unfinished {
    /// Ends each call still open with `emit`, given its `tool.complete` payload.
    pub(super) fn close(&self, mut emit: impl FnMut(Value)) {
        let open: Vec<_> = lock(&self.0).drain(..).collect();
        for call in open {
            emit(json!({"tool_id": call.tool_id, "name": call.name, "error": UNFINISHED}));
        }
    }
}

/// The tools of `turn` in `session`, under `config` (the turn's configuration), for an agent
/// interrupted through `stop`.
pub(super) fn for_turn(
    tools: &GatewayTools,
    config: &GatewayConfig,
    turn: &Turn,
    session: &Arc<LiveSession>,
    stop: &InterruptController,
) -> TurnTools {
    let offered = offered(tools, config);
    // Without a local listener the existing session binding refuses new requests.
    let notify = notify_with(|_| async { false });
    let mut overrides = ToolOverrides::new();
    hermes_app_runtime::bind_terminal_approval(
        &mut overrides,
        Arc::clone(&tools.terminal),
        GatewayApprovalBinding {
            session_key: session.approval_key().to_string(),
            user_id: USER.to_string(),
            generation: session.approvals().clone(),
            notify,
        },
    );
    if let Some(asking) =
        super::cards::AskingTerminal::for_turn(turn, session.approvals(), stop, &tools.terminal)
    {
        overrides.insert("terminal".to_string(), Arc::new(asking));
    }
    if let Some(terminal) = overrides.remove("terminal") {
        let stoppable = Stoppable {
            inner: terminal,
            stop: stop.clone(),
            #[cfg(test)]
            on_done: Some(Arc::clone(&tools.terminal_done)),
        };
        overrides.insert("terminal".to_string(), Arc::new(stoppable));
    }
    let (agent, active) = register_turn_tools(tools, &offered, overrides, stop);
    let unfinished = Unfinished::default();
    TurnTools {
        agent,
        offered,
        callbacks: callbacks(turn, session, &unfinished),
        unfinished,
        active,
    }
}

fn register_turn_tools(
    tools: &GatewayTools,
    offered: &[ToolSchema],
    overrides: ToolOverrides,
    stop: &InterruptController,
) -> (AgentTools, ActiveTools) {
    let wanted: HashSet<String> = offered.iter().map(|schema| schema.name.clone()).collect();
    let overrides = Arc::new(overrides);
    let active = ActiveTools::default();
    let mut agent = AgentTools::new();
    for schema in tools.registry.get_definitions_for_names(&wanted) {
        let name = schema.name.clone();
        let registry = Arc::clone(&tools.registry);
        let overrides = Arc::clone(&overrides);
        let stop = stop.clone();
        let active = active.clone();
        agent.register_stoppable(
            name.clone(),
            schema,
            Arc::new(move |params| {
                let _guard = active.enter();
                if overrides.contains_key(&name) {
                    return Ok(Some(registry.dispatch_with(&name, params, &overrides)));
                }
                let stopped = Arc::new(AtomicBool::new(false));
                let stopped_flag = Arc::clone(&stopped);
                let stop_signal = stop.clone();
                let out = registry.dispatch_until(&name, params, async move {
                    stop_signal.interrupted().await;
                    stopped_flag.store(true, Ordering::Release);
                });
                Ok((!stopped.load(Ordering::Acquire)).then_some(out))
            }),
        );
    }
    (agent, active)
}

/// A tool that gives up when its turn's agent is interrupted: dropping the call ends what it
/// started (the terminal's process tree).
pub(super) struct Stoppable {
    pub(super) inner: Arc<dyn ToolHandler>,
    pub(super) stop: InterruptController,
    #[cfg(test)]
    pub(super) on_done: Option<Arc<tokio::sync::Notify>>,
}

#[async_trait::async_trait]
impl ToolHandler for Stoppable {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        if params.get("background").and_then(Value::as_bool) == Some(true) {
            return Err(ToolError::ExecutionFailed(NO_BACKGROUND.to_string()));
        }
        tokio::select! {
            biased;
            () = self.stop.interrupted() => Ok(STOPPED_COMMAND.to_string()),
            done = self.inner.execute(params) => {
                #[cfg(test)]
                if let Some(notify) = &self.on_done {
                    notify.notify_one();
                }
                done
            }
        }
    }

    fn schema(&self) -> ToolSchema {
        self.inner.schema()
    }
}

/// `tool.start` before each call and `tool.complete` after it, paired internally by call ID
/// whilst exposing `{turn_id}-{n}` as `tool_id`.
fn callbacks(turn: &Turn, session: &Arc<LiveSession>, unfinished: &Unfinished) -> AgentCallbacks {
    let running = Arc::clone(&unfinished.0);
    let calls = Arc::new(AtomicU64::new(0));
    let new_id = {
        let (calls, turn_id) = (calls, turn.turn_id.clone());
        move || format!("{turn_id}-{}", calls.fetch_add(1, Ordering::Relaxed) + 1)
    };
    let (start_turn, start_session) = (unslotted(turn), Arc::clone(session));
    let (started, start_id) = (Arc::clone(&running), new_id.clone());
    let (end_turn, end_session) = (unslotted(turn), Arc::clone(session));
    AgentCallbacks {
        on_tool_call_start: Some(Box::new(move |call_id: &str, name: &str, args: &Value| {
            let tool_id = start_id();
            lock(&started).push_back(PendingCall {
                call_id: call_id.to_string(),
                tool_id: tool_id.clone(),
                name: name.to_string(),
            });
            let payload = json!({"tool_id": tool_id, "name": name, "context": context(args)});
            start_turn.emit(&start_session, "tool.start", payload, None);
        })),
        on_tool_call_outcome: Some(Box::new(
            move |call_id: &str, name: &str, result: &str, failed: bool| {
                let id = {
                    let mut running = lock(&running);
                    running
                        .iter()
                        .position(|call| call.call_id == call_id)
                        .and_then(|at| running.remove(at))
                        .map_or_else(&new_id, |call| call.tool_id)
                };
                let payload = json!({"tool_id": id, "name": name, "is_error": failed,
                    "summary": shown(result, SUMMARY_CHARS)});
                end_turn.emit(&end_session, "tool.complete", payload, None);
            },
        )),
        ..AgentCallbacks::default()
    }
}

/// `turn` for sending its tools' events: without its slot, which only its last event releases,
/// so a tool still running after the turn cannot hold it.
fn unslotted(turn: &Turn) -> Turn {
    Turn {
        slot: None,
        ..turn.clone()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A call's one-line preview: the command, path, address or query it names, else its arguments.
fn context(arguments: &Value) -> String {
    let named = ["command", "path", "file_path", "url", "query", "pattern"]
        .iter()
        .find_map(|key| arguments.get(*key).and_then(Value::as_str));
    match (named, arguments) {
        (Some(text), _) => shown(text, CONTEXT_CHARS),
        (None, Value::Null) => String::new(),
        (None, other) => shown(&other.to_string(), CONTEXT_CHARS),
    }
}

/// `text` on one line for a terminal, at most `limit` characters: control, zero-width, filler,
/// variation selector, tag and direction characters dropped, then known secret values masked
/// and white space collapsed, so a call cannot redraw the screen, hide text, reorder what is
/// shown or split a secret to keep it unmasked.
fn shown(text: &str, limit: usize) -> String {
    let hidden = |c: &char| {
        (c.is_control() && !c.is_whitespace())
            || matches!(c, '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{115f}' | '\u{1160}'
                | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e007f}' | '\u{e0100}'..='\u{e01ef}')
    };
    let kept: String = text.chars().filter(|c| !hidden(c)).collect();
    let line = mask(&kept).split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= limit {
        return line;
    }
    line.chars().take(limit - 3).chain("...".chars()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_is_one_short_line_without_hidden_characters() {
        assert_eq!(
            context(&json!({"command": "ls\u{1b}[2J -la\n\u{202e}x"})),
            "ls[2J -la x"
        );
        assert_eq!(context(&json!({"path": "/tmp/a"})), "/tmp/a");
        assert_eq!(context(&json!({"todos": [1]})), r#"{"todos":[1]}"#);
        assert_eq!(context(&Value::Null), "");
        let long = shown(&"x".repeat(500), 10);
        assert_eq!(long, "xxxxxxx...");
        // Zero-width, soft hyphen, isolate and direction marks all go.
        let hidden = "a\u{200b}\u{00ad}\u{061c}\u{2066}\u{2060}\u{feff}\u{7}b\u{2069}";
        assert_eq!(shown(hidden, CONTEXT_CHARS), "ab");
        assert_eq!(shown(&"y".repeat(1000), SUMMARY_CHARS).chars().count(), 400);
        assert_eq!(
            context(&json!({"command": "z".repeat(300)}))
                .chars()
                .count(),
            200
        );
    }

    #[test]
    fn a_preview_drops_fillers_variation_selectors_and_tags() {
        let hidden = "a\u{034f}\u{115f}\u{1160}\u{3164}\u{fe00}\u{fe0f}\u{fff9}\u{fffb}\u{e0001}\
                      \u{e0041}\u{e007f}\u{e0100}\u{e01ef}\u{180b}\u{180d}\u{180f}\u{ffa0}\
                      \u{17b4}\u{17b5}b";
        assert_eq!(shown(hidden, CONTEXT_CHARS), "ab");
    }

    #[test]
    fn a_preview_masks_a_secret_split_by_a_hidden_character() {
        let value = uuid::Uuid::new_v4().simple().to_string();
        hermes_core::secret_values::register("DESKTOP_SPLIT_PREVIEW_API_KEY", &value);
        let split = format!("{}\u{200b}{}", &value[..8], &value[8..]);
        let preview = context(&json!({"command": format!("echo {split}")}));
        assert!(!preview.contains(&value), "{preview}");
    }

    #[test]
    fn a_preview_masks_known_secret_values() {
        // Made at run time: a random value the registry takes as a secret.
        let value = uuid::Uuid::new_v4().simple().to_string();
        hermes_core::secret_values::register("DESKTOP_PREVIEW_API_KEY", &value);
        let preview = context(&json!({"command": format!("curl -H 'Bearer {value}' x")}));
        assert!(!preview.contains(&value), "{preview}");
        let bare = context(&json!({"token": value}));
        assert!(!bare.contains(&value), "{bare}");
    }

    #[test]
    fn the_listing_names_each_toolsets_tools() {
        let offered = BTreeMap::from([
            (
                "file".to_string(),
                vec!["read_file".to_string(), "write_file".to_string()],
            ),
            ("terminal".to_string(), vec!["terminal".to_string()]),
        ]);
        assert_eq!(
            listing(&offered),
            "Tools offered to this backend's turns (3):\n  file: read_file, write_file\n  terminal: terminal"
        );
        assert_eq!(
            listing(&BTreeMap::new()),
            "No tools are offered to this backend's turns."
        );
    }

    #[test]
    fn closing_ends_each_open_call_once() {
        let unfinished = Unfinished::default();
        lock(&unfinished.0).extend([
            PendingCall {
                call_id: "c-1".into(),
                tool_id: "t-1".into(),
                name: "terminal".into(),
            },
            PendingCall {
                call_id: "c-2".into(),
                tool_id: "t-2".into(),
                name: "read_file".into(),
            },
        ]);
        let mut sent = Vec::new();
        unfinished.close(|payload| sent.push(payload));
        assert_eq!(
            sent,
            [
                json!({"tool_id": "t-1", "name": "terminal", "error": UNFINISHED}),
                json!({"tool_id": "t-2", "name": "read_file", "error": UNFINISHED}),
            ]
        );
        unfinished.close(|payload| panic!("closed twice: {payload}"));
    }

    #[tokio::test]
    async fn callbacks_pair_out_of_order_same_name_calls_by_call_id() {
        let home = tempfile::tempdir().unwrap();
        let chat = super::super::admissions_tests::gateway(home.path(), "http://127.0.0.1:0/v1");
        let (conn, mut events) = super::super::admissions_tests::canonical(1);
        let id = super::super::admissions_tests::create(&chat, &conn).await;
        let session = chat.lock_sessions().get(&id).cloned().unwrap();
        let turn = Turn {
            chat: Arc::clone(&chat),
            id,
            turn_id: "turn".to_string(),
            slot: None,
            owner: conn.id,
            allow_workspace_instructions: false,
            admission: None,
            receipt: String::new(),
            turn_config: super::super::defaults::TurnModelConfig::default(),
        };
        let unfinished = Unfinished::default();
        let cb = callbacks(&turn, &session, &unfinished);
        let start = cb.on_tool_call_start.as_ref().unwrap();
        let outcome = cb.on_tool_call_outcome.as_ref().unwrap();
        start("c1", "web_search", &json!({"query": "first"}));
        start("c2", "web_search", &json!({"query": "second"}));
        outcome("unmatched", "web_search", "extra", false);
        outcome("c2", "web_search", "second-ok", false);
        outcome("c1", "web_search", "first-ok", false);
        let mut seen = Vec::new();
        for _ in 0..5 {
            let frame = events.recv().await.unwrap();
            seen.push(serde_json::from_str::<Value>(&frame.text).unwrap()["params"].clone());
        }
        assert_eq!(seen[2]["payload"]["tool_id"], "turn-3");
        assert_eq!(seen[3]["payload"]["tool_id"], "turn-2");
        assert_eq!(seen[3]["payload"]["summary"], "second-ok");
        assert_eq!(seen[4]["payload"]["tool_id"], "turn-1");
        assert_eq!(seen[4]["payload"]["summary"], "first-ok");
        assert!(lock(&unfinished.0).is_empty());
    }

    #[tokio::test]
    async fn active_tools_waits_until_last_guard_drops() {
        let active = ActiveTools::default();
        let g1 = active.enter();
        let g2 = active.enter();
        let wait = {
            let active = active.clone();
            tokio::spawn(async move { active.wait_idle().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        drop(g1);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!wait.is_finished(), "wait_idle woke with one guard held");
        drop(g2);
        tokio::time::timeout(std::time::Duration::from_secs(1), wait)
            .await
            .expect("wait_idle woke after last guard dropped")
            .unwrap();
    }
}
