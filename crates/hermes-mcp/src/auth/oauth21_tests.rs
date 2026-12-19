use reqwest::Url;

use super::origin::normalized_issuer_string;
use super::origin::validate_oauth_endpoint_for_server;
use super::origin::validate_oauth_issuer_for_server;
use super::pkce::decode_sha256_hex;
use super::*;

#[test]
fn pkce_matches_rfc7636_appendix_b_and_enforces_boundaries() {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    let pair = PkcePair::from_verifier(verifier).expect("RFC 7636 vector valid");
    assert_eq!(pair.verifier(), verifier);
    assert_eq!(pair.challenge(), expected);
    assert_eq!(pair.challenge_method(), PKCE_CHALLENGE_METHOD);
    assert_eq!(
        compute_s256_challenge(verifier).expect("compute S256"),
        expected
    );

    let debug_str = format!("{pair:?}");
    assert!(!debug_str.contains(verifier), "{debug_str}");
    assert!(debug_str.contains(expected), "{debug_str}");
    assert!(debug_str.contains("[REDACTED]"), "{debug_str}");

    let min_ok = format!("{}~._-", "a".repeat(PKCE_VERIFIER_MIN_LEN - 4));
    assert!(validate_pkce_verifier(&min_ok).is_ok());
    assert!(validate_pkce_verifier(&"Z".repeat(PKCE_VERIFIER_MAX_LEN)).is_ok());

    for bad in [
        "a".repeat(PKCE_VERIFIER_MIN_LEN - 1),
        "a".repeat(PKCE_VERIFIER_MAX_LEN + 1),
        format!("{}+", "a".repeat(PKCE_VERIFIER_MIN_LEN - 1)),
        format!("{}/", "a".repeat(PKCE_VERIFIER_MIN_LEN - 1)),
        format!("{}=", "a".repeat(PKCE_VERIFIER_MIN_LEN - 1)),
        format!("{} ", "a".repeat(PKCE_VERIFIER_MIN_LEN - 1)),
    ] {
        assert!(validate_pkce_verifier(&bad).is_err(), "must reject {bad:?}");
    }
}

#[test]
fn pkce_generation_and_hex_decoding_produce_valid_entropy_and_reject_bad_hex() {
    let gen1 = PkcePair::generate();
    let gen2 = PkcePair::generate();
    assert_ne!(gen1.verifier(), gen2.verifier());
    assert_eq!(gen1.verifier().len(), 43);
    assert_eq!(
        compute_s256_challenge(gen1.verifier()).expect("recompute generated challenge"),
        gen1.challenge()
    );
    let s1 = generate_oauth_state();
    let s2 = generate_oauth_state();
    assert_ne!(s1, s2);
    assert_eq!(s1.len(), 43);

    let valid = "0123456789abcdefABCDEF0123456789abcdef0123456789abcdef0123456789";
    let bytes = decode_sha256_hex(valid).expect("decode valid sha256 hex");
    assert_eq!(bytes[0], 0x01);
    assert_eq!(bytes[7], 0xef);
    assert_eq!(bytes[8], 0xab);

    assert!(decode_sha256_hex("abcd").is_err());
    assert!(decode_sha256_hex(&format!("g{}", "0".repeat(63))).is_err());
    assert!(decode_sha256_hex(&format!("0g{}", "0".repeat(62))).is_err());
}

#[test]
fn server_origin_normalizes_scheme_host_port_and_rejects_invalid_urls() {
    let o1 = ServerOrigin::from_url("https://Example.COM:443/mcp/v1").expect("parse origin 1");
    let o2 = ServerOrigin::from_url("https://example.com./other").expect("parse origin 2");
    assert_eq!(o1, o2);
    assert_eq!(o1.scheme(), "https");
    assert_eq!(o1.host(), "example.com");
    assert_eq!(o1.effective_port(), 443);
    assert!(!o1.is_loopback());
    assert_eq!(o1.as_origin_string(), "https://example.com");
    assert!(o1.matches_url("https://EXAMPLE.COM/another"));
    assert!(!o1.matches_url("https://example.com:8443/another"));
    assert!(!o1.matches_url("not-a-url"));

    let custom_port =
        ServerOrigin::from_url("https://example.com:8443/mcp").expect("parse custom port");
    assert_eq!(custom_port.as_origin_string(), "https://example.com:8443");
    assert_ne!(o1, custom_port);

    let lb4 = ServerOrigin::from_url("http://127.0.0.1:80/mcp").expect("parse loopback v4");
    assert!(lb4.is_loopback());
    assert_eq!(lb4.as_origin_string(), "http://127.0.0.1");
    assert!(lb4.matches_url("http://127.0.0.1/other"));

    let lb6 = ServerOrigin::from_url("http://[0:0:0:0:0:0:0:1]:8080/mcp").expect("parse v6");
    assert!(lb6.is_loopback());
    assert_eq!(lb6.as_origin_string(), "http://[::1]:8080");
    assert!(lb6.matches_url("http://[::1]:8080/x"));

    for bad in [
        "http://example.com/mcp",
        "https://./mcp",
        "not-a-url",
        &format!("https://{}:{}@example.com/mcp", "u", "p"),
    ] {
        assert!(ServerOrigin::from_url(bad).is_err(), "must reject {bad}");
    }
    let mailto = Url::parse("mailto:user@example.com").expect("parse mailto");
    assert!(ServerOrigin::from_parsed(&mailto).is_err());
    let custom = Url::parse("custom://example.com/path").expect("parse custom scheme");
    assert!(ServerOrigin::from_parsed(&custom).is_err());
}

fn sample_origin_grant() -> OriginBoundOAuthGrant {
    let mut grant = OriginBoundOAuthGrant::new("https://mcp.example.com/v1", "tok-secret-1")
        .expect("create sample grant");
    grant.refresh_token = Some("ref-secret-2".to_string());
    grant.expires_at_unix = Some(1_000);
    grant.issuer = Some("https://auth.example.com/tenant".to_string());
    grant.token_endpoint = Some("https://auth.example.com/tenant/token".to_string());
    grant
}

#[test]
fn origin_bound_grant_validates_binding_expiry_and_redacts_debug() {
    let grant = sample_origin_grant();
    let debug_str = format!("{grant:?}");
    assert!(!debug_str.contains("tok-secret-1"), "{debug_str}");
    assert!(!debug_str.contains("ref-secret-2"), "{debug_str}");
    assert!(debug_str.contains("[REDACTED]"), "{debug_str}");

    assert!(!grant.is_expired_at(939, 60));
    assert!(grant.is_expired_at(940, 60));
    assert!(grant.is_expired_at(u64::MAX, 60));

    assert_eq!(
        grant
            .token_for_server_url("https://MCP.EXAMPLE.COM:443/v2", 939, 60)
            .expect("origin-matched valid token"),
        "tok-secret-1"
    );
    assert!(grant
        .token_for_server_url("https://mcp.example.com/v2", 940, 60)
        .is_err());

    for wrong_server in [
        "https://evil.example.com/v1",
        "https://mcp.example.com:8443/v1",
        "http://127.0.0.1:8080/v1",
        "not-a-url",
    ] {
        assert!(grant.validate_for_server_url(wrong_server).is_err());
    }
}

#[test]
fn origin_bound_grant_rejects_malformed_tokens_and_ssrf_metadata() {
    let grant = sample_origin_grant();
    assert!(OriginBoundOAuthGrant::new("https://mcp.example.com", "").is_err());
    assert!(OriginBoundOAuthGrant::new("https://mcp.example.com", "bad token").is_err());
    assert!(OriginBoundOAuthGrant::new("https://mcp.example.com", "bad\ntok").is_err());
    assert!(OriginBoundOAuthGrant::new(
        "https://mcp.example.com",
        "a".repeat(MAX_OAUTH_TOKEN_LEN + 1)
    )
    .is_err());
    assert!(
        OriginBoundOAuthGrant::new("https://mcp.example.com", "a".repeat(MAX_OAUTH_TOKEN_LEN))
            .is_ok()
    );

    let mut bad_refresh = grant.clone();
    bad_refresh.refresh_token = Some("bad refresh".to_string());
    assert!(bad_refresh
        .validate_for_server_url("https://mcp.example.com/v1")
        .is_err());

    for bad_token_type in ["", "   ", "Bearer extra", "Bearer\r\n"] {
        let mut candidate = grant.clone();
        candidate.token_type = bad_token_type.to_string();
        assert!(candidate
            .validate_for_server_url("https://mcp.example.com/v1")
            .is_err());
    }

    let mut bad_issuer = grant.clone();
    bad_issuer.issuer = Some("http://127.0.0.1:8080".to_string());
    assert!(bad_issuer
        .validate_for_server_url("https://mcp.example.com/v1")
        .is_err());

    let mut bad_endpoint = grant;
    bad_endpoint.token_endpoint = Some("https://169.254.169.254/token".to_string());
    assert!(bad_endpoint
        .validate_for_server_url("https://mcp.example.com/v1")
        .is_err());
}

#[test]
fn oauth_endpoint_and_issuer_helpers_enforce_ssrf_and_rfc8414_rules() {
    let public_server = Url::parse("https://mcp.example.com/api").expect("parse public server");
    let loopback_server = Url::parse("http://127.0.0.1:8080/api").expect("parse loopback server");

    assert!(validate_oauth_endpoint_for_server(
        "http://127.0.0.1:9000/token",
        &loopback_server,
        "token"
    )
    .is_ok());
    assert!(validate_oauth_endpoint_for_server(
        "http://127.0.0.1:9000/token",
        &public_server,
        "token"
    )
    .is_err());
    assert!(validate_oauth_endpoint_for_server(
        "https://auth.example.com/token#frag",
        &public_server,
        "token"
    )
    .is_err());
    assert!(validate_oauth_endpoint_for_server("not-a-url", &public_server, "token").is_err());
    assert!(validate_oauth_issuer_for_server(
        "https://auth.example.com/tenant?x=1",
        &public_server
    )
    .is_err());

    let root_iss = Url::parse("https://AUTH.EXAMPLE.COM:443/").expect("parse root issuer");
    assert_eq!(
        normalized_issuer_string(&root_iss).expect("normalize root issuer"),
        "https://auth.example.com"
    );
    let path_iss = Url::parse("https://auth.example.com/tenant/").expect("parse path issuer");
    assert_eq!(
        normalized_issuer_string(&path_iss).expect("normalize path issuer"),
        "https://auth.example.com/tenant"
    );
}
