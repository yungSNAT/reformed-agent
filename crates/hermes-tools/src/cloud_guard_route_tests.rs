// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Every route on which a tool sends to a model service: refused off this computer when the profile
//! forbids the cloud, and still answered by a service on this computer.

use futures::future::BoxFuture;
use hermes_core::ToolHandler;
use serde_json::{json, Value};
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::tests::{assert_refused, with_cloud_forbidden, ELSEWHERE};
use crate::backends::image_gen::ImageGenRuntimeBackend;
use crate::backends::tts::MultiTtsBackend;
use crate::backends::video_gen::{VideoGenBackend, XaiVideoCredentials, XaiVideoGenBackend};
use crate::backends::web::XaiWebSearchBackend;
use crate::tools::image_gen::ImageGenerateHandler;
use crate::tools::mixture_of_agents::MixtureOfAgentsHandler;
use crate::tools::transcription::TranscriptionHandler;
use crate::tools::tts::TtsBackend;
use crate::tools::video::VideoGenerateHandler;
use crate::tools::web::WebSearchBackend;
use crate::tts_streaming::elevenlabs_stream::StreamingTtsBackend;
use crate::tts_streaming::{ElevenLabsStreamConfig, ElevenLabsStreamingClient};
use hermes_core::ToolError;

type Reply = Result<String, ToolError>;
type Vars = &'static [(&'static str, &'static str)];

/// The address under test, for a route whose service no setting can move.
const ADDRESS: &str = "HERMES_TEST_ROUTE_ADDRESS";
const PIXEL: &str = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==";
const MANAGED: Vars = &[
    ("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1"),
    ("TOOL_GATEWAY_USER_TOKEN", "fixture"),
    ("FAL_KEY", ""),
    ("KREA_API_KEY", ""),
];
const DIRECT: Vars = &[
    ("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "0"),
    ("TOOL_GATEWAY_USER_TOKEN", ""),
];

struct Route {
    name: &'static str,
    mode: Vars,
    /// Settings of the route; `@` stands for the address of its service.
    vars: Vars,
    call: fn() -> BoxFuture<'static, Reply>,
    /// What the service answers, or nothing for one that is always off this computer.
    reply: Option<String>,
}

fn mix() -> BoxFuture<'static, Reply> {
    Box::pin(async {
        MixtureOfAgentsHandler
            .execute(json!({"prompt": "private", "max_retries": 1}))
            .await
    })
}

fn web() -> BoxFuture<'static, Reply> {
    Box::pin(async {
        XaiWebSearchBackend::from_env()?
            .search("private", 3, None)
            .await
    })
}

async fn speak(provider: &str) -> Reply {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("speech.mp3");
    MultiTtsBackend::new()
        .synthesize("private", None, Some(provider), file.to_str(), None)
        .await
}

fn openai_speech() -> BoxFuture<'static, Reply> {
    Box::pin(speak("openai"))
}

fn minimax_speech() -> BoxFuture<'static, Reply> {
    Box::pin(speak("minimax"))
}

fn elevenlabs_speech() -> BoxFuture<'static, Reply> {
    Box::pin(speak("elevenlabs"))
}

fn live_speech() -> BoxFuture<'static, Reply> {
    Box::pin(async {
        let config = ElevenLabsStreamConfig {
            base_url: std::env::var(ADDRESS).unwrap(),
            ..ElevenLabsStreamConfig::default()
        };
        ElevenLabsStreamingClient::from_env()
            .stream_sentence("private", &config)
            .await
            .map(|_| String::new())
    })
}

async fn transcribe(provider: &str) -> Reply {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.wav");
    tokio::fs::write(&file, b"private").await.unwrap();
    TranscriptionHandler
        .execute(json!({"audio_path": file, "provider": provider}))
        .await
}

fn openai_transcription() -> BoxFuture<'static, Reply> {
    Box::pin(transcribe("openai"))
}

fn groq_transcription() -> BoxFuture<'static, Reply> {
    Box::pin(transcribe("groq"))
}

fn mistral_transcription() -> BoxFuture<'static, Reply> {
    Box::pin(transcribe("mistral"))
}

async fn draw(params: Value) -> Reply {
    let backend = ImageGenRuntimeBackend::from_env_or_managed();
    ImageGenerateHandler::new(std::sync::Arc::new(backend))
        .execute(params)
        .await
}

fn image() -> BoxFuture<'static, Reply> {
    Box::pin(draw(json!({"prompt": "private"})))
}

fn image_edit() -> BoxFuture<'static, Reply> {
    let source = format!("data:image/gif;base64,{PIXEL}");
    Box::pin(draw(json!({"prompt": "private", "image_url": source})))
}

async fn film(backend: VideoGenBackend) -> Reply {
    VideoGenerateHandler::new(std::sync::Arc::new(backend))
        .execute(json!({"prompt": "private"}))
        .await
}

fn video() -> BoxFuture<'static, Reply> {
    Box::pin(async { film(VideoGenBackend::from_env_or_managed()).await })
}

fn xai_video() -> BoxFuture<'static, Reply> {
    Box::pin(async {
        let credentials = XaiVideoCredentials {
            api_key: "fixture".into(),
            base_url: std::env::var(ADDRESS).unwrap(),
            source: "env".into(),
        };
        film(XaiVideoGenBackend::new(credentials).into()).await
    })
}

fn text_routes() -> Vec<Route> {
    let route = |name, vars, call, reply: Option<Value>| Route {
        name,
        mode: DIRECT,
        vars,
        call,
        reply: reply.map(|reply| reply.to_string()),
    };
    vec![
        route(
            "several models at once",
            &[
                ("HERMES_MOA_BASE_URL", "@"),
                ("HERMES_MOA_API_KEY", "fixture"),
            ],
            mix,
            Some(json!({"choices": [{"message": {"content": "fine"}}]})),
        ),
        // This search accepts no address outside x.ai.
        route(
            "web search through xAI",
            &[
                ("XAI_BASE_URL", "https://api.x.ai/v1"),
                ("XAI_API_KEY", "fixture"),
            ],
            web,
            None,
        ),
    ]
}

fn sound_routes() -> Vec<Route> {
    let route = |name, mode, vars, call, reply: Option<&str>| Route {
        name,
        mode,
        vars,
        call,
        reply: reply.map(str::to_owned),
    };
    let audio = r#"{"base_resp": {"status_code": 0}, "data": {"audio": "00"}}"#;
    let heard = r#"{"text": "hello"}"#;
    vec![
        route(
            "speech, OpenAI",
            DIRECT,
            &[
                ("OPENAI_BASE_URL", "@"),
                ("VOICE_TOOLS_OPENAI_KEY", "fixture"),
            ],
            openai_speech,
            Some("audio"),
        ),
        route(
            "speech, managed openai-audio",
            MANAGED,
            &[("OPENAI_AUDIO_GATEWAY_URL", "@")],
            openai_speech,
            Some("audio"),
        ),
        route(
            "speech, MiniMax",
            DIRECT,
            &[("MINIMAX_BASE_URL", "@"), ("MINIMAX_API_KEY", "fixture")],
            minimax_speech,
            Some(audio),
        ),
        route(
            "speech, ElevenLabs",
            DIRECT,
            &[("ELEVENLABS_API_KEY", "fixture")],
            elevenlabs_speech,
            None,
        ),
        route(
            "live speech, ElevenLabs",
            DIRECT,
            &[("ELEVENLABS_API_KEY", "fixture"), (ADDRESS, "@")],
            live_speech,
            Some("audio"),
        ),
        route(
            "transcription, OpenAI",
            DIRECT,
            &[
                ("STT_OPENAI_BASE_URL", "@"),
                ("VOICE_TOOLS_OPENAI_KEY", "fixture"),
            ],
            openai_transcription,
            Some(heard),
        ),
        route(
            "transcription, managed openai-audio",
            MANAGED,
            &[("OPENAI_AUDIO_GATEWAY_URL", "@")],
            openai_transcription,
            Some(heard),
        ),
        route(
            "transcription, Groq",
            DIRECT,
            &[("STT_GROQ_BASE_URL", "@"), ("GROQ_API_KEY", "fixture")],
            groq_transcription,
            Some(heard),
        ),
        route(
            "transcription, Mistral",
            DIRECT,
            &[
                ("STT_MISTRAL_BASE_URL", "@"),
                ("MISTRAL_API_KEY", "fixture"),
            ],
            mistral_transcription,
            Some(heard),
        ),
    ]
}

fn image_routes() -> Vec<Route> {
    const OPENAI: Vars = &[
        ("HERMES_IMAGE_GEN_PROVIDER", "openai"),
        ("HERMES_OPENAI_IMAGE_BASE_URL", "@"),
        ("HERMES_OPENAI_API_KEY", "fixture"),
    ];
    const XAI: Vars = &[
        ("HERMES_IMAGE_GEN_PROVIDER", "xai"),
        ("HERMES_XAI_IMAGE_BASE_URL", "@"),
        ("HERMES_XAI_API_KEY", "fixture"),
    ];
    let picture = format!("data:image/gif;base64,{PIXEL}");
    let bytes = json!({"data": [{"b64_json": PIXEL}]}).to_string();
    let chat = json!({"choices": [{"message": {"images": [{"image_url": {"url": picture}}]}}]});
    let job = json!({"job_id": "1", "status": "completed", "result": {"urls": [picture]}});
    let done = json!({"type": "response.output_item.done", "item": {
        "type": "image_generation_call", "result": PIXEL,
    }});
    let route = |name, mode, vars, call, reply: Option<String>| Route {
        name,
        mode,
        vars,
        call,
        reply,
    };
    vec![
        route("image, OpenAI", DIRECT, OPENAI, image, Some(bytes.clone())),
        route(
            "image edit, OpenAI",
            DIRECT,
            OPENAI,
            image_edit,
            Some(bytes.clone()),
        ),
        route(
            "image, OpenAI Codex",
            DIRECT,
            &[
                ("HERMES_IMAGE_GEN_PROVIDER", "openai-codex"),
                ("HERMES_OPENAI_CODEX_BASE_URL", "@"),
                ("HERMES_OPENAI_CODEX_API_KEY", "fixture"),
            ],
            image,
            Some(format!("data: {done}\n\n")),
        ),
        route(
            "image, OpenRouter",
            DIRECT,
            &[
                ("HERMES_IMAGE_GEN_PROVIDER", "openrouter"),
                ("OPENROUTER_IMAGE_BASE_URL", "@"),
                ("OPENROUTER_API_KEY", "fixture"),
            ],
            image,
            Some(chat.to_string()),
        ),
        route(
            "image, Nous",
            DIRECT,
            &[
                ("HERMES_IMAGE_GEN_PROVIDER", "nous"),
                ("NOUS_IMAGE_BASE_URL", "@"),
                ("NOUS_API_KEY", "fixture"),
            ],
            image,
            Some(chat.to_string()),
        ),
        route("image, xAI", DIRECT, XAI, image, Some(bytes.clone())),
        route("image edit, xAI", DIRECT, XAI, image_edit, Some(bytes)),
        route(
            "image, Krea",
            DIRECT,
            &[
                ("HERMES_IMAGE_GEN_PROVIDER", "krea"),
                ("KREA_IMAGE_BASE_URL", "@"),
                ("KREA_API_KEY", "fixture"),
            ],
            image,
            Some(job.to_string()),
        ),
        route(
            "image, managed krea",
            MANAGED,
            &[
                ("HERMES_IMAGE_GEN_PROVIDER", "krea"),
                ("KREA_GATEWAY_URL", "@"),
            ],
            image,
            Some(job.to_string()),
        ),
        route(
            "image, FAL",
            DIRECT,
            &[("HERMES_IMAGE_GEN_PROVIDER", "fal"), ("FAL_KEY", "fixture")],
            image,
            None,
        ),
        route(
            "image, managed fal-queue",
            MANAGED,
            &[
                ("HERMES_IMAGE_GEN_PROVIDER", "fal"),
                ("FAL_QUEUE_GATEWAY_URL", "@"),
            ],
            image,
            Some(json!({"images": [{"url": picture}]}).to_string()),
        ),
    ]
}

fn video_routes() -> Vec<Route> {
    let film = json!({
        "request_id": "1", "status": "done", "video": {"url": "https://films.example/1.mp4"},
    });
    let route = |name, mode, vars, call, reply| Route {
        name,
        mode,
        vars,
        call,
        reply,
    };
    vec![
        route(
            "video, FAL",
            DIRECT,
            &[("HERMES_VIDEO_GEN_BACKEND", "fal"), ("FAL_KEY", "fixture")],
            video,
            None,
        ),
        route(
            "video, managed fal-queue",
            MANAGED,
            &[
                ("HERMES_VIDEO_GEN_BACKEND", "fal"),
                ("FAL_QUEUE_GATEWAY_URL", "@"),
            ],
            video,
            Some(film.to_string()),
        ),
        route(
            "video, xAI",
            DIRECT,
            &[(ADDRESS, "@")],
            xai_video,
            Some(film.to_string()),
        ),
    ]
}

/// Calls `route` with its service at `address`, on a profile that forbids the cloud.
fn call_at(route: &Route, address: &str) -> Reply {
    let vars: Vec<_> = route
        .mode
        .iter()
        .chain(route.vars)
        .map(|(key, value)| (*key, if *value == "@" { address } else { value }))
        .collect();
    with_cloud_forbidden(&vars, async { (route.call)().await })
}

fn check(routes: Vec<Route>) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for route in routes {
        println!("{}", route.name);
        assert_refused(call_at(&route, ELSEWHERE));
        let Some(reply) = &route.reply else { continue };
        let server = runtime.block_on(async {
            let server = MockServer::start().await;
            Mock::given(any())
                .respond_with(ResponseTemplate::new(200).set_body_string(reply.as_str()))
                .mount(&server)
                .await;
            server
        });
        call_at(&route, &server.uri()).expect(route.name);
        let calls = runtime.block_on(server.received_requests()).unwrap();
        assert!(!calls.is_empty(), "{}: nothing was asked", route.name);
    }
}

#[test]
fn text_stays_on_this_computer_when_the_cloud_is_forbidden() {
    check(text_routes());
}

#[test]
fn sound_stays_on_this_computer_when_the_cloud_is_forbidden() {
    check(sound_routes());
}

#[test]
fn image_requests_stay_on_this_computer_when_the_cloud_is_forbidden() {
    check(image_routes());
}

#[test]
fn video_requests_stay_on_this_computer_when_the_cloud_is_forbidden() {
    check(video_routes());
}

#[test]
fn every_model_of_a_mix_counts() {
    let vars = [
        ("HERMES_MOA_BASE_URL", "http://127.0.0.1:9"),
        ("HERMES_MOA_API_KEY", "fixture"),
    ];
    with_cloud_forbidden(&vars, async {
        for (asked, last) in [("gemma4", "gpt-oss:cloud"), ("gpt-oss:20b-cloud", "gemma4")] {
            let params = json!({
                "prompt": "private", "reference_models": [asked], "aggregator_model": last,
            });
            assert_refused(MixtureOfAgentsHandler.execute(params).await);
        }
    });
}

/// The pictures that a call reads and saves go through its own client, which follows no redirect.
#[test]
fn a_local_image_service_cannot_send_the_downloads_elsewhere() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (server, target) = runtime.block_on(async {
        let (server, target) = (MockServer::start().await, MockServer::start().await);
        let away = ResponseTemplate::new(302).insert_header("location", target.uri());
        Mock::given(method("GET"))
            .and(path("/moved.gif"))
            .respond_with(away)
            .mount(&server)
            .await;
        let picture = json!({"data": [{"url": format!("{}/moved.gif", server.uri())}]});
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(picture))
            .mount(&server)
            .await;
        (server, target)
    });
    let address = server.uri();
    let vars = [
        ("HERMES_IMAGE_GEN_PROVIDER", "openai"),
        ("HERMES_OPENAI_IMAGE_BASE_URL", address.as_str()),
        ("HERMES_OPENAI_API_KEY", "fixture"),
    ];
    with_cloud_forbidden(&vars, async {
        for params in [
            json!({"prompt": "private"}),
            json!({"prompt": "private", "image_url": format!("{address}/moved.gif")}),
        ] {
            let error = draw(params).await.unwrap_err().to_string();
            assert!(error.contains("HTTP 302"), "{error}");
        }
    });
    let followed = runtime.block_on(target.received_requests()).unwrap();
    assert!(followed.is_empty());
}
