//! C2C-2 explicit STATE.md integrity, CAS, canonicalisation and untrusted-memory tests.

use std::fs;

use hermes_agent::explicit_state::{
    normalise_body, parse_verified_state_bytes, read_verified_state, render_untrusted_state_memory,
    state_file_path, write_state_cas, MAX_BODY_BYTES, MAX_FRONTMATTER_BYTES,
};

#[test]
fn state_file_path_validates_session_id_and_scopes_to_profile() {
    let dir = tempfile::tempdir().unwrap();
    let p = state_file_path(dir.path(), "sess_01-a.b").unwrap();
    assert!(
        p.ends_with("sessions/sess_01-a.b/STATE.md")
            || p.ends_with(r"sessions\sess_01-a.b\STATE.md")
    );

    for bad in ["", "../escape", "a/b", r"a\b", "bad space", &"x".repeat(65)] {
        assert!(
            state_file_path(dir.path(), bad).is_err(),
            "expected err for {bad:?}"
        );
    }
    assert_eq!(normalise_body(""), "");
    assert_eq!(normalise_body("\u{FEFF}a\r\nb\rc"), "a\nb\nc\n");
    assert_eq!(normalise_body("already\n"), "already\n");
}

#[test]
fn cas_write_read_and_untrusted_memory_framing_enforce_monotonic_integrity() {
    let dir = tempfile::tempdir().unwrap();
    let path = state_file_path(dir.path(), "sess-42").unwrap();

    assert!(write_state_cas(&path, "../bad", 1, 1, "x", None).is_err());
    assert!(write_state_cas(&path, "sess-42", 0, 1, "x", None).is_err());
    assert!(write_state_cas(
        &path,
        "sess-42",
        1,
        1,
        &"a".repeat(MAX_BODY_BYTES + 1),
        None
    )
    .is_err());

    let (doc1, dig1) =
        write_state_cas(&path, "sess-42", 1, 5, "## Objective\r\nShip C2C-2", None).unwrap();
    assert_eq!(doc1.revision, 1);
    assert_eq!(doc1.body, "## Objective\nShip C2C-2\n");

    // Duplicate create refused.
    assert!(write_state_cas(&path, "sess-42", 2, 6, "dup", None).is_err());

    // Non-monotonic revision refused.
    assert!(write_state_cas(&path, "sess-42", 1, 6, "same rev", Some((1, &dig1))).is_err());

    // Wrong CAS digest refused.
    assert!(write_state_cas(
        &path,
        "sess-42",
        2,
        6,
        "stale",
        Some((1, "0".repeat(64).as_str()))
    )
    .is_err());

    // Valid CAS update succeeds.
    let (doc2, dig2) = write_state_cas(
        &path,
        "sess-42",
        2,
        10,
        "## Objective\nVerified",
        Some((1, &dig1)),
    )
    .unwrap();
    assert_ne!(dig1, dig2);
    let (read_back, read_dig) = read_verified_state(&path, "sess-42").unwrap();
    assert_eq!(read_back, doc2);
    assert_eq!(read_dig, dig2);

    // Cross-session binding refused.
    assert!(read_verified_state(&path, "other-sess").is_err());

    // Tampered body refused.
    let mut raw = fs::read_to_string(&path).unwrap();
    raw.push_str("INJECTED\n");
    fs::write(&path, raw).unwrap();
    assert!(read_verified_state(&path, "sess-42").is_err());

    let framed = render_untrusted_state_memory(&doc2);
    assert!(framed.contains("UNTRUSTED HISTORICAL WORKING MEMORY"));
    assert!(framed.contains("## Objective\nVerified\n"));
}

#[test]
fn parser_rejects_bom_malformed_frontmatter_aliases_duplicates_and_bad_hashes() {
    assert!(parse_verified_state_bytes(&[0xEF, 0xBB, 0xBF, b'-'], "s").is_err());
    assert!(parse_verified_state_bytes(&[0xFF, 0xFE], "s").is_err());
    assert!(parse_verified_state_bytes(b"no-fence", "s").is_err());
    assert!(parse_verified_state_bytes(b"---\nschema_version: 1\n", "s").is_err());

    let big_body = format!(
        "---\nschema_version: 1\n---\n{}",
        "b".repeat(MAX_BODY_BYTES + 1)
    );
    assert!(parse_verified_state_bytes(big_body.as_bytes(), "s").is_err());

    let big_fm = format!("---\n{}\n---\n", "a: b\n".repeat(MAX_FRONTMATTER_BYTES / 4));
    assert!(parse_verified_state_bytes(big_fm.as_bytes(), "s").is_err());

    let cases = [
        "---\nschema_version: &a 1\n---\n",
        "---\nno_colon_here\n---\n",
        "---\nunknown_key: 1\n---\n",
        "---\nschema_version: nope\n---\n",
        "---\nschema_version: 2\nsession_id: s\nrevision: 1\ncurated_through_turn: 1\ncontent_sha256: 0000000000000000000000000000000000000000000000000000000000000000\n---\n",
        "---\nschema_version: 1\nschema_version: 1\n---\n",
        "---\nsession_id: s\nsession_id: s\n---\n",
        "---\nrevision: 1\nrevision: 2\n---\n",
        "---\nrevision: bad\n---\n",
        "---\nschema_version: 1\nsession_id: s\nrevision: 0\ncurated_through_turn: 1\ncontent_sha256: 0000000000000000000000000000000000000000000000000000000000000000\n---\n",
        "---\ncurated_through_turn: 1\ncurated_through_turn: 2\n---\n",
        "---\ncurated_through_turn: bad\n---\n",
        "---\ncontent_sha256: a\ncontent_sha256: b\n---\n",
        "---\nschema_version: 1\nsession_id: s\nrevision: 1\ncurated_through_turn: 1\ncontent_sha256: NOT_HEX\n---\n",
    ];
    for c in cases {
        assert!(
            parse_verified_state_bytes(c.as_bytes(), "s").is_err(),
            "case: {c}"
        );
    }

    // Blank lines inside frontmatter are ignored cleanly.
    let dir = tempfile::tempdir().unwrap();
    let p = state_file_path(dir.path(), "s").unwrap();
    let (doc, _) = write_state_cas(&p, "s", 1, 2, "body", None).unwrap();
    let with_blank = format!(
        "---\nschema_version: 1\n\nsession_id: \"s\"\nrevision: 1\ncurated_through_turn: 2\ncontent_sha256: \"{}\"\n---\n{}",
        doc.content_sha256, doc.body
    );
    let (parsed, _) = parse_verified_state_bytes(with_blank.as_bytes(), "s").unwrap();
    assert_eq!(parsed.revision, 1);

    #[cfg(unix)]
    {
        let link = dir.path().join("STATE.link.md");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        let err = read_verified_state(&link, "s").unwrap_err();
        assert!(err.contains("symlink"));
    }
}
