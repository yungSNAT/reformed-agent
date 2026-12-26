use super::*;

#[test]
fn validate_local_probe_url_accepts_loopback_and_private_and_rejects_remote_or_metadata() {
    for ok_url in [
        "http://127.0.0.1:8080/v1",
        "http://localhost:11434/v1",
        "http://[::1]:8080/v1",
        "http://[::ffff:127.0.0.1]:8080/v1",
        "https://192.168.1.50:8000/v1",
        "http://10.0.0.5:8080",
        "http://100.64.0.1:8080/v1",
        "http://host.docker.internal:11434/v1",
    ] {
        assert!(
            validate_local_probe_url(ok_url).is_ok(),
            "expected permitted local URL: {ok_url}"
        );
    }

    let fixture_token = concat!("fixture", "-only");
    let bad_cred_parse = format!("http://user:{fixture_token}@bad host:8080/v1");
    let bad_cred_local = format!("http://user:{fixture_token}@127.0.0.1:8080/v1");

    let cred_parse_err = validate_local_probe_url(&bad_cred_parse).expect_err("bad host");
    assert_eq!(cred_parse_err.url, "http://bad host:8080/v1");
    let plain_parse_err =
        validate_local_probe_url("http://bad host:8080/v1").expect_err("plain bad host");
    assert_eq!(plain_parse_err.url, "http://bad host:8080/v1");
    let no_scheme_err = validate_local_probe_url("not a url").expect_err("no scheme");
    assert_eq!(no_scheme_err.url, "not a url");
    let cred_local_err = validate_local_probe_url(&bad_cred_local).expect_err("cred local");
    assert_eq!(cred_local_err.url, "http://127.0.0.1:8080/v1");

    for bad_url in [
        "not a url",
        bad_cred_parse.as_str(),
        "http://bad host:8080/v1",
        "ftp://127.0.0.1:8080",
        bad_cred_local.as_str(),
        "http://user@127.0.0.1:8080/v1",
        "https://api.openai.com/v1",
        "http://169.254.169.254/latest/meta-data",
        "http://100.100.100.200/latest/meta-data",
        "http://[fe80::1]:8080/v1",
        "http://[fd00:ec2::254]/latest",
        "http://[::ffff:169.254.169.254]/latest",
        "http://[::ffff:100.100.100.200]/latest",
        "http://[::ffff:0.0.0.0]/latest",
        "http://0.0.0.0:8080/v1",
        "http://[::]:8080/v1",
        "http://metadata.google.internal/v1",
        "http://metadata.goog/v1",
    ] {
        let err = validate_local_probe_url(bad_url).expect_err("must reject unsafe or remote URL");
        assert_eq!(err.kind, LocalProbeErrorKind::NotLocal, "{bad_url}");
        let rendered = err.to_string();
        assert!(rendered.contains("not_local"), "{rendered}");
        assert!(
            !rendered.contains(fixture_token),
            "error must not leak embedded credentials: {rendered}"
        );
    }
}

#[test]
fn url_builders_normalise_root_and_models_paths() {
    let v1 = Url::parse("http://127.0.0.1:8080/v1/").expect("valid URL");
    assert_eq!(server_root_url(&v1), "http://127.0.0.1:8080");
    assert_eq!(openai_models_url(&v1), "http://127.0.0.1:8080/v1/models");

    let bare = Url::parse("http://127.0.0.1:8080/").expect("valid URL");
    assert_eq!(server_root_url(&bare), "http://127.0.0.1:8080");
    assert_eq!(openai_models_url(&bare), "http://127.0.0.1:8080/v1/models");

    let prefixed = Url::parse("http://127.0.0.1:8080/llama/v1?x=1#frag").expect("valid URL");
    assert_eq!(server_root_url(&prefixed), "http://127.0.0.1:8080/llama");
    assert_eq!(
        openai_models_url(&prefixed),
        "http://127.0.0.1:8080/llama/v1/models"
    );

    assert!(should_forward_auth_to_root_probe(&v1));
    assert!(should_forward_auth_to_root_probe(&bare));
    assert!(should_forward_auth_to_root_probe(
        &Url::parse("http://127.0.0.1:8080").expect("valid URL")
    ));
    assert!(!should_forward_auth_to_root_probe(&prefixed));
    assert!(!should_forward_auth_to_root_probe(
        &Url::parse("http://127.0.0.1:8080/proxy").expect("valid URL")
    ));
    assert!(!should_forward_auth_to_root_probe(
        &Url::parse("http://127.0.0.1:8080/v2").expect("valid URL")
    ));
}

#[test]
fn parse_llama_cpp_props_handles_top_level_legacy_and_bounds() {
    let newer = r#"{"n_ctx": 16384, "model_alias": "qwen3-local"}"#;
    assert_eq!(
        parse_llama_cpp_props(newer),
        Some((16_384, Some("qwen3-local".to_string())))
    );

    let legacy = r#"{"default_generation_settings":{"n_ctx":8192},"model_path":"/models/m.gguf"}"#;
    assert_eq!(
        parse_llama_cpp_props(legacy),
        Some((8_192, Some("/models/m.gguf".to_string())))
    );

    let fallback = r#"{"n_ctx": 0, "default_generation_settings":{"n_ctx":4096}}"#;
    assert_eq!(parse_llama_cpp_props(fallback), Some((4_096, None)));

    assert_eq!(
        parse_llama_cpp_props(r#"{"n_ctx": 1024}"#),
        Some((1_024, None))
    );
    assert_eq!(
        parse_llama_cpp_props(r#"{"n_ctx": 10000000}"#),
        Some((10_000_000, None))
    );
    assert_eq!(parse_llama_cpp_props(r#"{"n_ctx": 1023}"#), None);
    assert_eq!(parse_llama_cpp_props(r#"{"n_ctx": 10000001}"#), None);
    assert_eq!(parse_llama_cpp_props("not json"), None);
}

#[test]
fn parse_openai_models_matches_model_and_extracts_all_context_fields() {
    let multi = r#"{"data":[
        {"id":"first-model","max_model_len":8192},
        {"id":"second-model","context_length":32768},
        {"id":"third-model","meta":{"n_ctx_train":16384}},
        {"id":"fourth-model","loaded_context_length":24576}
    ]}"#;
    assert_eq!(
        parse_openai_models_context(multi, "vllm:first-model"),
        Some((8_192, Some("first-model".to_string())))
    );
    assert_eq!(
        parse_openai_models_context(multi, "SECOND-MODEL"),
        Some((32_768, Some("second-model".to_string())))
    );
    assert_eq!(
        parse_openai_models_context(multi, "llama-cpp:third-model"),
        Some((16_384, Some("third-model".to_string())))
    );
    assert_eq!(
        parse_openai_models_context(multi, "fourth-model"),
        Some((24_576, Some("fourth-model".to_string())))
    );
    assert_eq!(parse_openai_models_context(multi, "absent-model"), None);

    let single = r#"{"models":[{"id":"loaded.gguf","n_ctx":12288}]}"#;
    assert_eq!(
        parse_openai_models_probe(multi, "vllm:first-model"),
        Some((8_192, Some("first-model".to_string()), true))
    );
    assert_eq!(
        parse_openai_models_probe(single, "local-gguf"),
        Some((12_288, Some("loaded.gguf".to_string()), false))
    );
    assert_eq!(
        parse_openai_models_context(single, "local-gguf"),
        Some((12_288, Some("loaded.gguf".to_string())))
    );
    assert_eq!(
        parse_openai_models_context(single, ""),
        Some((12_288, Some("loaded.gguf".to_string())))
    );
    assert_eq!(parse_openai_models_context("{}", "m"), None);

    assert!(model_id_matches("first-model", "vllm:first-model"));
    assert!(model_id_matches("vllm:first-model", "vllm:first-model"));
    assert!(model_id_matches(" FIRST-MODEL ", "first-model"));
    assert!(!model_id_matches("other-model", "first-model"));
    assert!(!model_id_matches("first-model", "   "));
}

#[test]
fn parse_ollama_show_prefers_runtime_num_ctx_over_model_info() {
    let with_override = r#"{
        "parameters": "temperature 0.7\nnum_ctx 16384\n",
        "model_info": {"llama.context_length": 131072}
    }"#;
    assert_eq!(parse_ollama_show_context(with_override), Some(16_384));

    let trained_only = r#"{
        "parameters": "stop\nnum_ctx invalid\nnum_ctx 512\n",
        "model_info": {"qwen2.context_length": 32768}
    }"#;
    assert_eq!(parse_ollama_show_context(trained_only), Some(32_768));

    let empty = r#"{"model_info": {"general.architecture": "llama"}}"#;
    assert_eq!(parse_ollama_show_context(empty), None);
    assert_eq!(parse_ollama_show_context("not json"), None);
}

#[test]
fn error_and_source_labels_and_key_normalisation_are_consistent() {
    assert_eq!(LocalProbeSource::LlamaCppProps.as_str(), "llama.cpp /props");
    assert_eq!(LocalProbeSource::OpenAiModels.as_str(), "OpenAI /v1/models");
    assert_eq!(LocalProbeSource::OllamaShow.as_str(), "Ollama /api/show");
    assert_eq!(LocalProbeErrorKind::NotLocal.as_str(), "not_local");
    assert_eq!(LocalProbeErrorKind::Timeout.as_str(), "timeout");
    assert_eq!(LocalProbeErrorKind::Unreachable.as_str(), "unreachable");
    assert_eq!(LocalProbeErrorKind::HttpStatus.as_str(), "http_status");
    assert_eq!(LocalProbeErrorKind::Decode.as_str(), "decode");
    assert_eq!(
        LocalProbeErrorKind::NoContextLength.as_str(),
        "no_context_length"
    );
    assert_eq!(normalize_api_key(None), None);
    assert_eq!(normalize_api_key(Some("   ")), None);
    assert_eq!(normalize_api_key(Some("local-no-key")), None);
    assert_eq!(normalize_api_key(Some(" secret ")), Some("secret"));
    assert_eq!(strip_provider_prefix("ollama-local:qwen3:8b"), "qwen3:8b");
    assert_eq!(
        strip_provider_prefix("llama-cpp:qwen2.5-coder:7b"),
        "qwen2.5-coder:7b"
    );
    assert_eq!(
        strip_provider_prefix("qwen2.5-coder:7b"),
        "qwen2.5-coder:7b"
    );
    assert_eq!(strip_provider_prefix("plain-model"), "plain-model");
    assert!(is_local_inference_provider("llama-cpp"));
    assert!(is_local_inference_provider("OLLAMA-LOCAL"));
    assert!(!is_local_inference_provider("openai"));
    assert!(!is_local_inference_provider("local"));

    let now = Instant::now();
    assert!(!is_entry_fresh(now, now));
    assert!(!is_entry_fresh(now + Duration::from_secs(1), now));
    assert!(is_entry_fresh(now, now + Duration::from_secs(1)));

    assert_eq!(auth_cache_fingerprint(None), None);
    assert_eq!(auth_cache_fingerprint(Some("local-no-key")), None);
    let fp_a = auth_cache_fingerprint(Some("key-a"));
    let fp_b = auth_cache_fingerprint(Some("key-b"));
    assert!(fp_a.is_some());
    assert_eq!(fp_a, auth_cache_fingerprint(Some(" key-a ")));
    assert_ne!(fp_a, fp_b);
}

#[test]
fn permitted_local_ip_and_dns_filter_enforce_local_and_metadata_rules() {
    use std::net::{IpAddr, SocketAddr};

    for ok_ip in [
        "127.0.0.1",
        "127.255.255.254",
        "10.0.0.1",
        "10.255.255.254",
        "172.16.0.1",
        "172.31.255.254",
        "192.168.0.1",
        "192.168.255.254",
        "100.64.0.1",
        "100.100.100.199",
        "100.100.100.201",
        "100.127.255.254",
        "::1",
        "fc00::1",
        "fd12::1",
        "fd00:ec2::255",
        "fd00:ec3::254",
        "fdff:ffff::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.5",
        "::ffff:172.16.0.1",
        "::ffff:192.168.1.1",
        "::ffff:100.64.0.1",
    ] {
        let ip: IpAddr = ok_ip.parse().expect("valid IP");
        assert!(is_permitted_local_ip(ip), "expected permitted IP {ok_ip}");
    }
    for bad_ip in [
        "9.255.255.255",
        "11.0.0.1",
        "126.255.255.255",
        "128.0.0.1",
        "172.15.255.255",
        "172.32.0.1",
        "192.167.255.255",
        "192.169.0.1",
        "100.63.255.255",
        "100.128.0.1",
        "101.64.0.1",
        "100.100.100.200",
        "169.254.169.254",
        "0.0.0.0",
        "8.8.8.8",
        "255.255.255.255",
        "fbff::1",
        "fe00::1",
        "fe80::1",
        "fd00:ec2::254",
        "::",
        "::2",
        "1::1",
        "0:0:0:0:1:ffff:7f00:1",
        "1::ffff:7f00:1",
        "::fffe:7f00:1",
        "2001:4860::1",
        "::ffff:100.100.100.200",
        "::ffff:169.254.169.254",
        "::ffff:8.8.8.8",
        "::ffff:0.0.0.0",
    ] {
        let ip: IpAddr = bad_ip.parse().expect("valid IP");
        assert!(!is_permitted_local_ip(ip), "must reject IP {bad_ip}");
    }

    assert!(is_plausible_context_length(1_024));
    assert!(is_plausible_context_length(10_000_000));
    assert!(!is_plausible_context_length(1_023));
    assert!(!is_plausible_context_length(10_000_001));
    assert!(!is_permitted_local_ipv4_bits(0x6464_64c8));
    assert!(is_permitted_local_ipv6_halves(0, 1));
    assert!(!is_permitted_local_ipv6_halves(
        0xfd00_0ec2_0000_0000,
        0x0254
    ));

    let mixed: Vec<SocketAddr> = vec![
        "169.254.169.254:80".parse().unwrap(),
        "8.8.8.8:80".parse().unwrap(),
        "127.0.0.1:8080".parse().unwrap(),
    ];
    let kept = filter_permitted_local_addrs(mixed).expect("loopback entry remains");
    assert_eq!(kept, vec!["127.0.0.1:8080".parse::<SocketAddr>().unwrap()]);

    let blocked: Vec<SocketAddr> = vec![
        "169.254.169.254:80".parse().unwrap(),
        "8.8.8.8:80".parse().unwrap(),
    ];
    assert!(filter_permitted_local_addrs(blocked).is_err());
}
