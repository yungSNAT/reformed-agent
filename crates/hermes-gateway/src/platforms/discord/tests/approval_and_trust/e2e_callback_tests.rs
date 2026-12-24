use std::sync::mpsc;
use std::thread::JoinHandle;

use hermes_tools::approval::{self, CommandGuardContext, CommandGuardResult, TirithResult};

use super::*;

fn spawn_blocking_approval(
    session: &'static str,
    command: &'static str,
) -> (JoinHandle<CommandGuardResult>, GatewayApprovalRequest) {
    approval::clear_session(session);
    let (tx, rx) = mpsc::channel();
    approval::register_gateway_notify(session, move |req| {
        tx.send(req).expect("approval request should notify");
    });
    let guard = std::thread::spawn(move || {
        approval::check_all_command_guards_with_context(
            command,
            "local",
            CommandGuardContext {
                gateway: true,
                ask: true,
                session_key: Some(session.to_string()),
                gateway_approval_timeout: Duration::from_secs(10),
                tirith_result: Ok(Some(TirithResult::allow())),
                ..CommandGuardContext::default()
            },
            None,
        )
        .expect("command guard should complete")
    });
    let pending = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("pending approval should arrive");
    (guard, pending)
}

async fn mount_card_and_ephemeral_mocks(server: &MockServer, channel_id: &str, card_id: &str) {
    let body = json!({
        "id": card_id,
        "channel_id": channel_id,
        "author": { "id": "bot-self", "bot": true }
    });
    Mock::given(method("POST"))
        .and(path(format!("/channels/{channel_id}/messages")))
        .and(header("Authorization", "Bot test-token"))
        .and(body_partial_json(json!({
            "allowed_mentions": { "parse": [], "replied_user": false }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::path_regex(
            r"^/interactions/.+/callback$",
        ))
        .and(body_partial_json(json!({"type": 4, "data": {"flags": 64}})))
        .respond_with(ResponseTemplate::new(204))
        .mount(server)
        .await;
}

fn click(id: &str, ch: &str, msg: &str, user: &str, cid: &str) -> InteractionData {
    component_interaction(id, "app-1", ch, msg, user, cid)
}

async fn assert_rejected(
    adapter: &DiscordAdapter,
    ev: &InteractionData,
    policy: &DiscordInteractionAuthPolicy,
    expected: DiscordApprovalCallbackRejection,
) {
    let out = adapter
        .handle_approval_callback(ev, policy, None)
        .await
        .expect("callback handled");
    assert_eq!(out, DiscordApprovalCallbackOutcome::Rejected(expected));
}

async fn assert_verbatim_misuse_rejected(
    adapter: &DiscordAdapter,
    approval_id: &str,
    policy: &DiscordInteractionAuthPolicy,
) {
    let once = DiscordApprovalAction::AllowOnce.custom_id(approval_id);
    let always = DiscordApprovalAction::AllowAlways.custom_id(approval_id);
    assert_rejected(
        adapter,
        &click("i1", "t-77", "c-77", "mallory", &once),
        policy,
        DiscordApprovalCallbackRejection::Unauthorized,
    )
    .await;
    assert_rejected(
        adapter,
        &click("i2", "parent-1", "c-77", "op-1", &once),
        policy,
        DiscordApprovalCallbackRejection::ChannelMismatch,
    )
    .await;
    assert_rejected(
        adapter,
        &click("i3", "t-77", "c-77", "op-1", &always),
        policy,
        DiscordApprovalCallbackRejection::ChoiceNotOffered,
    )
    .await;
}

async fn assert_resolved_count(
    adapter: &DiscordAdapter,
    ev: &InteractionData,
    policy: &DiscordInteractionAuthPolicy,
    expected: usize,
) {
    let out = adapter
        .handle_approval_callback(ev, policy, None)
        .await
        .expect("resolved");
    assert!(matches!(
        out,
        DiscordApprovalCallbackOutcome::Resolved { resolved_count, .. }
            if resolved_count == expected
    ));
}

fn guild_card_options(allow_always: bool) -> DiscordApprovalCardOptions {
    DiscordApprovalCardOptions {
        allow_always,
        guild_id: Some("guild-1".to_string()),
        ..DiscordApprovalCardOptions::default()
    }
}

#[tokio::test]
async fn thread_bound_verbatim_approval_rejects_misuse_then_resolves_once() {
    let server = MockServer::start().await;
    mount_card_and_ephemeral_mocks(&server, "t-77", "c-77").await;
    let adapter = loopback_adapter(&server, Some("app-1"));
    let session = "discord-approval-e2e-verbatim";
    let (guard, pending) = spawn_blocking_approval(session, "rm -rf /tmp/discord-approval-e2e");
    let meta =
        DiscordSendMetadata::with_thread_and_reply("t-77", "m-0").with_non_conversational(true);
    let sent = adapter
        .send_approval_request("parent-1", &pending, Some(&meta), guild_card_options(false))
        .await
        .expect("send");
    assert_eq!(sent.mode, DiscordApprovalCardMode::Verbatim);
    assert!(adapter.non_conversational_message_contains("c-77"));
    assert_eq!(adapter.pending_approval_prompt_count().expect("count"), 1);

    let policy = policy_with_users(&["op-1"]);
    assert_verbatim_misuse_rejected(&adapter, &sent.approval_id, &policy).await;
    assert!(approval::has_blocking_approval(session));

    let once = DiscordApprovalAction::AllowOnce.custom_id(&sent.approval_id);
    let valid = click("i4", "t-77", "c-77", "op-1", &once);
    assert_resolved_count(&adapter, &valid, &policy, 1).await;
    assert_rejected(
        &adapter,
        &valid,
        &policy,
        DiscordApprovalCallbackRejection::Replayed,
    )
    .await;

    let result = guard.join().expect("guard joins");
    assert!(result.approved && result.user_approved);
    approval::unregister_gateway_notify(session);
    approval::clear_session(session);
}

#[tokio::test]
async fn deny_only_card_rejects_forged_approve_and_resolves_deny() {
    let server = MockServer::start().await;
    mount_card_and_ephemeral_mocks(&server, "ch-9", "c-9").await;
    let adapter = loopback_adapter(&server, Some("app-1"));
    let session = "discord-approval-e2e-deny";
    let (guard, pending) =
        spawn_blocking_approval(session, "rm -rf /tmp/discord-deny && echo ```breakout```");
    let sent = adapter
        .send_approval_request("ch-9", &pending, None, guild_card_options(true))
        .await
        .expect("send");
    assert_eq!(
        sent.mode,
        DiscordApprovalCardMode::DenyOnly(DiscordApprovalDenyOnlyReason::UnsafeFormatting)
    );

    let policy = policy_with_users(&["op-1"]);
    let once = DiscordApprovalAction::AllowOnce.custom_id(&sent.approval_id);
    let deny = DiscordApprovalAction::Deny.custom_id(&sent.approval_id);
    assert_rejected(
        &adapter,
        &click("i1", "ch-9", "c-9", "op-1", &once),
        &policy,
        DiscordApprovalCallbackRejection::ChoiceNotOffered,
    )
    .await;

    let out = adapter
        .handle_approval_callback(&click("i2", "ch-9", "c-9", "op-1", &deny), &policy, None)
        .await
        .expect("deny");
    assert!(matches!(
        out,
        DiscordApprovalCallbackOutcome::Resolved {
            resolved_count: 1,
            ..
        }
    ));
    assert!(!guard.join().expect("guard joins").approved);
    approval::unregister_gateway_notify(session);
    approval::clear_session(session);
}

#[tokio::test]
async fn callback_handles_already_settled_queue_entry() {
    let server = MockServer::start().await;
    mount_card_and_ephemeral_mocks(&server, "ch-9", "c-9").await;
    let adapter = loopback_adapter(&server, Some("app-1"));
    let policy = policy_with_users(&["op-1"]);
    let req = approval_request("settled-1", "no-queue", "echo ok", "desc", false);

    let sent = adapter
        .send_approval_request("ch-9", &req, None, guild_card_options(true))
        .await
        .expect("sent settled");
    let ev = click(
        "i1",
        "ch-9",
        "c-9",
        "op-1",
        &DiscordApprovalAction::AllowOnce.custom_id(&sent.approval_id),
    );
    assert_resolved_count(&adapter, &ev, &policy, 0).await;
    let other = click("i5", "ch-9", "c-9", "op-1", "model:pick");
    assert_eq!(
        adapter
            .handle_approval_callback(&other, &policy, None)
            .await
            .expect("ignored"),
        DiscordApprovalCallbackOutcome::Ignored
    );
}

#[tokio::test]
async fn callback_rejects_expired_prompt_with_ephemeral_notice() {
    let server = MockServer::start().await;
    mount_card_and_ephemeral_mocks(&server, "ch-9", "c-9").await;
    let adapter = loopback_adapter(&server, Some("app-1"));
    let policy = policy_with_users(&["op-1"]);
    let req = approval_request("exp-1", "no-queue", "echo ok", "desc", false);

    let sent = adapter
        .send_approval_request("ch-9", &req, None, guild_card_options(true))
        .await
        .expect("sent exp");
    let ev = click(
        "i2",
        "ch-9",
        "c-9",
        "op-1",
        &DiscordApprovalAction::Deny.custom_id(&sent.approval_id),
    );
    let expired = adapter
        .handle_approval_callback_at(
            &ev,
            &policy,
            None,
            Instant::now() + Duration::from_secs(600),
        )
        .await
        .expect("expired");
    assert_eq!(
        expired,
        DiscordApprovalCallbackOutcome::Rejected(DiscordApprovalCallbackRejection::Expired)
    );
}

#[tokio::test]
async fn approval_rest_validation_errors_fail_closed() {
    let server = MockServer::start().await;
    for (route, status, body) in [
        (
            "/channels/empty-id/messages",
            200,
            json!({"id": " ", "channel_id": "empty-id"}),
        ),
        (
            "/channels/wrong-ch/messages",
            200,
            json!({"id": "m1", "channel_id": "other-ch", "author": {"id": "bot-self"}}),
        ),
        (
            "/channels/no-ch/messages",
            200,
            json!({"id": "m1", "channel_id": "", "author": {"id": "bot-self"}}),
        ),
        (
            "/channels/no-author/messages",
            200,
            json!({"id": "m1", "channel_id": "no-author"}),
        ),
        ("/channels/fail-api/messages", 500, json!("upstream error")),
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
    }
    let adapter = loopback_adapter(&server, Some("app-1"));
    let req = approval_request("r1", "s1", "echo hi", "desc", false);
    let bad_channels = "  |../bad|ch/1|ch?x=1|empty-id|wrong-ch|no-ch|no-author|fail-api";
    for ch in bad_channels.split('|') {
        assert!(adapter
            .send_approval_request(ch, &req, None, DiscordApprovalCardOptions::default())
            .await
            .is_err());
    }
}

#[tokio::test]
async fn interaction_callback_rest_and_path_errors_fail_closed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/interactions/i-err/tok-err/callback"))
        .respond_with(ResponseTemplate::new(503).set_body_string("callback error"))
        .mount(&server)
        .await;
    let adapter = loopback_adapter(&server, Some("app-1"));
    for (id, tok) in [
        ("i-err", "tok-err"),
        ("../bad", "tok"),
        ("i1", "tok/evil"),
        ("i1", "."),
        ("i1", ".."),
    ] {
        assert!(adapter
            .respond_to_interaction_ephemeral(id, tok, "denied")
            .await
            .is_err());
    }
}

#[tokio::test]
async fn zero_and_overflowing_prompt_ttl_fail_before_posting() {
    let server = MockServer::start().await;
    let adapter = loopback_adapter(&server, Some("app-1"));
    let req = approval_request("r1", "s1", "echo hi", "desc", false);

    let blank_actor = DiscordApprovalCardOptions {
        authorized_actor_id: Some("   ".into()),
        ..DiscordApprovalCardOptions::default()
    };
    let blank_guild = DiscordApprovalCardOptions {
        guild_id: Some("   ".into()),
        ..DiscordApprovalCardOptions::default()
    };
    for opts in [blank_actor, blank_guild] {
        assert!(adapter
            .send_approval_request("ch-1", &req, None, opts)
            .await
            .is_err());
    }
    for bad_req in [
        approval_request("  ", "s1", "echo hi", "desc", false),
        approval_request("r1", "  ", "echo hi", "desc", false),
    ] {
        assert!(adapter
            .send_approval_request(
                "ch-1",
                &bad_req,
                None,
                DiscordApprovalCardOptions::default()
            )
            .await
            .is_err());
    }
    for bad_ttl in [Duration::ZERO, Duration::MAX] {
        let opts = DiscordApprovalCardOptions {
            prompt_ttl: bad_ttl,
            ..DiscordApprovalCardOptions::default()
        };
        assert!(adapter
            .send_approval_request("ch-1", &req, None, opts)
            .await
            .is_err());
    }
    assert!(server
        .received_requests()
        .await
        .expect("requests")
        .is_empty());
}

#[tokio::test]
async fn approval_transport_and_poisoned_store_errors_fail_closed() {
    let mut bad_cfg = test_config();
    bad_cfg.api_base_url = Some("invalid-base-url".into());
    let bad = DiscordAdapter::new(bad_cfg).expect("adapter");
    let req = approval_request("r1", "s1", "echo hi", "desc", false);
    let send_err = bad
        .send_approval_request("ch-1", &req, None, DiscordApprovalCardOptions::default())
        .await
        .expect_err("bad url send");
    assert!(!send_err.to_string().contains("invalid-base-url"));
    let cb_err = bad
        .respond_to_interaction_ephemeral("i1", "secret-tok", "hi")
        .await
        .expect_err("bad url callback");
    assert!(!cb_err.to_string().contains("secret-tok"));

    let server = MockServer::start().await;
    mount_card_and_ephemeral_mocks(&server, "ok-ch", "m9").await;
    let adapter = loopback_adapter(&server, Some("app-1"));
    std::thread::scope(|scope| {
        let _ = scope
            .spawn(|| {
                let _guard = adapter.approval_prompts.lock();
                panic!("intentional poison");
            })
            .join();
    });

    assert!(adapter.pending_approval_prompt_count().is_err());
    assert!(adapter
        .send_approval_request("ok-ch", &req, None, DiscordApprovalCardOptions::default())
        .await
        .is_err());
    assert!(server
        .received_requests()
        .await
        .expect("requests")
        .is_empty());
    let ev = click("i1", "ok-ch", "m9", "op-1", "approval:id1:deny");
    assert!(adapter
        .handle_approval_callback(&ev, &DiscordInteractionAuthPolicy::default(), None)
        .await
        .is_err());
}
