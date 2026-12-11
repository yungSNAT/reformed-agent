//! Tests for local-native `skills.proposals.*` RPC authorization, pagination, diff caps and
//! revision-bound approve/reject.

use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use hermes_skills::{compute_proposal_revision_sha256, SkillProposalStore};
use serde_json::json;

use crate::chat::{Chat, Conn, Origin};
use crate::rpc_authorize::RpcAuthGate;

const SAFE_SKILL: &str =
    "---\nname: rpc-demo\ndescription: Safe skill\n---\n\n# Demo\n\nSafe body.\n";

fn test_chat(home: &std::path::Path) -> Arc<Chat> {
    let cfg = hermes_config::load_config(home.to_str()).unwrap();
    Arc::new(Chat::new(cfg))
}

fn local_native_conn() -> Conn {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut conn = Conn::with_gate(
        1,
        tx,
        false,
        RpcAuthGate::for_gateway_connection(true, Arc::new(AtomicU64::new(1))),
    );
    conn.origin = Origin::Local;
    conn.host_input = true;
    conn
}

fn webapp_conn() -> Conn {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut conn = Conn::with_gate(
        2,
        tx,
        false,
        RpcAuthGate::for_gateway_connection(false, Arc::new(AtomicU64::new(1))),
    );
    conn.origin = Origin::Webapp;
    conn.host_input = false;
    conn
}

#[tokio::test]
async fn skills_proposals_rpc_enforces_local_native_scope_and_revision_fencing() {
    let home = tempfile::tempdir().unwrap();
    let store = SkillProposalStore::new(
        home.path().join("skills"),
        home.path().join("skill-proposals"),
    )
    .unwrap();
    let p1 = store
        .stage_proposal("p-01", "skill-one", SAFE_SKILL)
        .unwrap();
    let p2 = store
        .stage_proposal("p-02", "skill-two", SAFE_SKILL)
        .unwrap();
    let rev1 = compute_proposal_revision_sha256(&p1);
    let rev2 = compute_proposal_revision_sha256(&p2);

    let chat = test_chat(home.path());
    let web = webapp_conn();
    let native = local_native_conn();

    // Webapp / non-host connection is denied by pre-handler RpcAuthGate (missing SkillProposalManage).
    for method in [
        "skills.proposals.list",
        "skills.proposals.get",
        "skills.proposals.approve",
        "skills.proposals.reject",
    ] {
        let err = chat.call(&web, method, json!({})).await.unwrap_err();
        assert_eq!(err.0, -32003, "{method} must deny webapp caller: {err:?}");
    }

    // Native local connection lists paginated metadata without diffs.
    let page1 = chat
        .call(&native, "skills.proposals.list", json!({ "limit": 1 }))
        .await
        .unwrap();
    assert_eq!(page1["items"].as_array().unwrap().len(), 1);
    assert_eq!(page1["items"][0]["proposal_id"], "p-01");
    assert_eq!(page1["next_cursor"], "p-01");

    // Get with byte cap returns truncated diff; stale revision returns 4090.
    let detail = chat
        .call(
            &native,
            "skills.proposals.get",
            json!({ "proposal_id": "p-01", "expected_revision_sha256": rev1, "max_diff_bytes": 24 }),
        )
        .await
        .unwrap();
    assert_eq!(detail["truncated"], true);

    let stale = chat
        .call(
            &native,
            "skills.proposals.approve",
            json!({ "proposal_id": "p-01", "expected_revision_sha256": "stale" }),
        )
        .await
        .unwrap_err();
    assert_eq!(stale.0, 4090);

    // Approve exact revision succeeds; second approve returns 4009 NotPending.
    let approved = chat
        .call(
            &native,
            "skills.proposals.approve",
            json!({ "proposal_id": "p-01", "expected_revision_sha256": rev1 }),
        )
        .await
        .unwrap();
    assert_eq!(approved["status"], "applied");
    let replay = chat
        .call(
            &native,
            "skills.proposals.approve",
            json!({ "proposal_id": "p-01", "expected_revision_sha256": rev1 }),
        )
        .await
        .unwrap_err();
    assert_eq!(replay.0, 4009);

    // Reject exact revision succeeds; unknown proposal returns 4004; invalid params return 4000.
    let rejected = chat
        .call(
            &native,
            "skills.proposals.reject",
            json!({ "proposal_id": "p-02", "expected_revision_sha256": rev2 }),
        )
        .await
        .unwrap();
    assert_eq!(rejected["status"], "rejected");
    let missing = chat
        .call(
            &native,
            "skills.proposals.get",
            json!({ "proposal_id": "no-such-id" }),
        )
        .await
        .unwrap_err();
    assert_eq!(missing.0, 4004);
    let bad = chat
        .call(&native, "skills.proposals.list", json!({ "limit": "bad" }))
        .await
        .unwrap_err();
    assert_eq!(bad.0, 4000);
}
