use super::guard::{
    extract_url_scheme, read_bounded_bytes, read_local_image_data_url,
    resolve_deepest_existing_ancestor, MAX_LOCAL_IMAGE_BYTES,
};
use super::*;
use crate::credential_guard::{CredentialGuard, ProtectedPaths};

const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

#[test]
fn local_image_limit_matches_the_documented_limit() {
    assert_eq!(MAX_LOCAL_IMAGE_BYTES, 20_971_520);
}

#[tokio::test]
async fn image_urls_that_are_empty_or_hold_control_characters_are_refused() {
    let backend = OpenAiVisionBackend::new("k".into(), "https://example.com/v1".into(), "m".into());
    for (url, reason) in [
        ("a\nb.png", "control characters"),
        (" ", "must not be empty"),
    ] {
        let err = backend.encode_image_if_local(url).await.unwrap_err();
        assert!(err.to_string().contains(reason), "{err}");
    }
}

#[test]
fn resolve_home_dir_uses_env_and_supports_tilde_and_unicode_filenames() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home_primary");
    let profile = tmp.path().join("home_profile");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(home.join("pic.png"), PNG_BYTES).unwrap();
    std::fs::write(home.join("a€.png"), PNG_BYTES).unwrap();

    let _gateway_lock = hermes_config::managed_gateway::test_lock::lock();
    let _lock = crate::test_env::lock_env();
    let _guard = tests::EnvGuard::clear(&["HOME", "USERPROFILE", "HERMES_HOME"]);
    std::env::set_var("HOME", &home);

    let resolved_home = resolve_home_dir();
    assert_eq!(resolved_home.as_deref(), Some(home.as_path()));
    let tilde_val = read_local_image_data_url(
        "~/pic.png",
        resolved_home.as_deref(),
        cfg!(windows),
        MAX_LOCAL_IMAGE_BYTES,
    )
    .expect("tilde image read must succeed");
    assert!(tilde_val["image_url"]["url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));

    let unicode_val = read_local_image_data_url(
        home.join("a€.png").to_str().unwrap(),
        resolved_home.as_deref(),
        true,
        MAX_LOCAL_IMAGE_BYTES,
    )
    .expect("valid UTF-8 4-byte stem must not panic or fail");
    assert!(unicode_val["image_url"]["url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));

    std::env::remove_var("HOME");
    std::env::set_var("USERPROFILE", &profile);
    assert_eq!(resolve_home_dir().as_deref(), Some(profile.as_path()));
}

#[test]
fn extract_url_scheme_validates_length_leading_alpha_and_allowed_bytes() {
    for (input, expected) in [
        ("ab:rest", Some("ab")),
        ("http://example.com", Some("http")),
        ("HTTPS://example.com", Some("HTTPS")),
        ("coap+tcp-1.0://host", Some("coap+tcp-1.0")),
        ("no-colon", None),
        (":rest", None),
        ("a:rest", None),
        (r"C:\pic.png", None),
        ("1a:rest", None),
        ("+a:rest", None),
        ("-a:rest", None),
        (".a:rest", None),
        ("ab_c:rest", None),
        ("a/b:rest", None),
        ("a€:rest", None),
        ("ab c:rest", None),
    ] {
        assert_eq!(extract_url_scheme(input), expected, "input={input:?}");
    }
}

#[test]
fn resolve_deepest_existing_ancestor_resolves_symlinked_and_protected_ancestors() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let ssh = home.join(".ssh");
    let hermes_home = home.join(".reformed-agent");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&ssh).unwrap();
    std::fs::create_dir_all(&hermes_home).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    let alias = work.join("ssh_alias");
    local_security_tests::create_dir_link(&ssh, &alias);

    let missing_via_link = alias.join("nested").join("secret.png");
    let resolved = resolve_deepest_existing_ancestor(&missing_via_link)
        .expect("existing symlinked ancestor must resolve");
    let expected = std::fs::canonicalize(&ssh)
        .unwrap()
        .join("nested")
        .join("secret.png");
    assert_eq!(resolved, expected);
    assert!(ProtectedPaths::with_roots(Some(&home), Some(&hermes_home)).contains(&resolved));
    assert!(CredentialGuard::new().check_read_access(&resolved).is_err());

    let missing_plain = work.join("missing_sub").join("pic.png");
    let plain_resolved = resolve_deepest_existing_ancestor(&missing_plain)
        .expect("existing plain ancestor must resolve");
    assert_eq!(
        plain_resolved,
        std::fs::canonicalize(&work)
            .unwrap()
            .join("missing_sub")
            .join("pic.png")
    );
}

#[test]
fn local_image_readers_allow_exact_byte_limit_and_reject_plus_one() {
    let limit = PNG_BYTES.len() as u64;
    let mut plus_one = PNG_BYTES.to_vec();
    plus_one.push(0);

    assert_eq!(
        read_bounded_bytes(std::io::Cursor::new(PNG_BYTES), limit, "exact.png").unwrap(),
        PNG_BYTES
    );
    let err = read_bounded_bytes(std::io::Cursor::new(&plus_one), limit, "over.png").unwrap_err();
    assert!(
        err.to_string()
            .contains(&format!("exceeds {limit}-byte limit")),
        "{err}"
    );

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let exact_file = tmp.path().join("exact.png");
    let over_file = tmp.path().join("over.png");
    std::fs::write(&exact_file, PNG_BYTES).unwrap();
    std::fs::write(&over_file, &plus_one).unwrap();

    let ok_val = read_local_image_data_url(
        exact_file.to_str().unwrap(),
        Some(&home),
        cfg!(windows),
        limit,
    )
    .expect("exact-limit local image must succeed");
    assert!(ok_val["image_url"]["url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));

    let over_err = read_local_image_data_url(
        over_file.to_str().unwrap(),
        Some(&home),
        cfg!(windows),
        limit,
    )
    .expect_err("limit + 1 local image must fail");
    assert!(
        over_err
            .to_string()
            .contains(&format!("exceeds {limit}-byte limit")),
        "{over_err}"
    );
}
