// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[tokio::test]
async fn a_quorum_run_counts_as_finished_only_with_a_complete_synthesis() {
    let _lock = test_env_lock::lock_async().await;
    for (finish_reason, finished) in [("length", false), ("stop", true)] {
        let temp = tempfile::tempdir().unwrap();
        let _env = configure_quorum_fixture_environment(temp.path());
        std::env::set_var("HERMES_QUORUM_VOTER_PASSES", "1");
        set_quorum_policy(true, Some(3), Some(survey_quorum_policy().models)).unwrap();
        let server = MockServer::start().await;
        let fixture_key = format!("fixture-{}", uuid::Uuid::new_v4());
        for model in ["survey-a", "survey-b", "survey-c"] {
            quorum_survey_request(model, &fixture_key)
                .respond_with(quorum_survey_response(model, "The heron returned."))
                .mount(&server)
                .await;
        }
        quorum_survey_request("survey-summary", &fixture_key)
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "completion-summary",
                "object": "chat.completion",
                "created": 0,
                "model": "survey-summary",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "The surveys agree."},
                    "finish_reason": finish_reason
                }]
            })))
            .mount(&server)
            .await;

        let mut app = survey_quorum_app(temp.path(), &server, fixture_key);
        app.quorum_armed_once = true;
        app.last_run_finished = !finished;
        app.run_agent().await.unwrap();
        assert!(temp.path().join("quorum").exists(), "the quorum ran");
        assert_eq!(app.last_run_finished, finished, "{finish_reason}");
    }
}
