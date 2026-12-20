// Rapid-refill guard wired into automatic compaction (upstream PR #173036).

type RefillStatusRows = Arc<std::sync::Mutex<Vec<(String, String)>>>;

fn refill_agent() -> (AgentLoop, RefillStatusRows) {
    let rows: RefillStatusRows = Arc::default();
    let sink = rows.clone();
    let callbacks = AgentCallbacks {
        status_callback: Some(Arc::new(move |kind, msg| {
            sink.lock()
                .expect("status rows")
                .push((kind.to_string(), msg.to_string()));
        })),
        ..Default::default()
    };
    let agent = AgentLoop::new(
        AgentConfig::default(),
        Arc::new(ToolRegistry::new()),
        Arc::new(DummyProvider),
    )
    .with_callbacks(callbacks);
    (agent, rows)
}

/// Trip the agent's watch with 3 marginal rapid refills against `threshold`.
fn trip_refill_watch(agent: &AgentLoop, threshold: usize) {
    let mut watch = agent.refill_watch();
    for _ in 0..3 {
        watch.note_compacted();
        watch.note_reading(threshold - 10, threshold);
        watch.note_over_threshold(threshold + 1, threshold);
    }
    assert!(watch.tripped());
}

/// `count` messages of 140 characters each, tagged with private text.
fn refill_context(max_chars: usize, count: usize) -> ContextManager {
    let mut ctx = ContextManager::new(max_chars);
    for i in 0..count {
        let body = format!("PRIVATE-TURN-{i:02}-{}", "x".repeat(124));
        ctx.add_message(if i % 2 == 0 {
            Message::user(body)
        } else {
            Message::assistant(&body)
        });
    }
    ctx
}

fn compaction_started(rows: &RefillStatusRows) -> bool {
    rows.lock()
        .expect("status rows")
        .iter()
        .any(|(_, msg)| msg.contains("triggering compression"))
}

#[test]
fn refill_pause_skips_elective_compaction_and_warns_once_without_content() {
    let (agent, rows) = refill_agent();
    trip_refill_watch(&agent, 800);
    // 6 x 140 = 840: over the 800 threshold, under the 1,000 limit.
    let mut ctx = refill_context(1_000, 6);
    let before = ctx.get_messages().to_vec();
    agent.auto_compress_if_over_threshold(&mut ctx);
    agent.auto_compress_if_over_threshold(&mut ctx);

    assert_eq!(ctx.get_messages(), before.as_slice());
    assert!(!compaction_started(&rows));
    let rows = rows.lock().expect("status rows");
    let warnings: Vec<_> = rows
        .iter()
        .filter(|(_, msg)| msg.contains("Pausing automatic summaries"))
        .collect();
    assert_eq!(warnings.len(), 1, "{rows:?}");
    assert_eq!(warnings[0].0, "lifecycle");
    assert!(!warnings[0].1.contains("PRIVATE"), "{}", warnings[0].1);
    assert!(warnings[0].1.contains("~790 of 800 characters"));
}

#[test]
fn refill_pause_never_blocks_a_context_over_the_limit() {
    let (agent, rows) = refill_agent();
    trip_refill_watch(&agent, 800);
    // 8 x 140 = 1,120: over the 1,000 limit, so it must compact.
    let mut ctx = refill_context(1_000, 8);
    agent.auto_compress_if_over_threshold(&mut ctx);

    assert!(compaction_started(&rows));
    // The older turns were folded into a summary.
    assert!(ctx.get_messages().len() < 8);
    // The next check is the verdict on this compaction.
    assert!(agent.refill_watch().tripped());
}

#[test]
fn refill_watch_scores_automatic_compactions_on_the_next_check() {
    let (agent, rows) = refill_agent();
    // 6 x 140 = 840 over the 800 threshold: compacts and arms the verdict.
    let mut ctx = refill_context(1_000, 6);
    agent.auto_compress_if_over_threshold(&mut ctx);
    assert!(compaction_started(&rows));
    assert_eq!(agent.refill_watch().strikes(), 0);
    // The next check is the verdict on that compaction.
    agent.auto_compress_if_over_threshold(&mut ctx);
    let watch = agent.refill_watch();
    assert!(!watch.tripped());
    assert_eq!(watch.strikes(), 0);
    assert_ne!(*watch, RefillWatch::default(), "the verdict arms the watch");
}

#[test]
fn a_rebuilt_agent_starts_with_an_unarmed_refill_watch() {
    let (agent, _rows) = refill_agent();
    trip_refill_watch(&agent, 800);
    let (rebuilt, _rows) = refill_agent();
    assert_eq!(*rebuilt.refill_watch(), RefillWatch::default());
    // A delegated copy bound to another tool registry starts unarmed too.
    let delegated = agent.clone_with_tool_registry(Arc::new(ToolRegistry::new()));
    assert_eq!(*delegated.refill_watch(), RefillWatch::default());
    assert!(agent.refill_watch().tripped());
}
