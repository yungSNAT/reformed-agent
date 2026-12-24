use super::*;

fn prompt(
    id: &str,
    ch: &str,
    msg: &str,
    offered: &[DiscordApprovalAction],
    exp: Instant,
) -> DiscordOfferedApprovalPrompt {
    DiscordOfferedApprovalPrompt {
        approval_id: id.to_string(),
        request_id: format!("req-{id}"),
        session_key: "sess-1".to_string(),
        channel_id: ch.to_string(),
        message_id: msg.to_string(),
        guild_id: Some("guild-1".to_string()),
        bot_author_id: Some("bot-self".to_string()),
        authorized_actor_id: None,
        offered_choices: offered.iter().copied().collect(),
        expires_at: exp,
    }
}

fn click(id: &str, ch: &str, msg: &str, user: &str, cid: &str) -> InteractionData {
    component_interaction(id, "app-1", ch, msg, user, cid)
}

fn verify(
    store: &mut DiscordApprovalPromptStore,
    now: Instant,
    ev: &InteractionData,
    policy: &DiscordInteractionAuthPolicy,
) -> Result<Option<DiscordVerifiedApprovalCallback>, DiscordApprovalCallbackRejection> {
    store.verify_and_consume(now, ev, Some("app-1"), policy, None)
}

#[test]
fn parse_interaction_create_extracts_guild_and_dm_component_fields() {
    let guild = json!({
        "id": "int-1", "application_id": "app-1", "type": 3, "token": "tok-1",
        "channel_id": "thread-42", "guild_id": "guild-9",
        "member": { "user": { "id": "user-7", "bot": false }, "roles": ["role-ops", " ", "role-dev"] },
        "message": { "id": "msg-55", "channel_id": "thread-42", "author": { "id": "bot-self" } },
        "data": { "custom_id": "approval:id99:allow_once", "component_type": 2 }
    });
    let parsed = DiscordAdapter::parse_interaction_create(&guild).expect("component event");
    assert_eq!(parsed.user_id.as_deref(), Some("user-7"));
    assert!(!parsed.user_is_bot);
    assert_eq!(parsed.member_role_ids, vec!["role-ops", "role-dev"]);
    assert_eq!(
        parsed.custom_id.as_deref(),
        Some("approval:id99:allow_once")
    );
    assert_eq!(parsed.component_type, Some(2));
    assert_eq!(parsed.message_id.as_deref(), Some("msg-55"));
    assert_eq!(parsed.message_channel_id.as_deref(), Some("thread-42"));
    assert_eq!(parsed.message_author_id.as_deref(), Some("bot-self"));

    let dm = json!({
        "id": "int-2", "application_id": "app-1", "type": 3, "token": "tok-2",
        "user": { "id": "bot-other", "bot": true },
        "data": { "custom_id": "approval:id99:deny", "component_type": 2 }
    });
    let parsed_dm = DiscordAdapter::parse_interaction_create(&dm).expect("dm event");
    assert!(parsed_dm.user_is_bot);
    assert!(parsed_dm.member_role_ids.is_empty());
    assert!(parsed_dm.message_id.is_none());
}

#[test]
fn prompt_store_ignores_non_approval_and_rejects_malformed_callbacks() {
    let now = Instant::now();
    let mut store = DiscordApprovalPromptStore::default();
    assert!(store.is_empty());
    let p = prompt(
        "p1",
        "t-1",
        "m-1",
        &[DiscordApprovalAction::Deny],
        now + Duration::from_secs(60),
    );
    store.record(p, now);
    let policy = policy_with_users(&["op-1"]);

    let mut other = click("i0", "t-1", "m-1", "op-1", "other:1");
    assert_eq!(verify(&mut store, now, &other, &policy), Ok(None));
    other.custom_id = None;
    assert_eq!(verify(&mut store, now, &other, &policy), Ok(None));

    let mut bad_type = click("i1", "t-1", "m-1", "op-1", "approval:p1:deny");
    bad_type.interaction_type = 2;
    let mut bad_comp = click("i2", "t-1", "m-1", "op-1", "approval:p1:deny");
    bad_comp.component_type = Some(3);
    let bad_app =
        component_interaction("i3", "app-other", "t-1", "m-1", "op-1", "approval:p1:deny");
    for ev in [bad_type, bad_comp, bad_app] {
        assert_eq!(
            verify(&mut store, now, &ev, &policy),
            Err(DiscordApprovalCallbackRejection::InvalidCallback)
        );
    }
    assert_eq!(store.len(), 1);
}

#[test]
fn prompt_store_rejects_unauthorized_actors_and_forged_dm_roles() {
    let now = Instant::now();
    let mut store = DiscordApprovalPromptStore::new();
    let mut p = prompt(
        "p1",
        "dm-1",
        "m-1",
        &[DiscordApprovalAction::Deny],
        now + Duration::from_secs(60),
    );
    p.guild_id = None;
    p.authorized_actor_id = Some("   ".into());
    store.record(p.clone(), now);
    let mut event = click("i0", "dm-1", "m-1", "op-2", "approval:p1:deny");
    event.guild_id = None;
    assert_eq!(
        verify(&mut store, now, &event, &policy_with_users(&["op-2"])),
        Err(DiscordApprovalCallbackRejection::Unauthorized)
    );
    p.authorized_actor_id = Some("op-1".into());
    store.record(p, now);

    let policy = policy_with_users(&["op-1", "op-2"]);
    let mut bot = click("i1", "dm-1", "m-1", "op-1", "approval:p1:deny");
    bot.user_is_bot = true;
    let mut anon = click("i2", "dm-1", "m-1", "", "approval:p1:deny");
    anon.user_id = None;
    let intruder = click("i3", "dm-1", "m-1", "intruder", "approval:p1:deny");
    let mut wrong_pin = click("i4", "dm-1", "m-1", "op-2", "approval:p1:deny");
    wrong_pin.guild_id = None;
    for ev in [bot, anon, intruder, wrong_pin] {
        assert_eq!(
            verify(&mut store, now, &ev, &policy),
            Err(DiscordApprovalCallbackRejection::Unauthorized)
        );
    }

    let role_policy = policy_with_roles(&["admin-role"]);
    let mut forged_dm = click("i5", "dm-1", "m-1", "stranger", "approval:p1:deny");
    forged_dm.guild_id = None;
    forged_dm.member_role_ids = vec!["admin-role".into()];
    assert_eq!(
        verify(&mut store, now, &forged_dm, &role_policy),
        Err(DiscordApprovalCallbackRejection::Unauthorized)
    );
    assert_eq!(store.len(), 1);
}

#[test]
fn prompt_store_allows_guild_role_and_approved_pairing_actors() {
    let now = Instant::now();
    let ttl = now + Duration::from_secs(60);
    let mut store = DiscordApprovalPromptStore::new();
    let choices = [
        DiscordApprovalAction::AllowOnce,
        DiscordApprovalAction::Deny,
    ];
    store.record(prompt("p1", "t-1", "m-1", &choices, ttl), now);
    store.record(
        prompt("p2", "t-2", "m-2", &[DiscordApprovalAction::Deny], ttl),
        now,
    );

    let role_policy = policy_with_roles(&["role-ops"]);
    let mut role_ev = click("i1", "t-1", "m-1", "u-role", "approval:p1:allow_once");
    role_ev.member_role_ids = vec!["role-ops".into()];
    let verified = verify(&mut store, now, &role_ev, &role_policy)
        .expect("role ok")
        .expect("verified");
    assert_eq!(verified.choice, ApprovalChoice::Once);

    let pairing = PairingManager::new();
    pairing.approve("paired-user");
    let pair_ev = click("i2", "t-2", "m-2", "paired-user", "approval:p2:deny");
    let user_policy = policy_with_users(&["op-1"]);
    let paired = store
        .verify_and_consume(now, &pair_ev, Some("app-1"), &user_policy, Some(&pairing))
        .expect("pair ok")
        .expect("verified");
    assert_eq!(paired.choice, ApprovalChoice::Deny);
}

#[test]
fn prompt_store_enforces_message_bindings() {
    let now = Instant::now();
    let mut store = DiscordApprovalPromptStore::new();
    let policy = policy_with_users(&["op-1"]);
    let p = prompt(
        "p1",
        "t-1",
        "m-1",
        &[DiscordApprovalAction::Deny],
        now + Duration::from_secs(60),
    );
    store.record(p, now);

    let mut no_msg = click("i1", "t-1", "m-1", "op-1", "approval:p1:deny");
    no_msg.message_id = None;
    let wrong_msg = click("i2", "t-1", "m-999", "op-1", "approval:p1:deny");
    let mut wrong_author = click("i3", "t-1", "m-1", "op-1", "approval:p1:deny");
    wrong_author.message_author_id = Some("spoof-bot".into());

    for bad in [no_msg, wrong_msg, wrong_author] {
        assert_eq!(
            verify(&mut store, now, &bad, &policy),
            Err(DiscordApprovalCallbackRejection::MessageMismatch)
        );
    }
    assert_eq!(store.len(), 1);
}

#[test]
fn prompt_store_enforces_channel_thread_and_guild_bindings() {
    let now = Instant::now();
    let mut store = DiscordApprovalPromptStore::new();
    let policy = policy_with_users(&["op-1"]);
    let p = prompt(
        "p1",
        "t-1",
        "m-1",
        &[DiscordApprovalAction::Deny],
        now + Duration::from_secs(60),
    );
    store.record(p, now);

    let mut no_ch = click("i4", "t-1", "m-1", "op-1", "approval:p1:deny");
    no_ch.channel_id = None;
    let wrong_ch = click("i5", "parent-1", "m-1", "op-1", "approval:p1:deny");
    let mut wrong_msg_ch = click("i6", "t-1", "m-1", "op-1", "approval:p1:deny");
    wrong_msg_ch.message_channel_id = Some("other-thread".into());
    let mut wrong_guild = click("i7", "t-1", "m-1", "op-1", "approval:p1:deny");
    wrong_guild.guild_id = Some("guild-other".into());
    let mut missing_guild = click("i8", "t-1", "m-1", "op-1", "approval:p1:deny");
    missing_guild.guild_id = None;

    for bad in [no_ch, wrong_ch, wrong_msg_ch, wrong_guild, missing_guild] {
        assert_eq!(
            verify(&mut store, now, &bad, &policy),
            Err(DiscordApprovalCallbackRejection::ChannelMismatch)
        );
    }
    assert_eq!(store.len(), 1);
}

#[test]
fn prompt_store_blocks_forged_guild_on_dm_prompt_and_wildcard_policies() {
    let now = Instant::now();
    let ttl = now + Duration::from_secs(60);
    let mut store = DiscordApprovalPromptStore::new();
    let mut dm_prompt = prompt("dm1", "dm-1", "m-1", &[DiscordApprovalAction::Deny], ttl);
    dm_prompt.guild_id = None;
    store.record(dm_prompt, now);

    let role_policy = policy_with_roles(&["role-ops"]);
    let mut forged_guild = click("i1", "dm-1", "m-1", "attacker", "approval:dm1:deny");
    forged_guild.guild_id = Some("attacker-guild".into());
    forged_guild.member_role_ids = vec!["role-ops".into()];
    assert_eq!(
        verify(&mut store, now, &forged_guild, &role_policy),
        Err(DiscordApprovalCallbackRejection::ChannelMismatch)
    );

    let wildcard_users = policy_with_users(&["*"]);
    let wildcard_roles = policy_with_roles(&["*"]);
    let mut dm_click = click("i2", "dm-1", "m-1", "stranger", "approval:dm1:deny");
    dm_click.guild_id = None;
    assert_eq!(
        verify(&mut store, now, &dm_click, &wildcard_users),
        Err(DiscordApprovalCallbackRejection::Unauthorized)
    );
    let mut guild_wild = click("i3", "dm-1", "m-1", "stranger", "approval:dm1:deny");
    guild_wild.member_role_ids = vec!["any-role".into()];
    assert_eq!(
        verify(&mut store, now, &guild_wild, &wildcard_roles),
        Err(DiscordApprovalCallbackRejection::Unauthorized)
    );
    assert_eq!(store.len(), 1);

    let open = DiscordInteractionAuthPolicy::default();
    assert!(verify(&mut store, now, &dm_click, &open)
        .expect("open dm ok")
        .is_some());
    assert!(store.is_empty());
}

#[test]
fn prompt_store_enforces_offered_choices_and_replay_rejection() {
    let now = Instant::now();
    let ttl = now + Duration::from_secs(60);
    let mut store = DiscordApprovalPromptStore::with_limits(2, 1);
    let policy = policy_with_users(&["op-1"]);
    store.record(
        prompt("old", "ch-0", "m-0", &[DiscordApprovalAction::Deny], ttl),
        now,
    );
    store.record(
        prompt("p1", "t-1", "m-1", &[DiscordApprovalAction::Deny], ttl),
        now,
    );
    let both = [
        DiscordApprovalAction::AllowOnce,
        DiscordApprovalAction::Deny,
    ];
    store.record(prompt("p2", "t-2", "m-2", &both, ttl), now);
    assert_eq!(store.len(), 2);

    let evicted = click("i0", "ch-0", "m-0", "op-1", "approval:old:deny");
    assert_eq!(
        verify(&mut store, now, &evicted, &policy),
        Err(DiscordApprovalCallbackRejection::UnknownPrompt)
    );
    let forged = click("i1", "t-1", "m-1", "op-1", "approval:p1:allow_once");
    assert_eq!(
        verify(&mut store, now, &forged, &policy),
        Err(DiscordApprovalCallbackRejection::ChoiceNotOffered)
    );

    let deny_p1 = click("i2", "t-1", "m-1", "op-1", "approval:p1:deny");
    assert!(verify(&mut store, now, &deny_p1, &policy)
        .expect("ok")
        .is_some());
    assert_eq!(
        verify(&mut store, now, &deny_p1, &policy),
        Err(DiscordApprovalCallbackRejection::Replayed)
    );
    let allow_p2 = click("i3", "t-2", "m-2", "op-1", "approval:p2:allow_once");
    assert!(verify(&mut store, now, &allow_p2, &policy)
        .expect("ok")
        .is_some());
    assert!(store.is_empty());
}

#[test]
fn prompt_store_evicts_expired_prompt_and_exposes_all_rejection_messages() {
    let now = Instant::now();
    let mut store = DiscordApprovalPromptStore::new();
    let policy = policy_with_users(&["op-1"]);
    let exp = prompt(
        "exp",
        "t-3",
        "m-3",
        &[DiscordApprovalAction::Deny],
        now + Duration::from_secs(10),
    );
    store.record(exp, now);
    let exp_click = click("i4", "t-3", "m-3", "op-1", "approval:exp:deny");
    assert_eq!(
        verify(
            &mut store,
            now + Duration::from_secs(10),
            &exp_click,
            &policy
        ),
        Err(DiscordApprovalCallbackRejection::Expired)
    );
    assert!(store.is_empty());

    for rejection in [
        DiscordApprovalCallbackRejection::InvalidCallback,
        DiscordApprovalCallbackRejection::Unauthorized,
        DiscordApprovalCallbackRejection::UnknownPrompt,
        DiscordApprovalCallbackRejection::Replayed,
        DiscordApprovalCallbackRejection::Expired,
        DiscordApprovalCallbackRejection::ChannelMismatch,
        DiscordApprovalCallbackRejection::MessageMismatch,
        DiscordApprovalCallbackRejection::ChoiceNotOffered,
    ] {
        assert!(!rejection.ephemeral_message().is_empty());
    }
}

#[test]
fn prompt_store_skips_expired_or_resolved_and_dedups_updates() {
    let now = Instant::now();
    let ttl = now + Duration::from_secs(10);
    let mut store = DiscordApprovalPromptStore::with_limits(2, 2);
    let policy = policy_with_users(&["op-1"]);
    store.record(
        prompt("past", "t-0", "m-0", &[DiscordApprovalAction::Deny], now),
        now,
    );
    assert!(store.is_empty());
    store.record(
        prompt("p1", "t-1", "m-1", &[DiscordApprovalAction::Deny], ttl),
        now,
    );
    store.record(
        prompt("p2", "t-2", "m-2", &[DiscordApprovalAction::Deny], ttl),
        now,
    );
    store.record(
        prompt("p1", "t-1", "m-1", &[DiscordApprovalAction::Deny], ttl),
        now,
    );
    assert_eq!(store.len(), 2);

    let ev_p1 = click("i1", "t-1", "m-1", "op-1", "approval:p1:deny");
    assert!(verify(&mut store, now, &ev_p1, &policy)
        .expect("ok")
        .is_some());
    store.record(
        prompt("p1", "t-1", "m-1", &[DiscordApprovalAction::Deny], ttl),
        now,
    );
    assert_eq!(store.len(), 1);
    assert!(DiscordAdapter::parse_interaction_create(&json!({
        "id": "i5", "application_id": "a1", "type": 300, "token": "t1"
    }))
    .is_none());
}

#[test]
fn prompt_store_checks_blank_ids_and_binding_before_expiry() {
    let now = Instant::now();
    let ttl = now + Duration::from_secs(10);
    let mut store = DiscordApprovalPromptStore::new();
    let policy = policy_with_users(&["op-1"]);
    store.record(
        prompt("p2", "t-2", "m-2", &[DiscordApprovalAction::Deny], ttl),
        now,
    );

    let valid_p2 = click("i3", "t-2", "m-2", "op-1", "approval:p2:deny");
    assert_eq!(
        store.verify_and_consume(now, &valid_p2, Some("   "), &policy, None),
        Err(DiscordApprovalCallbackRejection::InvalidCallback)
    );
    let wrong_ch = click("i2", "wrong", "m-2", "op-1", "approval:p2:deny");
    assert_eq!(
        verify(&mut store, ttl, &wrong_ch, &policy),
        Err(DiscordApprovalCallbackRejection::ChannelMismatch)
    );
    let mut blank_msg_ch = valid_p2.clone();
    blank_msg_ch.message_channel_id = Some("   ".into());
    assert_eq!(
        verify(&mut store, now, &blank_msg_ch, &policy),
        Err(DiscordApprovalCallbackRejection::ChannelMismatch)
    );
    assert_eq!(store.len(), 1);
    assert_eq!(
        verify(&mut store, ttl, &valid_p2, &policy),
        Err(DiscordApprovalCallbackRejection::Expired)
    );
    let mut blank_bot = prompt("p3", "t-3", "m-3", &[DiscordApprovalAction::Deny], ttl);
    blank_bot.bot_author_id = Some("  ".into());
    store.record(blank_bot, now);
    let ev_p3 = click("i4", "t-3", "m-3", "op-1", "approval:p3:deny");
    assert_eq!(
        verify(&mut store, now, &ev_p3, &policy),
        Err(DiscordApprovalCallbackRejection::MessageMismatch)
    );
    let mut blank_guild = prompt("p4", "t-4", "m-4", &[DiscordApprovalAction::Deny], ttl);
    blank_guild.guild_id = Some("  ".into());
    store.record(blank_guild, now);
    let mut dm_ev = click("i6", "t-4", "m-4", "op-1", "approval:p4:deny");
    dm_ev.guild_id = None;
    assert_eq!(
        verify(&mut store, now, &dm_ev, &policy),
        Err(DiscordApprovalCallbackRejection::ChannelMismatch)
    );
}
