// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

// Additional routing override tests for `super::AuxiliaryClient`.

use super::*;

#[tokio::test]
async fn explicit_provider_skips_chain() {
    let p1 = ScriptedProvider::new("openrouter", vec![Outcome::Ok("never".into())]);
    let p2 = ScriptedProvider::new("anthropic", vec![Outcome::Ok("explicit-win".into())]);

    let client = AuxiliaryClient::builder()
        .add_candidate(ProviderCandidate::new(
            AuxiliarySource::OpenRouter,
            "or",
            p1.clone(),
        ))
        .add_candidate(ProviderCandidate::new(
            AuxiliarySource::Anthropic,
            "claude",
            p2.clone(),
        ))
        .build();

    let req = AuxiliaryRequest::new(AuxiliaryTask::Title, vec![user_msg("h")])
        .with_provider("anthropic")
        .with_model("explicit-anthropic-model");
    let resp = client
        .call(req)
        .await
        .expect("explicit call should succeed");
    assert_eq!(resp.provider_label, "anthropic");
    assert_eq!(resp.model, "explicit-anthropic-model");
    assert_eq!(p1.call_count(), 0);
    assert_eq!(p2.call_count(), 1);
}

#[tokio::test]
async fn mixed_case_direct_key_matches_explicit_provider_override() {
    let p1 = ScriptedProvider::new("OpenAI", vec![Outcome::Ok("matched".into())]);

    let client = AuxiliaryClient::builder()
        .add_candidate(ProviderCandidate::new(
            AuxiliarySource::DirectKey("OpenAI".into()),
            "gpt-model",
            p1.clone(),
        ))
        .config(AuxiliaryConfig {
            consult_env: false,
            ..AuxiliaryConfig::default()
        })
        .build();

    let req =
        AuxiliaryRequest::new(AuxiliaryTask::Title, vec![user_msg("hi")]).with_provider("OpenAI");
    let resp = client
        .call(req)
        .await
        .expect("mixed-case label should match");
    assert_eq!(resp.provider_label, "OpenAI");
    assert_eq!(resp.text(), Some("matched"));
    assert_eq!(p1.call_count(), 1);
}
