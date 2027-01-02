// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Command approval in desktop turns: a command that needs confirmation never runs without a
//! grant; a grant is one-use, bound to the exact parameters, lapses with a turn that began after
//! it and belongs to one live session. Exercise the local card and direct grants separately.
//!
//! The tests on a real file run on Unix only: they use `chmod`, and a Windows path holds
//! backslashes, which an approval prompt refuses to show.
// Elsewhere the imports that only those tests use are idle.
#![cfg_attr(not(unix), allow(unused_imports))]

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use hermes_tools::gateway_approval::{self, Resolution};

use super::admissions_tests::{canonical, create, gateway, next_event, submit};
use super::tools_tests::{last_tool_result, model, terminal, turn_events, Reply};
#[cfg(unix)]
use super::tools_tests::{until, Model};
use super::*;

/// The key `session`'s command approvals are kept under.
fn approval_key(chat: &Chat, session: &str) -> String {
    chat.lock_sessions()
        .get(session)
        .expect("a live session")
        .approval_key()
        .to_string()
}

/// Approves `session`'s pending request, as its one user (`desktop`).
fn approve(chat: &Chat, session: &str) -> Resolution {
    gateway_approval::approve(&approval_key(chat, session), "desktop")
}

#[cfg(unix)]
/// Grants `command` to `session`, as an answer to its request would.
async fn grant(chat: &Chat, session: &str, command: &str) {
    let live = chat.lock_sessions().get(session).cloned();
    let binding = gateway_approval::GatewayApprovalBinding {
        session_key: approval_key(chat, session),
        user_id: "desktop".to_string(),
        generation: live.expect("a live session").approvals().clone(),
        notify: gateway_approval::notify_with(|_| async { true }),
    };
    // The agent trims a command before it runs it, and a grant holds only for the same text.
    let command = command.trim();
    let params = json!({ "command": command });
    let asked = gateway_approval::authorise(&binding, command, &params).await;
    assert!(asked.is_err(), "the command needs an answer first");
    assert_eq!(approve(chat, session), Resolution::Resolved);
}

/// What `gateway_approval` tells the model about a command it refused.
const REFUSED: &str = "requires explicit user approval";

#[cfg(unix)]
/// A file the tests ask to make world-writable, and whether it still is not.
pub(super) struct Guarded(std::path::PathBuf);

#[cfg(unix)]
impl Guarded {
    pub(super) fn new(home: &std::path::Path) -> Self {
        let path = home.join("guarded");
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        Self(path)
    }

    /// A command that needs confirmation (the default tool policy refuses any `rm` outright).
    pub(super) fn command(&self) -> String {
        format!("chmod 777 {} ", self.0.display())
    }

    pub(super) fn untouched(&self) -> bool {
        let mode = std::fs::metadata(&self.0).unwrap().permissions().mode();
        mode & 0o777 == 0o600
    }
}

/// A local app's turn that waits on the card for a command on `file`.
#[cfg(unix)]
struct Asked {
    chat: Arc<Chat>,
    model: Model,
    client: Conn,
    events: tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
    session: String,
    card: Value,
}

#[cfg(unix)]
impl Asked {
    async fn new(home: &std::path::Path, file: &Guarded) -> Self {
        let model = model(vec![
            terminal(file.command().trim_end()),
            Reply::Text("done"),
        ]);
        let chat = gateway(home, &model.api);
        let (mut client, mut events) = canonical(1);
        client.origin = Origin::Local;
        client.host_read = true;
        let session = create(&chat, &client).await;
        let prompt = json!({
            "session_id":session, "submission_id":"a", "text":"test", "approval_cards":true
        });
        chat.call(&client, "prompt.submit", prompt).await.unwrap();
        let mut asked = next_event(&mut events, "approval.request").await;
        let card = asked["payload"].take();
        Self {
            chat,
            model,
            client,
            events,
            session,
            card,
        }
    }

    /// Answers the card from `conn`: allow once, with `key` set to `value` instead.
    async fn answer(&self, conn: &Conn, key: &str, value: Value) -> Result<Value, RpcError> {
        let id = &self.card["request_id"];
        let mut answer = json!({"session_id":self.session, "request_id":id, "choice":"once"});
        answer[key] = value;
        let mut reply = self.chat.call(conn, "approval.respond", answer).await?;
        Ok(reply["status"].take())
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn only_the_local_submitter_can_approve_the_waiting_call_once() {
    let home = tempfile::tempdir().unwrap();
    let file = Guarded::new(home.path());
    let mut asked = Asked::new(home.path(), &file).await;
    assert!(file.untouched());
    assert_eq!(asked.card["command"], file.command().trim_end());
    assert!(asked.card["settings"].is_null());
    let id = asked.card["request_id"].clone();
    assert!(uuid::Uuid::parse_str(id.as_str().unwrap()).is_ok());

    let (other, _unused) = canonical(2);
    let once = || json!("once");
    let elsewhere = asked.answer(&other, "choice", once()).await;
    assert_eq!(elsewhere.unwrap(), "ended");
    let wrong_chat = asked.answer(&asked.client, "session_id", json!("other"));
    assert_eq!(wrong_chat.await.unwrap(), "ended");
    assert!(file.untouched());
    for status in ["allowed", "ended"] {
        let answered = asked.answer(&asked.client, "choice", once()).await;
        assert_eq!(answered.unwrap(), status);
    }
    let seen = turn_events(&mut asked.events).await;
    assert!(seen
        .iter()
        .any(|event| event["type"] == "approval.closed" && event["payload"]["request_id"] == id));
    assert!(!file.untouched(), "the original call ran");
}

/// Refusing the card runs nothing, and the model is told that the user refused. Before that, an
/// answer that asks for more than this one command is turned away and leaves the card waiting.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_wider_answer_is_turned_away_and_a_refused_card_runs_nothing() {
    let home = tempfile::tempdir().unwrap();
    let file = Guarded::new(home.path());
    let mut asked = Asked::new(home.path(), &file).await;
    for (key, value) in [
        ("choice", json!("always")),
        ("choice", json!("session")),
        ("workdir", json!("other")),
        ("all", json!(true)),
        ("all", json!(false)),
        ("reason", json!("unused")),
    ] {
        let error = asked.answer(&asked.client, key, value).await.unwrap_err();
        assert_eq!(error.0, INVALID_PARAMS, "{key}");
        assert!(file.untouched());
    }
    let refused = asked.answer(&asked.client, "choice", json!("deny")).await;
    assert_eq!(refused.unwrap(), "refused");
    turn_events(&mut asked.events).await;
    let told = last_tool_result(&asked.model, 1);
    assert!(told.contains("did not allow this command"), "{told}");
    assert!(file.untouched());
}

/// Without an opted-in listener no request is sent or kept, even to a local app that may answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_needs_confirmation_is_refused_and_leaves_no_request() {
    let home = tempfile::tempdir().unwrap();
    let model = model(vec![
        terminal("chmod 777 /nonexistent-g4c"),
        terminal("chmod 777 /nonexistent-g4d"),
        Reply::Text("done"),
    ]);
    let chat = gateway(home.path(), &model.api);
    let (mut conn, mut events) = canonical(1);
    conn.origin = Origin::Local;
    conn.host_read = true;
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();

    let seen = turn_events(&mut events).await;
    assert!(
        seen.iter().all(|e| e["type"] != "approval.request"),
        "{seen:?}"
    );
    // A pending request would have the second command refused for another reason.
    for request in [1, 2] {
        let refused = last_tool_result(&model, request);
        assert!(
            refused.contains("could not be sent to the user"),
            "{refused}"
        );
    }
    assert_eq!(approve(&chat, &session), Resolution::NothingPending);
}

/// A grant runs the command it was made for once, with exactly the parameters approved.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_runs_its_command_once_and_only_with_the_same_parameters() {
    let home = tempfile::tempdir().unwrap();
    let guarded = Guarded::new(home.path());
    let command = guarded.command();
    let changed = json!({"command": command, "timeout": 30}).to_string();
    let model = model(vec![
        terminal(&command),
        Reply::Text("asked"),
        Reply::Tool("terminal", changed),
        terminal(&command),
        terminal(&command),
        Reply::Text("done"),
    ]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    turn_events(&mut events).await;
    grant(&chat, &session, &command).await;

    submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
    turn_events(&mut events).await;
    // Changed parameters do not use the grant.
    let changed = last_tool_result(&model, 3);
    assert!(changed.contains(REFUSED), "{changed}");
    // The same parameters do, once.
    let ran = last_tool_result(&model, 4);
    assert!(!ran.contains(REFUSED), "{ran}");
    assert!(!guarded.untouched(), "the approved command ran");
    let again = last_tool_result(&model, 5);
    assert!(again.contains(REFUSED), "{again}");
    assert_eq!(approve(&chat, &session), Resolution::NothingPending);
}

#[cfg(unix)]
/// A grant made before a turn began lapses when that turn ends, even unused.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_lapses_when_a_turn_that_began_after_it_ends() {
    let home = tempfile::tempdir().unwrap();
    let guarded = Guarded::new(home.path());
    let command = guarded.command();
    let model = model(vec![
        terminal(&command),
        Reply::Text("asked"),
        Reply::Text("chatted"),
        terminal(&command),
        Reply::Text("done"),
    ]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    turn_events(&mut events).await;
    grant(&chat, &session, &command).await;
    submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
    turn_events(&mut events).await;

    submit(&chat, &conn, &session, "U3", "s-3").await.unwrap();
    turn_events(&mut events).await;
    assert!(guarded.untouched(), "the lapsed grant did not run it");
    let refused = last_tool_result(&model, 4);
    assert!(refused.contains(REFUSED), "{refused}");
    gateway_approval::clear(&approval_key(&chat, &session));
}

#[cfg(unix)]
/// One session's grant is never used by another session's turn.
#[tokio::test(flavor = "multi_thread")]
async fn one_sessions_grant_is_not_used_by_another_session() {
    let home = tempfile::tempdir().unwrap();
    let guarded = Guarded::new(home.path());
    let command = guarded.command();
    let model = model(vec![
        terminal(&command),
        Reply::Text("asked"),
        terminal(&command),
        Reply::Text("done"),
    ]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let first = create(&chat, &conn).await;
    let second = create(&chat, &conn).await;
    submit(&chat, &conn, &first, "U1", "s-1").await.unwrap();
    turn_events(&mut events).await;
    grant(&chat, &first, &command).await;

    submit(&chat, &conn, &second, "U2", "s-2").await.unwrap();
    turn_events(&mut events).await;
    assert!(
        guarded.untouched(),
        "the other session's grant did not run it"
    );
    let refused = last_tool_result(&model, 3);
    assert!(refused.contains(REFUSED), "{refused}");
    assert_ne!(approval_key(&chat, &first), approval_key(&chat, &second));
    for session in [first, second] {
        gateway_approval::clear(&approval_key(&chat, &session));
    }
}

/// A session's drop retires its scope (a call still bound to it is refused) and clears its
/// grant (nothing else under its key can use it).
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_session_retires_and_clears_its_approvals() {
    let session = LiveSession::new(Arc::default());
    let key = session.approval_key().to_string();
    let binding = |generation| gateway_approval::GatewayApprovalBinding {
        session_key: key.clone(),
        user_id: "desktop".to_string(),
        generation,
        notify: gateway_approval::notify_with(|_| async { true }),
    };
    let held = binding(session.approvals().clone());
    let params = json!({"command": "chmod 777 /nonexistent-g4b"});
    let command = "chmod 777 /nonexistent-g4b";
    assert!(gateway_approval::authorise(&held, command, &params)
        .await
        .is_err());
    assert_eq!(
        gateway_approval::approve(&key, "desktop"),
        Resolution::Resolved
    );

    drop(session);
    let ended = gateway_approval::authorise(&held, command, &params)
        .await
        .unwrap_err();
    assert!(ended.contains("the conversation has ended"), "{ended}");
    let fresh = binding(Default::default());
    let refused = gateway_approval::authorise(&fresh, command, &params).await;
    assert!(refused.is_err(), "the grant was cleared with the session");
    gateway_approval::clear(&key);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_with_no_listening_connection_refuses_the_command_outright() {
    let home = tempfile::tempdir().unwrap();
    let guarded = Guarded::new(home.path());
    let command = guarded.command();
    let model = model(vec![terminal(&command), Reply::Text("done")]);
    let chat = gateway(home.path(), &model.api);
    let (conn, events) = canonical(1);
    let session = create(&chat, &conn).await;
    // Nobody is listening when the command needs approval.
    drop(events);
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();

    until("the model's second request", || model.count() == 2).await;
    let results = model.tool_results(1);
    assert!(
        results
            .iter()
            .any(|r| r.contains("could not be sent to the user")),
        "{results:?}"
    );
    assert!(guarded.untouched(), "the command did not run");
    assert_eq!(approve(&chat, &session), Resolution::NothingPending);
}

/// A desktop client approves one waiting command once: it runs exactly once, the turn continues,
/// and the answer cannot be reused for another command.
#[tokio::test(flavor = "multi_thread")]
async fn approval_answer_runs_command_once() {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().to_str().unwrap().replace('\\', "/");
    let marker = format!("{folder}/ran.txt");
    let command = format!("echo ran >> \"{marker}\" && chmod 777 \"{marker}\"");
    let model = model(vec![
        terminal(&command),
        Reply::Text("done"),
        terminal(&command),
        Reply::Text("again"),
    ]);
    let chat = gateway(home.path(), &model.api);
    let (mut client, mut events) = canonical(1);
    client.origin = Origin::Local;
    client.host_read = true;
    let session = create(&chat, &client).await;
    let prompt = json!({
        "session_id": session, "submission_id": "a", "text": "test", "approval_cards": true
    });
    chat.call(&client, "prompt.submit", prompt).await.unwrap();
    let card = next_event(&mut events, "approval.request").await["payload"].clone();
    let first_id = card["request_id"].as_str().unwrap().to_string();
    assert_eq!(card["command"], command.as_str());

    // Only the local client that submitted the turn sees its pending approval, with once/deny.
    let (other, _other_events) = canonical(2);
    let none = chat
        .call(&other, "approval.pending", json!({"session_id": session}))
        .await
        .unwrap();
    assert_eq!(none["approvals"], json!([]));
    let listed = chat
        .call(&client, "approval.pending", json!({"session_id": session}))
        .await
        .unwrap();
    let approvals = listed["approvals"].as_array().unwrap();
    assert_eq!(approvals.len(), 1, "{listed}");
    assert_eq!(approvals[0]["request_id"], first_id.as_str());
    assert_eq!(approvals[0]["choices"], json!(["once", "deny"]));
    let missing = chat
        .call(
            &client,
            "approval.pending",
            json!({"session_id": "missing"}),
        )
        .await
        .unwrap_err();
    assert_eq!(missing.0, SESSION_NOT_FOUND);
    let absent = chat
        .call(&client, "approval.pending", json!({}))
        .await
        .unwrap_err();
    assert_eq!(absent.0, SESSION_NOT_FOUND);
    let extra = chat
        .call(
            &client,
            "approval.pending",
            json!({"session_id": session, "extra": true}),
        )
        .await
        .unwrap_err();
    assert_eq!(extra.0, INVALID_PARAMS);

    // A wider answer is turned away and leaves the card waiting.
    for choice in ["session", "always"] {
        let err = chat
            .call(
                &client,
                "approval.respond",
                json!({"session_id": session, "request_id": first_id, "choice": choice}),
            )
            .await
            .unwrap_err();
        assert_eq!(err.0, INVALID_PARAMS, "{choice}");
    }

    // Approve once: the command runs once and the turn continues to its reply.
    let answered = chat
        .call(
            &client,
            "approval.respond",
            json!({"session_id": session, "request_id": first_id, "choice": "once"}),
        )
        .await
        .unwrap();
    assert_eq!(answered["status"], "allowed");
    let seen = turn_events(&mut events).await;
    assert_eq!(
        seen.last().unwrap()["payload"]["status"],
        "complete",
        "{seen:?}"
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "ran\n");
    let ran = last_tool_result(&model, 1);
    assert!(!ran.contains(REFUSED), "{ran}");
    let empty = chat
        .call(&client, "approval.pending", json!({"session_id": session}))
        .await
        .unwrap();
    assert_eq!(empty["approvals"], json!([]));

    // The consumed answer cannot be replayed for another command: the second request needs its
    // own answer, and denying it runs nothing.
    chat.call(
        &client,
        "prompt.submit",
        json!({
            "session_id": session, "submission_id": "b", "text": "again", "approval_cards": true
        }),
    )
    .await
    .unwrap();
    let second = next_event(&mut events, "approval.request").await;
    let second_id = second["payload"]["request_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(second_id, first_id);
    let replay = chat
        .call(
            &client,
            "approval.respond",
            json!({"session_id": session, "request_id": first_id, "choice": "once"}),
        )
        .await
        .unwrap();
    assert_eq!(replay["status"], "ended");
    let denied = chat
        .call(
            &client,
            "approval.respond",
            json!({"session_id": session, "request_id": second_id, "choice": "deny"}),
        )
        .await
        .unwrap();
    assert_eq!(denied["status"], "refused");
    let seen = turn_events(&mut events).await;
    assert_eq!(
        seen.last().unwrap()["payload"]["status"],
        "complete",
        "{seen:?}"
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "ran\n");
    let refused = last_tool_result(&model, 3);
    assert!(refused.contains("did not allow this command"), "{refused}");
    assert_eq!(approve(&chat, &session), Resolution::NothingPending);
}
