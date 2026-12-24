//! Unit tests for targeted tool policy rules, strictest-wins precedence and
//! linear-time RFC 5322 recipient scanning.

use std::time::Instant;

use hermes_core::JsonSchema;
use indexmap::IndexMap;
use serde_json::json;

use super::*;
use crate::tool_policy::{ToolPolicyEngine, ToolPolicyMode};

#[test]
fn parses_plain_and_targeted_rules_and_rejects_malformed_inputs() {
    let mut ordered = IndexMap::new();
    ordered.insert("send_*".to_string(), json!("ASK"));
    ordered.insert("send_message(target=discord:*)".to_string(), json!("deny"));
    ordered.insert("read_file(path=)".to_string(), json!("allow"));
    let rules = parse_rule_index_map(&ordered).expect("valid ordered rules");
    assert_eq!(rules.len(), 3);
    assert_eq!(rules[0].verb, ToolRuleVerb::Ask);
    assert_eq!(rules[0].verb.as_str(), "ask");
    assert_eq!(rules[0].arg, None);
    assert_eq!(rules[1].tool, "send_message");
    assert_eq!(rules[1].arg.as_deref(), Some("target"));
    assert_eq!(rules[1].value.as_deref(), Some("discord:*"));
    assert_eq!(rules[2].value.as_deref(), Some(""));

    let from_json = parse_rule_map(&json!({
        "send_*": "ASK",
        "send_message(target=discord:*)": "deny",
        "read_file(path=)": "allow"
    }))
    .expect("valid json rules");
    assert_eq!(from_json.len(), 3);

    assert!(parse_rule_map(&json!(["not-a-map"])).is_err());
    for (key, verb) in [
        ("   ", json!("allow")),
        ("tool", json!(123)),
        ("tool", json!("maybe")),
        ("tool(a=b", json!("deny")),
        ("tool)bad", json!("deny")),
        ("tool)a=b(", json!("deny")),
        ("tool(a=b)extra", json!("deny")),
        ("a=b(c=d)", json!("deny")),
        ("   (a=b)", json!("deny")),
        ("tool(missing_eq)", json!("deny")),
        ("tool(1bad=val)", json!("deny")),
        ("tool(=val)", json!("deny")),
    ] {
        assert!(ToolRule::parse(key, &verb).is_err(), "{key} -> {verb}");
    }
}

#[test]
fn strictest_wins_precedence_and_off_mode_bypass_immunity() {
    let engine = ToolPolicyEngine::new(ToolPolicyMode::Off)
        .try_with_rules(&[
            ("send_message", "allow"),
            ("send_*", "ask"),
            ("send_message(target=discord:*)", "deny"),
        ])
        .expect("rules");

    let ask_decision = engine.evaluate("send_message", &json!({"target": "slack:general"}));
    assert!(!ask_decision.allow);
    assert_eq!(ask_decision.code.as_deref(), Some("tool_policy_rule_ask"));
    assert!(ask_decision.would_block);

    let ask_exp = engine.explain_tool_call("send_message", &json!({"target": "slack:general"}));
    assert_eq!(ask_exp.verdict, ToolRuleVerb::Ask);
    assert_eq!(ask_exp.deciding_rules, vec!["send_*"]);
    assert_eq!(ask_exp.matched.len(), 2);

    let deny_decision = engine.evaluate("send_message", &json!({"target": "discord:ops"}));
    assert!(!deny_decision.allow);
    assert_eq!(
        deny_decision.code.as_deref(),
        Some("tool_policy_rule_denied")
    );

    let deny_exp = engine.explain_tool_call("send_message", &json!({"target": "discord:ops"}));
    assert_eq!(deny_exp.verdict, ToolRuleVerb::Deny);
    assert_eq!(
        deny_exp.deciding_rules,
        vec!["send_message(target=discord:*)"]
    );
    assert_eq!(deny_exp.matched.len(), 3);

    // Malformed rules fail closed even in Off mode, whilst Simulate marks would_block.
    let broken_off =
        ToolPolicyEngine::new(ToolPolicyMode::Off).with_rules_map(&json!({"bad(": "deny"}));
    let off_dec = broken_off.evaluate("read_file", &json!({}));
    assert!(!off_dec.allow);
    assert_eq!(off_dec.code.as_deref(), Some("tool_policy_unavailable"));
    let broken_exp = broken_off.explain_tool_call("read_file", &json!({}));
    assert!(broken_exp.unavailable);
    assert_eq!(broken_exp.verdict, ToolRuleVerb::Deny);

    let broken_sim =
        ToolPolicyEngine::new(ToolPolicyMode::Simulate).with_rules_map(&json!(["bad"]));
    let sim_dec = broken_sim.evaluate("read_file", &json!({}));
    assert!(sim_dec.allow && sim_dec.simulated && sim_dec.would_block);

    // Audit mode audits targeted deny without hard blocking.
    let audit = ToolPolicyEngine::new(ToolPolicyMode::Audit)
        .try_with_rules(&[("send_message", "deny")])
        .expect("rules");
    let audit_dec = audit.evaluate("send_message", &json!({}));
    assert!(audit_dec.allow && audit_dec.audited_only && audit_dec.would_block);
}

#[test]
fn send_message_action_normaliser_and_nested_value_matching() {
    let engine = ToolPolicyEngine::new(ToolPolicyMode::Enforce)
        .try_with_rules(&[
            ("send_message(action=send)", "deny"),
            ("send_message(action=list)", "allow"),
            ("send_message(action=react)", "ask"),
            ("send_message(action=unreact)", "allow"),
            ("other_tool(flag=true)", "deny"),
            ("other_tool(count=42)", "deny"),
            ("other_tool(empty=)", "deny"),
        ])
        .expect("rules");

    // Absent, null or non-string action normalises to "send".
    for params in [
        json!({}),
        json!({"action": null}),
        json!({"action": "other"}),
    ] {
        assert!(!engine.evaluate("send_message", &params).allow, "{params}");
    }
    assert!(
        engine
            .evaluate("send_message", &json!({"action": "list"}))
            .allow
    );
    assert_eq!(
        engine
            .evaluate("send_message", &json!({"action": "react"}))
            .code
            .as_deref(),
        Some("tool_policy_rule_ask")
    );
    assert!(
        engine
            .evaluate("send_message", &json!({"action": "unreact"}))
            .allow
    );

    // Non-string primitives, nested null and comma-separated tokens match properly.
    assert!(!engine.evaluate("other_tool", &json!({"flag": true})).allow);
    assert!(
        !engine
            .evaluate("other_tool", &json!({"flag": [false, 42], "count": [42]}))
            .allow
    );
    assert!(!engine.evaluate("other_tool", &json!({"empty": null})).allow);
    assert!(
        !engine
            .evaluate("other_tool", &json!({"empty": [null]}))
            .allow
    );
    assert!(!engine.evaluate("other_tool", &json!({})).allow);
    let comma_engine = ToolPolicyEngine::new(ToolPolicyMode::Enforce)
        .try_with_rules(&[("other_tool(tags=beta)", "deny")])
        .expect("rules");
    assert!(
        !comma_engine
            .evaluate("other_tool", &json!({"tags": "alpha, beta"}))
            .allow
    );
}

#[test]
fn recipient_extraction_handles_rfc5322_cfws_nested_and_adversarial_lengths() {
    let engine = ToolPolicyEngine::new(ToolPolicyMode::Enforce)
        .try_with_rules(&[("mcp__gmail__*(to=*@blocked.example)", "deny")])
        .expect("rules");

    let blocked_cases = vec![
        json!({"to": "bad@blocked.example, ok@a.example"}),
        json!({"to": "ok@a.example; bad@blocked.example"}),
        json!({"to": "Bob <bad@BLOCKED.example>"}),
        json!({"to": "  bad@blocked.example \n"}),
        json!({"to": ["ok@a.example", {"email": "Bob <bad@blocked.example>"}]}),
        json!({"to": {"primary": "ok@a.example", "cc": ["bad@blocked.example"]}}),
        json!({"to": "\"Bob, Jr\" <bad@blocked.example>"}),
        json!({"to": "ok@a.example, \"Bob, Jr\" <bad@blocked.example>"}),
        json!({"to": "bad@blocked.example (Bob, Jr)"}),
        json!({"to": "\"Bob, Jr\" <bad@blocked.example>, <<x"}),
        json!({"to": "bad @ blocked.example"}),
        json!({"to": "Bob <bad@(c)blocked.example>"}),
        json!({"to": "Bob <bad@ (work) blocked.example>"}),
        json!({"to": "bad@blocked . example"}),
        json!({"to": "bad@(a\\)b)blocked.example"}),
        json!({"to": "\"(not comment)\" <bad@blocked.example>"}),
        json!({"to": r#""Alice \"VIP\" (Ops)" <bad@blocked.example>"#}),
        json!({"to": format!("{}\"Bob, Jr\" <bad@blocked.example>", "ok@a.example, ".repeat(600))}),
        json!({"to": format!("\"{}, Jr\" <bad@blocked.example>", "A".repeat(9_000))}),
        json!({"to": format!("{}bad@blocked.example{}", "(".repeat(3_000), ")".repeat(3_000))}),
    ];

    let started = Instant::now();
    for params in &blocked_cases {
        let dec = engine.evaluate("mcp__gmail__send", params);
        assert!(!dec.allow, "expected deny for {params}");
    }
    assert!(
        started.elapsed().as_secs() < 2,
        "RFC 5322 recipient scanning must stay linear-time"
    );

    assert!(
        engine
            .evaluate("mcp__gmail__send", &json!({"to": "ok@allowed.example"}))
            .allow
    );
    assert!(
        engine
            .evaluate(
                "mcp__gmail__send",
                &json!({"to": "ok@a.example, ok2@b.example"})
            )
            .allow
    );
    // Direct RFC 5322 CFWS stripper test covering quoted display names with escaped chars.
    let stripped = without_cfws(
        r#""Alice \"VIP\" (Ops)" <alice@example.com>, (outer (inner) cmt) bob@corp.test"#,
    );
    assert!(stripped.contains("alice@example.com"), "{stripped}");
    assert!(stripped.contains("bob@corp.test"), "{stripped}");
    assert!(!stripped.contains("outer"), "{stripped}");
}

#[test]
fn fnmatch_case_covers_wildcards_char_classes_and_unclosed_brackets() {
    assert!(fnmatch_case("abc/def\nghi", "a*i"));
    assert!(fnmatch_case("a1b", "a?b"));
    assert!(!fnmatch_case("ab", "a?b"));
    assert!(fnmatch_case("m", "[a-z]"));
    assert!(!fnmatch_case("5", "[a-z]"));
    assert!(fnmatch_case("5", "[!a-z]"));
    assert!(!fnmatch_case("m", "[!a-z]"));
    assert!(fnmatch_case("]", "[]a]"));
    assert!(fnmatch_case("x", "[!]]"));
    assert!(fnmatch_case("[abc", "[abc"));
    assert!(fnmatch_case("a[", "a["));
    assert!(!fnmatch_case("ax", "a[bc"));
    assert!(fnmatch_case("xxa", "*[a]"));
    assert!(!fnmatch_case("xxb", "*[a]"));
    assert!(fnmatch_case("xyz", "*z*"));
    assert!(!fnmatch_case("xyz", "*q"));
}

#[test]
fn coerce_args_against_schema_parses_stringified_containers_only() {
    let mut props = IndexMap::new();
    props.insert("to".into(), json!({"type": "array"}));
    props.insert("meta".into(), json!({"type": ["null", "object"]}));
    props.insert("note".into(), json!({"type": "string"}));
    props.insert("untyped".into(), json!({"description": "no type"}));
    let schema = JsonSchema::object(props, vec![]);

    let raw = json!({
        "to": "[\"ok@a.example\",\"bad@blocked.example\"]",
        "meta": "{\"k\":1}",
        "note": "[1,2]",
        "untyped": "[3,4]",
        "extra": 5
    });
    let coerced = coerce_args_against_schema(&raw, &schema);
    assert_eq!(
        coerced["to"],
        json!(["ok@a.example", "bad@blocked.example"])
    );
    assert_eq!(coerced["meta"], json!({"k": 1}));
    assert_eq!(coerced["note"], json!("[1,2]"));
    assert_eq!(coerced["untyped"], json!("[3,4]"));

    // Invalid JSON or wrong container kind stays untouched.
    let bad = json!({"to": "{not-json", "meta": "[1,2]"});
    assert_eq!(coerce_args_against_schema(&bad, &schema), bad);
    assert_eq!(
        coerce_args_against_schema(&json!("scalar"), &schema),
        json!("scalar")
    );
    assert_eq!(
        coerce_args_against_schema(&raw, &JsonSchema::new("object")),
        raw
    );
}

#[test]
fn policy_file_and_explain_cover_baseline_and_targeted_allow_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("policy.json");
    std::fs::write(
        &path,
        r#"{"mode":"enforce","rules":{"send_message(target=discord:*)":"deny"}}"#,
    )
    .expect("write policy");
    let engine = ToolPolicyEngine::from_file(&path).expect("load policy");
    assert!(
        !engine
            .evaluate("send_message", &json!({"target": "discord:1"}))
            .allow
    );

    let baseline_deny = ToolPolicyEngine::new(ToolPolicyMode::Enforce).with_denylist(&["terminal"]);
    let exp = baseline_deny.explain_tool_call("terminal", &json!({}));
    assert_eq!(exp.verdict, ToolRuleVerb::Deny);
    assert!(!exp.unavailable);

    let allow_exp = baseline_deny.explain_tool_call("read_file", &json!({}));
    assert_eq!(allow_exp.verdict, ToolRuleVerb::Allow);
    assert!(allow_exp.deciding_rules.is_empty());

    // Invalid rule syntax inside a JSON file and non-object `rules` both fail closed.
    let bad_rule_path = dir.path().join("bad_rule.json");
    std::fs::write(&bad_rule_path, r#"{"rules":{"bad(rule":"deny"}}"#).expect("write");
    let bad_rule_engine = ToolPolicyEngine::from_file(&bad_rule_path).expect("load");
    assert!(
        bad_rule_engine
            .explain_tool_call("read_file", &json!({}))
            .unavailable
    );

    let non_obj_path = dir.path().join("non_obj.json");
    std::fs::write(&non_obj_path, r#"{"rules":["not-a-map"]}"#).expect("write");
    let non_obj_engine = ToolPolicyEngine::from_file(&non_obj_path).expect("load");
    assert!(
        non_obj_engine
            .explain_tool_call("read_file", &json!({}))
            .unavailable
    );

    // Valid `with_rules_map` attaches targeted rules cleanly, including targeted allow explain.
    let mapped = ToolPolicyEngine::new(ToolPolicyMode::Enforce).with_rules_map(&json!({
        "read_file(path=/etc/*)": "deny",
        "read_file(path=/tmp/*)": "allow"
    }));
    assert_eq!(
        mapped
            .explain_tool_call("read_file", &json!({"path": "/etc/passwd"}))
            .verdict,
        ToolRuleVerb::Deny
    );
    let allow_rule_exp = mapped.explain_tool_call("read_file", &json!({"path": "/tmp/ok"}));
    assert_eq!(allow_rule_exp.verdict, ToolRuleVerb::Allow);
    assert!(allow_rule_exp.detail.contains("matched allow rule(s)"));

    // Targeted allow must never override a baseline denylist in explain_tool_call.
    let baseline_blocked = ToolPolicyEngine::new(ToolPolicyMode::Enforce)
        .with_denylist(&["read_file"])
        .with_rules_map(&json!({"read_file(path=/tmp/*)": "allow"}));
    let blocked_exp = baseline_blocked.explain_tool_call("read_file", &json!({"path": "/tmp/ok"}));
    assert_eq!(blocked_exp.verdict, ToolRuleVerb::Deny);
    assert!(blocked_exp.deciding_rules.is_empty());
    assert_eq!(blocked_exp.matched.len(), 1);
    assert!(
        blocked_exp.detail.contains("denylisted"),
        "{}",
        blocked_exp.detail
    );
}
