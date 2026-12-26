// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::future::Future;
use std::sync::{Arc, Barrier, Mutex as StdMutex};

use jiff::Timestamp;

use hermes_config::session::{SessionConfig, SessionResetPolicy, SessionType};
use hermes_core::types::Message;
use hermes_tools::backends::browser::unavailable_browser_backend;
use hermes_tools::session_browsers::{BrowserReleaseQueue, BrowserRetirer, SessionBrowsers};

use super::{
    is_slack_shared_channel, rewind_complete_user_turns, Session, SessionAdmission, SessionContext,
    SessionGeneration, SessionManager, SessionTransition,
};

async fn seed_rewind_session(manager: &SessionManager, key: &str) -> (SessionGeneration, String) {
    let admission = manager
        .admit_session("telegram", "rewind-fixture", "user1", None)
        .await
        .expect("admit rewind session");
    let generation = admission.generation;
    let id = manager
        .logical_session_id(key, &generation)
        .await
        .expect("logical id");
    assert_ne!(id, key);
    for msg in [
        Message::user("question"),
        Message::assistant("draft"),
        Message::tool_result("call-1", "ok"),
        Message::assistant("answer"),
    ] {
        manager.add_message(key, msg).await;
    }
    (generation, id)
}

async fn run_rewind_with_barriers(
    mgr: Arc<SessionManager>,
    key: &'static str,
    generation: SessionGeneration,
    entered: Arc<Barrier>,
    release: Arc<Barrier>,
) -> Result<Option<usize>, String> {
    mgr.rewind_turn_messages(key, &generation, 1, move |_, _, _, _| {
        entered.wait();
        release.wait();
        Ok(true)
    })
    .await
}

fn idle_manager_with_browsers() -> (SessionManager, SessionBrowsers, BrowserReleaseQueue) {
    let manager = SessionManager::new(SessionConfig {
        reset_policy: SessionResetPolicy::Idle { timeout_minutes: 0 },
        ..SessionConfig::default()
    });
    let browsers = SessionBrowsers::new(|| unavailable_browser_backend("fixture browser"));
    let queue = BrowserReleaseQueue::start(browsers.clone());
    (manager, browsers, queue)
}

async fn run_after_slot_release<F, T>(retirer: &BrowserRetirer, key: &str, op: F) -> T
where
    F: Future<Output = T>,
{
    let tool = retirer.lease(key).tool_overrides()["browser_snapshot"].clone();
    let _ = tool.execute(serde_json::json!({})).await;
    let mut held = Vec::new();
    while let Ok(Some(slot)) = retirer.try_reserve() {
        held.push(slot);
    }
    let (result, ()) = tokio::join!(op, async {
        tokio::task::yield_now().await;
        drop(held.pop());
    });
    drop(held);
    result
}

#[tokio::test]
async fn host_rewind_rejects_storage_errors_precondition_and_stale_generation() {
    let manager = SessionManager::new(SessionConfig::default());
    let key = "telegram:rewind-fixture";
    let (generation, id) = seed_rewind_session(&manager, key).await;
    let original = manager.turn_messages(key, &generation).await.expect("msgs");

    let id_err = id.clone();
    let storage_res = manager
        .rewind_turn_messages(key, &generation, 1, move |sid, turns, content, req| {
            assert_eq!(
                (sid, turns, content.as_deref(), req),
                (id_err, 1, Some("question"), 1)
            );
            Err("storage failed".into())
        })
        .await;
    assert!(storage_res.is_err());
    assert_eq!(
        manager.turn_messages(key, &generation).await.expect("msgs"),
        original
    );

    assert!(manager
        .rewind_turn_messages(key, &generation, 1, |_, _, _, _| Ok(false))
        .await
        .is_err());
    let stale_gen = SessionGeneration::default();
    let stale = manager
        .rewind_turn_messages(key, &stale_gen, 1, |_, _, _, _| panic!("stale gen"))
        .await
        .expect("stale gen");
    assert_eq!(stale, None);
    let zero = manager
        .rewind_turn_messages(key, &generation, 0, |_, _, _, _| panic!("zero no-op"))
        .await
        .expect("zero turn");
    assert_eq!(zero, Some(0));
}

#[tokio::test]
async fn host_rewind_rewinds_complete_turn_and_ignores_orphan_assistant_messages() {
    let manager = SessionManager::new(SessionConfig::default());
    let key = "telegram:rewind-fixture";
    let (generation, id) = seed_rewind_session(&manager, key).await;
    let original = manager.turn_messages(key, &generation).await.expect("msgs");
    let durable = Arc::new(StdMutex::new(original));

    let mismatch = Arc::clone(&durable);
    let mismatch_res = manager
        .rewind_turn_messages(key, &generation, 1, move |_, expected, _, _| {
            let count = mismatch
                .lock()
                .expect("durable lock")
                .iter()
                .filter(|m| m.role == hermes_core::MessageRole::User)
                .count();
            Ok(count == expected + 1)
        })
        .await;
    assert!(mismatch_res.is_err());

    let durable_cb = Arc::clone(&durable);
    let rewound = manager
        .rewind_turn_messages(key, &generation, 1, move |sid, turns, content, req| {
            assert_eq!((sid, turns, content.as_deref()), (id, 1, Some("question")));
            let mut stored = durable_cb.lock().expect("durable lock");
            Ok(rewind_complete_user_turns(&mut stored, req).0 > 0)
        })
        .await
        .expect("rewind ok");
    assert_eq!(rewound, Some(4));
    assert!(manager
        .turn_messages(key, &generation)
        .await
        .expect("msgs")
        .is_empty());

    manager.add_message(key, Message::assistant("orphan")).await;
    let orphan = manager
        .rewind_turn_messages(key, &generation, 1, |_, _, _, _| panic!("no user turn"))
        .await
        .expect("orphan rewind");
    assert_eq!(orphan, Some(0));
    assert_eq!(
        manager
            .turn_messages(key, &generation)
            .await
            .expect("orphan msgs"),
        vec![Message::assistant("orphan")]
    );
}

async fn start_blocked_rewind(
    manager: &Arc<SessionManager>,
    key: &'static str,
    generation: SessionGeneration,
) -> (
    tokio::task::JoinHandle<Result<Option<usize>, String>>,
    Arc<Barrier>,
) {
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let task = tokio::spawn(run_rewind_with_barriers(
        Arc::clone(manager),
        key,
        generation,
        Arc::clone(&entered),
        Arc::clone(&release),
    ));
    tokio::task::spawn_blocking(move || entered.wait())
        .await
        .expect("entered");
    (task, release)
}

#[tokio::test]
async fn host_rewind_blocks_idle_expiry_while_op_lock_held() {
    let manager = Arc::new(SessionManager::new(SessionConfig::default()));
    let key = "telegram:rewind-fixture";
    let (generation, _) = seed_rewind_session(&manager, key).await;
    assert_eq!(
        run_rewind_with_barriers(
            Arc::clone(&manager),
            key,
            generation.clone(),
            Arc::new(Barrier::new(1)),
            Arc::new(Barrier::new(1)),
        )
        .await
        .expect("normal rewind"),
        Some(4)
    );
    manager.add_message(key, Message::user("locked-turn")).await;

    let (task, release) = start_blocked_rewind(&manager, key, generation).await;
    {
        let mut sessions = manager.sessions.write().await;
        let entry = sessions.get_mut(key).expect("entry");
        entry.session.reset_policy = SessionResetPolicy::Idle { timeout_minutes: 1 };
        entry.session.last_active_at = Timestamp::now()
            .checked_sub(jiff::Span::new().hours(2))
            .expect("sub 2h");
    }
    assert!(manager.expire_idle_session_snapshots().await.is_empty());
    tokio::task::spawn_blocking(move || release.wait())
        .await
        .expect("release");
    assert_eq!(task.await.expect("join").expect("rewind"), Some(1));
}

#[tokio::test]
async fn host_rewind_abort_completes_detached_and_unblocks_other_sessions() {
    let manager = Arc::new(SessionManager::new(SessionConfig::default()));
    let key = "telegram:rewind-fixture";
    let (generation, _) = seed_rewind_session(&manager, key).await;
    let other_adm = manager
        .admit_session("telegram", "other-session", "user2", None)
        .await
        .expect("admit other");
    assert!(
        manager
            .replace_messages(
                key,
                vec![Message::assistant("orphan"), Message::user("slow-turn")],
            )
            .await
    );

    let (task, release) = start_blocked_rewind(&manager, key, generation.clone()).await;
    manager
        .add_message("telegram:other-session", Message::user("unblocked"))
        .await;
    let other_msgs = manager
        .turn_messages("telegram:other-session", &other_adm.generation)
        .await
        .expect("other msgs");
    assert_eq!(other_msgs.len(), 1);

    task.abort();
    let mgr_same = Arc::clone(&manager);
    let same_add = tokio::spawn(async move {
        mgr_same
            .add_message(key, Message::user("after-rewind"))
            .await;
    });
    tokio::task::spawn_blocking(move || release.wait())
        .await
        .expect("release");
    same_add.await.expect("same_add");
    let final_msgs = manager
        .turn_messages(key, &generation)
        .await
        .expect("final");
    assert_eq!(final_msgs.len(), 2);
    assert_eq!(final_msgs[0].content.as_deref(), Some("orphan"));
    assert_eq!(final_msgs[1].content.as_deref(), Some("after-rewind"));
}

#[tokio::test]
async fn host_rewind_returns_none_if_session_disappears_and_prunes_dead_locks() {
    let manager = Arc::new(SessionManager::new(SessionConfig::default()));
    let key = "telegram:rewind-fixture";
    let (generation, _) = seed_rewind_session(&manager, key).await;
    let sessions_drop = Arc::clone(&manager.sessions);
    assert_eq!(
        manager
            .rewind_turn_messages(key, &generation, 1, move |_, _, _, _| {
                sessions_drop.blocking_write().remove(key);
                Ok(true)
            })
            .await
            .expect("disappeared session result"),
        None
    );
    let _prune = manager.session_op_lock("telegram:prune-check").await;
    assert_eq!(manager.session_locks.read().await.len(), 1);
}

#[tokio::test]
async fn compaction_rejects_a_stale_snapshot_in_the_same_generation() {
    let manager = SessionManager::new(SessionConfig::default());
    let admission = manager
        .admit_session("telegram", "compaction", "user1", None)
        .await
        .expect("admit compaction");
    let key = "telegram:compaction";
    let generation = &admission.generation;
    let previous = Message::user("Previous message");
    let concurrent = Message::assistant("Newly completed answer");
    let summary = Message::assistant("Summary");
    manager.add_message(key, previous.clone()).await;
    let snapshot = manager.turn_messages(key, generation).await.expect("snap");
    manager.add_message(key, concurrent.clone()).await;

    assert_eq!(
        manager
            .replace_turn_messages_if_unchanged(key, generation, &snapshot, vec![summary.clone()])
            .await,
        Some(false)
    );
    let current = manager.turn_messages(key, generation).await.expect("curr");
    assert_eq!(current, vec![previous, concurrent.clone()]);
    assert_eq!(
        manager
            .replace_turn_messages_if_unchanged(
                key,
                generation,
                &current,
                vec![summary.clone(), concurrent.clone()]
            )
            .await,
        Some(true)
    );
    assert_eq!(
        manager
            .turn_messages(key, generation)
            .await
            .expect("compacted"),
        vec![summary.clone(), concurrent]
    );
    manager.reset_session(key).await;
    assert_eq!(
        manager
            .replace_turn_messages_if_unchanged(key, generation, &[], vec![summary])
            .await,
        None
    );
}

#[tokio::test]
async fn overlapping_policy_resets_pin_only_their_own_browser_generation() {
    let (manager, browsers, queue) = idle_manager_with_browsers();
    let retirer = queue.retirer();
    let admit = |chat| manager.admit_session("telegram", chat, "user1", Some(&retirer));
    let before = admit("shared").await.expect("admit before");
    let other = admit("other").await.expect("admit other");
    let (first, second) = tokio::join!(admit("shared"), admit("shared"));
    let (first, second) = (first.expect("first"), second.expect("second"));
    assert!(matches!(
        first.transition,
        SessionTransition::PolicyReset(_)
    ));
    assert!(matches!(
        second.transition,
        SessionTransition::PolicyReset(_)
    ));
    assert_eq!(first.session.id, before.session.id);
    assert_eq!(second.session.id, before.session.id);

    let call = |admission: SessionAdmission| async move {
        admission.browser.expect("lease").tool_overrides()["browser_snapshot"]
            .execute(serde_json::json!({}))
            .await
            .expect_err("unavailable backend errors")
            .to_string()
    };
    assert!(call(before).await.contains("browser was closed"));
    let competing = [call(first).await, call(second).await];
    assert_eq!(
        competing
            .iter()
            .filter(|e| e.contains("browser was closed"))
            .count(),
        1
    );
    assert_eq!(
        competing
            .iter()
            .filter(|e| e.contains("fixture browser"))
            .count(),
        1
    );
    assert!(call(other).await.contains("fixture browser"));
    browsers.close_all().await;
    queue.drain().await.expect("drain queue");
}

#[tokio::test]
async fn session_edges_handle_missing_entries_and_blank_queries() {
    let mut ctx = SessionContext::new(&Session::new(
        "test",
        "c",
        "u",
        SessionType::Dm,
        SessionResetPolicy::default(),
    ));
    ctx.set_metadata("env", "test");
    assert!(ctx.build_session_context_prompt().contains("- env: test"));

    let (manager, browsers, queue) = idle_manager_with_browsers();
    let retirer = queue.retirer();
    assert!(
        !manager
            .replace_messages_and_title("missing", vec![], None)
            .await
    );
    assert!(!manager
        .switch_session_for_command("missing", None, vec![], None, None)
        .await
        .expect("sw"));
    assert!(manager
        .search_user_sessions("u1", "   ", 5)
        .await
        .is_empty());
    assert!(manager.search_user_sessions("u1", "q", 0).await.is_empty());
    assert!(!is_slack_shared_channel("slack", "   "));

    let created = manager
        .admit_session("telegram", "slot-chat", "user1", Some(&retirer))
        .await
        .expect("adm");
    let key = manager.compose_session_key("telegram", "slot-chat", "user1");
    assert!(!manager
        .switch_session_for_command(&key, None, vec![], None, None)
        .await
        .expect("sw"));
    assert!(manager
        .expire_idle_session_with_browser("missing", &created.generation, &retirer)
        .await
        .expect("exp")
        .is_none());
    assert!(manager
        .expire_idle_session_with_browser(&key, &SessionGeneration::default(), &retirer)
        .await
        .expect("exp")
        .is_none());
    browsers.close_all().await;
}

#[tokio::test]
async fn browser_slot_wait_paths_cover_admit_expire_and_command_reset() {
    let (manager, browsers, queue) = idle_manager_with_browsers();
    let retirer = queue.retirer();
    let _created = manager
        .admit_session("telegram", "slot-chat", "user1", Some(&retirer))
        .await
        .expect("admit slot-chat");
    let key = manager.compose_session_key("telegram", "slot-chat", "user1");

    let reset = run_after_slot_release(
        &retirer,
        &key,
        manager.admit_session("telegram", "slot-chat", "user1", Some(&retirer)),
    )
    .await
    .expect("reset after slot release");
    assert!(matches!(
        reset.transition,
        SessionTransition::PolicyReset(_)
    ));

    let expired = run_after_slot_release(
        &retirer,
        &key,
        manager.expire_idle_session_with_browser(&key, &reset.generation, &retirer),
    )
    .await
    .expect("expire result");
    assert!(expired.is_some());

    let new_key = manager.compose_session_key("telegram", "brand-new", "user1");
    let reset_cmd = run_after_slot_release(
        &retirer,
        &new_key,
        manager.reset_session_for_command("telegram", "brand-new", "user1", Some(&retirer)),
    )
    .await
    .expect("brand-new reset");
    assert!(reset_cmd.old_session.is_none());
    browsers.close_all().await;
}
