use super::*;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn gemini_requires_the_operators_choice_and_a_matching_request() {
    for configured in [None, Some("openai"), Some("groq")] {
        assert!(select(&Value::Null, configured, Some("gemini"), None).is_err());
        assert!(select(&Value::Null, configured, None, Some(MODEL)).is_err());
        assert!(select(&Value::Null, configured, Some("mistral"), None)
            .unwrap()
            .is_none());
    }
    assert!(select(&Value::Null, Some("Gemini"), Some("openai"), None).is_err());
    assert!(select(&Value::Null, Some("Gemini"), None, None)
        .unwrap()
        .is_some());
    let settings = json!({
        "provider":"gemini", "language":"en",
        "gemini":{"language":"de", "model":"gemini-transcribe-2-preview", "mode":"smart"}
    });
    assert!(select(&settings, Some("groq"), None, None).is_err());
    assert!(select(&settings, None, Some("mistral"), None).is_err());
    assert!(select(&settings, None, None, Some(MODEL)).is_err());
    let options = select(&settings, None, Some("GEMINI"), None)
        .unwrap()
        .unwrap();
    assert_eq!(options.language.as_deref(), Some("de"));
    assert_eq!(options.model, "gemini-transcribe-2-preview");
    assert!(options.smart);
    for settings in [
        json!({"provider":"gemini","gemini":{"mode":"typo"}}),
        json!({"provider":"gemini","gemini":{"model":"chat-model"}}),
        json!({"provider":"gemini","gemini":{"base_url":"https://example.org"}}),
    ] {
        assert!(select(&settings, None, None, None).is_err());
    }
}

#[test]
fn gemini_audio_contract_defaults_to_verbatim_and_automatic_language() {
    let settings = json!({"provider":"gemini","language":"en-AU"});
    let options = select(&settings, None, None, Some(MODEL)).unwrap().unwrap();
    assert_eq!(options.language.as_deref(), Some("en-AU"));
    assert!(!options.smart);
    for (suffix, mime) in [
        (".WAV", "wav"),
        ("mp3", "mp3"),
        ("mpeg", "mpeg"),
        ("mpga", "mpeg"),
        ("mp4", "m4a"),
        ("m4a", "m4a"),
        ("ogg", "ogg"),
        ("oga", "ogg"),
        ("opus", "opus"),
        ("flac", "flac"),
        ("webm", "webm"),
        ("aac", "aac"),
        ("aiff", "aiff"),
        ("aif", "aiff"),
    ] {
        let body = payload(b"abc", suffix, Some("auto"), false, MODEL).unwrap();
        assert_eq!(
            body,
            json!({
                "model": MODEL, "store": false,
                "generation_config":{"transcription_config":{"mode":{"type":"verbatim"}}},
                "input": [{"type":"audio","data":"YWJj","mime_type":format!("audio/{mime}")}]
            })
        );
    }
    assert!(payload(b"abc", "txt", None, false, MODEL).is_err());
    assert!(payload(&[], "wav", None, false, MODEL).is_err());
    assert!(payload(&vec![0; MAX_BYTES + 1], "ogg", None, false, MODEL).is_err());
    assert!(payload(b"abc", "wav", Some("language text"), false, MODEL).is_err());
}

fn reply(text: Value) -> Value {
    json!({"status":"completed","steps":[
        {"type":"user_input", "content":[{"type":"text","text":"skip"}]},
        {"type":"model_output","content":[{"type":"text","text":text}]}
    ]})
}

#[test]
fn gemini_distinguishes_silence_from_a_missing_or_partial_result() {
    use hermes_intelligence::transcription::gemini_transcript_text;
    assert_eq!(gemini_transcript_text(&reply(json!("   "))).unwrap(), "");
    for body in [
        json!({}),
        reply(json!(false)),
        json!({"status":"completed","steps":[]}),
        json!({"status":"completed","steps":[{"type":"model_output"}]}),
        json!({"status":"failed","error":{"message":"fixture message"}}),
        json!({"status":"in_progress","steps":[{"type":"model_output","content":[{"type":"text","text":"partial"}]}]}),
    ] {
        assert_eq!(gemini_transcript_text(&body), None);
    }
}

#[tokio::test]
async fn gemini_posts_one_inline_request_and_joins_only_model_text() {
    let server = MockServer::start().await;
    assert!(server.address().ip().is_loopback());
    let mut response = reply(json!("  Outside "));
    response["steps"].as_array_mut().unwrap().push(json!({
        "type":"model_output", "content":[{"type":"audio","text":"skip"}, {"type":"text","text":"today.  "}]
    }));
    Mock::given(method("POST"))
        .and(path("/interactions"))
        .and(header("x-goog-api-key", "mock-only"))
        .and(body_json(json!({
            "model":"gemini-transcribe-1","store":false,
            "input":[{"type":"audio","mime_type":"audio/ogg","data":"T2dnUw=="}],
            "generation_config":{"transcription_config":{"mode":"smart","language_codes":["en-AU"]}}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("Voice note.ogg");
    std::fs::write(&audio, b"OggS").unwrap();
    let settings = json!({"provider":"gemini","gemini":{"mode":"smart","language":"de"}});
    let options = select(&settings, None, None, None).unwrap().unwrap();
    let text = options
        .send_file(
            audio.to_str().unwrap(),
            Some("en-AU"),
            Some("text"),
            &format!("{}/interactions", server.uri()),
            "mock-only",
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({
            "audio_path":audio,"model":MODEL,"provider":"gemini",
            "response_format":"text","status":"transcribed",
            "transport":"direct","text":"Outside today."
        })
    );
    assert!(options
        .transcribe_file("unused.ogg", None, Some("verbose_json"))
        .await
        .is_err());
}

#[tokio::test]
async fn gemini_stops_at_redirects_and_omits_provider_content_from_failures() {
    let server = MockServer::start().await;
    let other = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(reply(json!("unexpected"))))
        .expect(0)
        .mount(&other)
        .await;
    for (name, response) in [
        (
            "redirect",
            ResponseTemplate::new(307).insert_header("Location", other.uri()),
        ),
        (
            "unavailable",
            ResponseTemplate::new(503).set_body_string("fixture-private"),
        ),
        (
            "invalid",
            ResponseTemplate::new(200).set_body_string("fixture-private"),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path(format!("/{name}")))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        let body = payload(b"abc", "flac", None, false, MODEL).unwrap();
        let error = post(&format!("{}/{name}", server.uri()), "mock-only", body)
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("fixture-private"));
        assert!(!error.contains("mock-only"));
    }
    assert!(other.received_requests().await.unwrap().is_empty());
}
