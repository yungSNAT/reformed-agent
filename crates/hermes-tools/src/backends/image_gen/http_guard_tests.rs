use crate::backends::browser::http_guard::{
    MAX_IMAGE_API_RESPONSE_BYTES, MAX_JSON_RESPONSE_BYTES, MAX_REMOTE_IMAGE_BYTES,
};
use crate::backends::browser::http_guard_tests::{
    chunked_http_reply, raw_http_reply, spawn_counting_sink, spawn_raw_http_server,
};

use super::*;

fn prompt_req(prompt: &str) -> ImageGenerateRequest {
    ImageGenerateRequest {
        prompt: prompt.to_string(),
        size: None,
        style: None,
        n: None,
        image_url: None,
        reference_image_urls: Vec::new(),
    }
}

fn managed_fal_backend(origin: &str) -> FalImageGenBackend {
    let cfg = ManagedToolGatewayConfig {
        vendor: "fal-queue".into(),
        gateway_origin: origin.to_string(),
        nous_user_token: "fixture-tok".into(),
        managed_mode: true,
    };
    FalImageGenBackend::from_managed(&cfg)
}

fn openai_backend(base_url: &str, out: &Path) -> OpenAiImageGenBackend {
    OpenAiImageGenBackend::from_config(OpenAiImageGenConfig {
        api_key: Some("k".into()),
        base_url: base_url.to_string(),
        tier_id: "gpt-image-2-low".into(),
        quality: "low".into(),
        output_dir: out.to_path_buf(),
    })
}

fn codex_backend(base_url: &str, out: &Path) -> OpenAICodexImageGenBackend {
    OpenAICodexImageGenBackend::from_config(OpenAICodexImageGenConfig {
        access_token: Some("k".into()),
        base_url: base_url.to_string(),
        chat_model: "gpt-5.5".into(),
        tier_id: "gpt-image-2-low".into(),
        quality: "low".into(),
        output_dir: out.to_path_buf(),
    })
}

fn openrouter_backend(base_url: &str, out: &Path) -> OpenRouterCompatImageGenBackend {
    OpenRouterCompatImageGenBackend::from_config(OpenRouterCompatImageGenConfig {
        provider: OpenRouterCompatImageProviderKind::OpenRouter,
        api_key: Some("k".into()),
        base_url: base_url.to_string(),
        model: "m".into(),
        output_dir: out.to_path_buf(),
    })
}

fn xai_backend(base_url: &str, out: &Path) -> XaiImageGenBackend {
    XaiImageGenBackend::from_config(XaiImageGenConfig {
        api_key: Some("k".into()),
        base_url: base_url.to_string(),
        source: "env".into(),
        model: "m".into(),
        resolution: "1k".into(),
        output_dir: out.to_path_buf(),
        storage: XaiImagineStorage { plan: Ok(None) },
    })
}

fn krea_backend(base_url: &str) -> KreaImageGenBackend {
    KreaImageGenBackend::from_config(
        KreaImageGenConfig::direct("k".into())
            .with_base_url(base_url)
            .with_poll_timing(Duration::ZERO, Duration::ZERO, Duration::from_secs(1)),
    )
}

#[tokio::test]
async fn image_gen_providers_reject_untrusted_http_and_userinfo_endpoints() {
    let dir = tempfile::tempdir().expect("tempdir");
    let user = "img_u";
    let secret = "img_p";
    let userinfo = format!("https://{user}:{secret}@api.example.com/v1");
    for bad in ["http://api.example.com/v1", &userinfo] {
        let fal = managed_fal_backend(bad);
        assert!(fal
            .generate(prompt_req("cat"))
            .await
            .expect_err("fal")
            .to_string()
            .contains("fal.ai API request failed"));

        let openai = openai_backend(bad, dir.path());
        assert!(openai
            .generate(prompt_req("cat"))
            .await
            .expect_err("openai")
            .to_string()
            .contains("OpenAI image generation failed"));

        let codex = codex_backend(bad, dir.path());
        assert!(codex
            .generate(prompt_req("cat"))
            .await
            .expect_err("codex")
            .to_string()
            .contains("Codex image generation request failed"));

        let krea = krea_backend(bad);
        assert!(krea
            .poll_krea_job("job-1")
            .await
            .expect_err("krea poll")
            .to_string()
            .contains("Krea poll failed for job job-1"));
    }
}

#[tokio::test]
async fn image_gen_credentialed_apis_block_redirects_without_forwarding_auth() {
    let (sink_addr, sink) = spawn_counting_sink().await;
    let redir = raw_http_reply(
        "302 Found",
        &format!("Location: http://{sink_addr}/steal\r\n"),
        b"moved",
    );
    let (addr, server) = spawn_raw_http_server(vec![redir; 6]).await;
    let base = format!("http://{addr}");
    let dir = tempfile::tempdir().expect("tempdir");
    let providers: Vec<(&str, Box<dyn ImageGenBackend>)> = vec![
        ("fal", Box::new(managed_fal_backend(&base))),
        ("openai", Box::new(openai_backend(&base, dir.path()))),
        ("codex", Box::new(codex_backend(&base, dir.path()))),
        (
            "openrouter",
            Box::new(openrouter_backend(&base, dir.path())),
        ),
        ("xai", Box::new(xai_backend(&base, dir.path()))),
        ("krea", Box::new(krea_backend(&base))),
    ];
    for (name, provider) in providers {
        let err = provider
            .generate(prompt_req("a"))
            .await
            .expect_err(name)
            .to_string();
        assert!(err.contains("302"), "{name}: {err}");
    }
    assert_eq!(server.await.expect("server join"), 6);
    assert_eq!(sink.await.expect("sink join"), 0, "sink must not be hit");
}

#[tokio::test]
async fn image_gen_api_responses_enforce_size_limits_and_valid_utf8() {
    let oversize_fal = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        MAX_JSON_RESPONSE_BYTES + 1
    )
    .into_bytes();
    let oversize_codex = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        MAX_IMAGE_API_RESPONSE_BYTES + 1
    )
    .into_bytes();
    let bad_utf8 = raw_http_reply(
        "200 OK",
        "Content-Type: text/event-stream\r\n",
        &[0xff, 0xfe],
    );
    let (addr, server) = spawn_raw_http_server(vec![oversize_fal, oversize_codex, bad_utf8]).await;
    let base = format!("http://{addr}");
    let dir = tempfile::tempdir().expect("tempdir");

    let fal_err = managed_fal_backend(&base)
        .generate(prompt_req("big"))
        .await
        .expect_err("fal oversize")
        .to_string();
    assert!(fal_err.contains("exceeded"), "{fal_err}");

    let codex = codex_backend(&base, dir.path());
    let codex_big = codex
        .generate(prompt_req("big"))
        .await
        .expect_err("codex oversize")
        .to_string();
    assert!(codex_big.contains("exceeded"), "{codex_big}");
    let codex_utf8 = codex
        .generate(prompt_req("utf8"))
        .await
        .expect_err("codex bad utf8")
        .to_string();
    assert!(codex_utf8.contains("invalid UTF-8"), "{codex_utf8}");
    assert_eq!(server.await.expect("server join"), 3);
}

#[tokio::test]
async fn remote_image_downloads_follow_valid_hop_and_cap_sizes() {
    let oversize_img = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        MAX_REMOTE_IMAGE_BYTES + 1
    )
    .into_bytes();
    let responses = vec![
        raw_http_reply("302 Found", "Location: /final.png\r\n", b""),
        raw_http_reply("200 OK", "Content-Type: image/png\r\n", b"png-bytes"),
        oversize_img,
        chunked_http_reply("200 OK", &[b"01234567", b"89abcdef", b"X"]),
    ];
    let (addr, server) = spawn_raw_http_server(responses).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let client = Client::new();

    let start = format!("http://localhost:{}/start.png", addr.port());
    let saved = save_openrouter_compat_remote_image(&client, &start, dir.path(), "test")
        .await
        .expect("1-hop loopback image download succeeds");
    assert_eq!(tokio::fs::read(&saved).await.expect("read"), b"png-bytes");

    let huge = format!("http://{addr}/huge.png");
    let cl_err = save_openrouter_compat_remote_image(&client, &huge, dir.path(), "test")
        .await
        .expect_err("oversized image rejected")
        .to_string();
    assert!(cl_err.contains("exceeded"), "{cl_err}");

    let chunked = format!("http://{addr}/chunked.png?signature=private-fixture");
    let chunk_err = http_ops::download_bounded_image(&chunked, 16, "dl", "read")
        .await
        .expect_err("chunked overflow rejected")
        .to_string();
    assert!(chunk_err.contains("exceeded 16-byte limit"), "{chunk_err}");
    assert!(!chunk_err.contains("private-fixture"));
    let rejected = http_ops::download_bounded_image(
        "https://private-fixture@example.com/image.png",
        16,
        "dl",
        "read",
    )
    .await
    .unwrap_err();
    assert!(!rejected.to_string().contains("private-fixture"));
    assert_eq!(server.await.expect("server join"), 4);
}

#[tokio::test]
async fn remote_image_downloads_allow_five_hops_and_block_sixth() {
    let mut responses: Vec<Vec<u8>> = (0..5)
        .map(|hop| raw_http_reply("302 Found", &format!("Location: /ok-{hop}.png\r\n"), b""))
        .collect();
    responses.push(raw_http_reply(
        "200 OK",
        "Content-Type: image/png\r\n",
        b"five-hops",
    ));
    responses
        .extend((0..6).map(|hop| {
            raw_http_reply("302 Found", &format!("Location: /loop-{hop}.png\r\n"), b"")
        }));
    let (addr, server) = spawn_raw_http_server(responses).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let client = Client::new();

    let saved = save_openrouter_compat_remote_image(
        &client,
        &format!("http://{addr}/five-start.png"),
        dir.path(),
        "test",
    )
    .await
    .expect("5 redirects allowed");
    assert_eq!(tokio::fs::read(&saved).await.expect("read"), b"five-hops");

    let loop_err = save_openrouter_compat_remote_image(
        &client,
        &format!("http://{addr}/loop-start.png"),
        dir.path(),
        "test",
    )
    .await
    .expect_err("6th redirect rejected")
    .to_string();
    assert!(
        loop_err.contains("Could not download generated image"),
        "{loop_err}"
    );
    assert_eq!(server.await.expect("server join"), 12);
}

#[tokio::test]
async fn remote_image_downloads_block_http_errors_and_non_public_targets() {
    let (addr, server) =
        spawn_raw_http_server(vec![raw_http_reply("404 Not Found", "", b"missing")]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let client = Client::new();
    let status_err = save_openrouter_compat_remote_image(
        &client,
        &format!("http://{addr}/missing.png"),
        dir.path(),
        "test",
    )
    .await
    .expect_err("404 rejected")
    .to_string();
    assert!(status_err.contains("HTTP 404"), "{status_err}");
    for bad in [
        "http://example.com/insecure.png",
        "https://169.254.169.254/latest.png",
    ] {
        assert!(
            save_openrouter_compat_remote_image(&client, bad, dir.path(), "test")
                .await
                .is_err(),
            "{bad}"
        );
    }
    assert_eq!(server.await.expect("server join"), 1);
}

#[tokio::test]
async fn image_source_loader_handles_remote_and_invalid_inputs() {
    let jpg = raw_http_reply("200 OK", "Content-Type: image/jpeg\r\n", b"jpg-bytes");
    let (addr, server) = spawn_raw_http_server(vec![jpg.clone(), jpg]).await;
    let loaded = http_ops::load_image_source_bytes(&format!("HTTP://{addr}/ref.jpg"))
        .await
        .expect("remote source loaded");
    assert_eq!(loaded.bytes, b"jpg-bytes");
    assert_eq!(loaded.filename, "ref.jpg");

    let unnamed = http_ops::load_image_source_bytes(&format!("http://{addr}/"))
        .await
        .expect("unnamed remote source loaded");
    assert_eq!(unnamed.filename, "image.png");
    assert_eq!(server.await.expect("server join"), 2);

    let jpeg = http_ops::load_image_source_bytes("DATA:image/jpeg;base64,/9j/")
        .await
        .expect("JPEG data URI");
    assert_eq!(jpeg.filename, "image.jpg");
    assert_eq!(jpeg.mime, "image/jpeg");
    assert_eq!(jpeg.bytes, [0xff, 0xd8, 0xff]);

    assert!(http_ops::load_image_source_bytes("").await.is_err());
    assert!(http_ops::load_image_source_bytes("data:no-comma")
        .await
        .is_err());
    assert!(
        http_ops::load_image_source_bytes("data:image/png;base64,!!!")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn krea_poll_retries_connect_error_and_xai_formats_auth_store_transport() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let closed_addr = listener.local_addr().expect("ephemeral addr");
    drop(listener);
    let base = format!("http://{closed_addr}");
    let krea = krea_backend(&base);
    let step = krea
        .poll_krea_once(
            &format!("{base}/jobs/j1"),
            "j1",
            "k",
            Instant::now() + Duration::from_secs(5),
        )
        .await
        .expect("connect error before deadline yields pending retry");
    assert!(matches!(step, KreaPollStep::Pending(None)));

    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = xai_backend(&base, dir.path()).config;
    cfg.source = "auth-store".into();
    let empty = json!({});
    let rendered = response_format::format_xai_output(
        &cfg,
        response_format::XaiOutput {
            prompt: "p",
            aspect: "1:1",
            model: "m",
            storage: None,
            is_edit: false,
            source_count: 0,
            data: &empty,
            first: &empty,
            image_ref: "out.png".into(),
        },
    );
    assert!(
        rendered.contains("\"transport\":\"auth-store\""),
        "{rendered}"
    );
}
