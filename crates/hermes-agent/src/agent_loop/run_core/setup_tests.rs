// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[test]
fn legacy_inline_prompt_is_checked_before_the_first_model_request() {
    let home = tempfile::tempdir().unwrap();
    let config = AgentConfig {
        model: "gpt-4o".into(),
        personality: Some("Be concise\n\n## Personal Context\nCall me Captain.".into()),
        hermes_home: Some(home.path().to_string_lossy().into_owned()),
        skip_memory: true,
        skip_context_files: true,
        ..Default::default()
    };
    let mut agent = AgentLoop::new(
        config,
        Arc::new(ToolRegistry::new()),
        Arc::new(crate::provider::GenericProvider::new(
            "http://127.0.0.1:1",
            "unused",
            "gpt-4o",
        )),
    );
    let prompt = agent.build_system_prompt("", &[], &agent.config.model);
    let (body, stamp) = prompt.rsplit_once("\n\nConversation started: ").unwrap();
    let (_, meta) = stamp.split_once('\n').unwrap();
    let original =
        format!("{body}\n\nConversation started: Thursday, December 31, 2026 11:59 PM\n{meta}");
    assert!(original.contains("Call me Captain."));
    agent.config.legacy_inline_prompt = Some(original.clone());

    let mut ctx = ContextManager::default_budget();
    assert!(!agent.install_system_prompt_and_start_hooks(&mut ctx, "", &[]));
    assert_eq!(ctx.get_messages()[0].content.as_ref(), Some(&original));

    agent.config.personality = Some("Be concise".into());
    let mut ctx = ContextManager::default_budget();
    assert!(agent.install_system_prompt_and_start_hooks(&mut ctx, "", &[]));
    let revised = ctx.get_messages()[0].content.as_deref().unwrap();
    assert!(revised.contains("Personality: Be concise"));
    assert!(!revised.contains("Call me Captain."));
}
