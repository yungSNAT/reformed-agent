use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use hermes_config::managed_policy::{ManagedPolicyError, PolicyFs};
use hermes_core::types::Skill;

use super::{
    canonicalize_commit_sha, canonicalize_repo_url, canonicalize_sha256, canonicalize_skill_id,
    canonicalize_subdir, default_skill_admission_policy_path, evaluate_admission,
    load_skill_admission_policy, load_skill_admission_policy_with, parse_skill_admission_policy,
    read_and_fingerprint_skill_dir, AdmissionCache, AdmissionDecision, AdmissionError,
    SkillSourceProvenance, VerifiedSkillBundle,
};
use crate::guard::{MAX_SINGLE_SKILL_FILE_BYTES, MAX_SKILL_FILE_COUNT};
use crate::store::{FileSkillStore, SkillStore};

struct FakeFs(Result<Option<Vec<u8>>, ManagedPolicyError>);

impl PolicyFs for FakeFs {
    fn verify_and_read(
        &self,
        _path: &Path,
        _max_bytes: u64,
    ) -> Result<Option<Vec<u8>>, ManagedPolicyError> {
        self.0.clone()
    }
}

const COMMIT_A: &str = "0123456789abcdef0123456789abcdef01234567";
const COMMIT_B: &str = "fedcba9876543210fedcba9876543210fedcba98";

#[test]
fn canonicalisers_reject_traversal_encodings_control_chars_and_non_https() {
    assert_eq!(
        canonicalize_skill_id("  My-Skill_1.0 ").unwrap(),
        "my-skill_1.0"
    );
    for bad in [
        "",
        ".",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        "bad skill",
        &"a".repeat(200),
    ] {
        assert!(canonicalize_skill_id(bad).is_err(), "{bad}");
    }

    assert_eq!(
        canonicalize_repo_url("https://GitHub.com/Org/Repo.git/").unwrap(),
        "https://github.com/org/repo"
    );
    assert_eq!(
        canonicalize_repo_url("https://git.example.org/Org/Repo.git").unwrap(),
        "https://git.example.org/Org/Repo.git"
    );
    for bad in [
        "http://github.com/org/repo",
        "https://user@github.com/org/repo",
        "https://github.com:443/org/repo",
        "https://github.com./org/repo",
        "https://%67ithub.com/org/repo",
        "https://github.com/org/%2e%2e/repo",
        "https://github.com/org/repo?x=1",
        "https://github.com/org/repo#frag",
        "https://github.com",
        "https://github.com/org/../repo",
        "https://github.com/org//repo",
        "https://github.com/org/repo\0x",
    ] {
        assert!(canonicalize_repo_url(bad).is_err(), "{bad}");
    }

    assert_eq!(
        canonicalize_commit_sha(&COMMIT_A.to_uppercase()).unwrap(),
        COMMIT_A
    );
    assert!(canonicalize_commit_sha("abc123").is_err());
    assert!(canonicalize_commit_sha(&"z".repeat(40)).is_err());

    let sha = "a".repeat(64);
    assert_eq!(canonicalize_sha256(&sha.to_uppercase()).unwrap(), sha);
    assert!(canonicalize_sha256("short").is_err());

    assert_eq!(
        canonicalize_subdir("skills/tax/au/").unwrap(),
        "skills/tax/au"
    );
    for bad in [
        "", "/abs", "a\\b", "C:drive", "a/../b", "a//b", ".", "a/\0b", "a/bad?", "a/dot.",
    ] {
        assert!(canonicalize_subdir(bad).is_err(), "{bad}");
    }
}

#[test]
fn policy_loader_distinguishes_absent_from_malformed_or_untrusted() {
    let p = Path::new("/etc/reformed-agent/skill-admission.json");
    assert!(load_skill_admission_policy_with(p, &FakeFs(Ok(None)))
        .unwrap()
        .is_none());
    assert!(matches!(
        load_skill_admission_policy_with(
            p,
            &FakeFs(Err(ManagedPolicyError::UntrustedLocation("bad".into())))
        ),
        Err(AdmissionError::PolicyLoad(_))
    ));
    assert!(matches!(
        load_skill_admission_policy_with(p, &FakeFs(Ok(Some(vec![0xff, 0xfe])))),
        Err(AdmissionError::InvalidPolicy(_))
    ));

    for bad_json in [
        r#"{"schema_version":1,"schema_version":1}"#,
        r#"{"schema_version":2}"#,
        r#"{"schema_version":1,"unknown":true}"#,
        r#"{"schema_version":1,"pins":[{"skill_id":"a","content_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},{"skill_id":"A","content_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}"#,
        r#"{"schema_version":1,"revocations":[{"skill_id":"a","reason":"   "}]}"#,
        r#"{"schema_version":1,"revocations":[{"reason":"missing target"}]}"#,
    ] {
        assert!(
            parse_skill_admission_policy(bad_json).is_err(),
            "{bad_json}"
        );
    }

    assert!(default_skill_admission_policy_path()
        .unwrap()
        .ends_with("skill-admission.json"));
    let _ = load_skill_admission_policy();
}

#[test]
fn admission_enforces_revocations_provenance_cache_keys_and_immutability() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sub = dir.path().join("prompts");
    fs::create_dir_all(&sub).expect("mkdir");
    fs::write(dir.path().join("SKILL.md"), "# Safe skill\n").expect("write");
    fs::write(sub.join("helper.txt"), "helper").expect("write helper");

    let bundle = read_and_fingerprint_skill_dir(dir.path()).expect("fingerprint");
    assert_eq!(bundle.files().len(), 2);
    assert_eq!(bundle.file_bytes("SKILL.md"), Some(&b"# Safe skill\n"[..]));
    assert_eq!(bundle.content_sha256().len(), 64);

    let prov = SkillSourceProvenance {
        repo_url: Some("https://github.com/org/skills.git".into()),
        commit_sha: Some(COMMIT_A.into()),
        subdir: Some("skills/safe".into()),
    };

    assert_eq!(
        evaluate_admission(None, "safe-skill", Some(&prov), &bundle).unwrap(),
        AdmissionDecision::AllowedNoPolicy
    );

    let pin_json = format!(
        r#"{{"schema_version":1,"require_pinned":true,"pins":[{{"skill_id":"safe-skill","repo_url":"https://github.com/org/skills","commit_sha":"{COMMIT_A}","subdir":"skills/safe","content_sha256":"{}"}}]}}"#,
        bundle.content_sha256()
    );
    let policy = parse_skill_admission_policy(&pin_json).expect("policy");
    assert_eq!(policy.schema_version(), 1);
    assert!(policy.require_pinned());
    assert_eq!(policy.pins().len(), 1);
    assert!(policy.revocations().is_empty());
    assert_eq!(policy.policy_sha256().len(), 64);

    assert_eq!(
        evaluate_admission(Some(&policy), "safe-skill", Some(&prov), &bundle).unwrap(),
        AdmissionDecision::AllowedPinned
    );
    assert!(matches!(
        evaluate_admission(Some(&policy), "other-skill", Some(&prov), &bundle),
        Err(AdmissionError::UnpinnedSkill(_))
    ));

    let mut wrong_files = BTreeMap::new();
    wrong_files.insert("SKILL.md".into(), b"tampered".to_vec());
    let wrong_bundle = VerifiedSkillBundle::from_files_for_test(wrong_files);
    assert!(matches!(
        evaluate_admission(Some(&policy), "safe-skill", Some(&prov), &wrong_bundle),
        Err(AdmissionError::PinMismatch(_))
    ));
    let wrong_repo = SkillSourceProvenance {
        repo_url: Some("https://github.com/other/repo".into()),
        ..prov.clone()
    };
    assert!(matches!(
        evaluate_admission(Some(&policy), "safe-skill", Some(&wrong_repo), &bundle),
        Err(AdmissionError::PinMismatch(_))
    ));
    let wrong_commit = SkillSourceProvenance {
        commit_sha: Some(COMMIT_B.into()),
        ..prov.clone()
    };
    assert!(matches!(
        evaluate_admission(Some(&policy), "safe-skill", Some(&wrong_commit), &bundle),
        Err(AdmissionError::PinMismatch(_))
    ));
    let wrong_subdir = SkillSourceProvenance {
        subdir: Some("other/dir".into()),
        ..prov.clone()
    };
    assert!(matches!(
        evaluate_admission(Some(&policy), "safe-skill", Some(&wrong_subdir), &bundle),
        Err(AdmissionError::PinMismatch(_))
    ));

    // Cache keyed by full provenance: different repo/commit cannot reuse cached hit, and repo/commit revocations fail closed when provenance is missing.
    let mut cache = AdmissionCache::new();
    let repo_rev_json = r#"{"schema_version":1,"require_pinned":false,"revocations":[{"repo_url":"https://github.com/evil/repo","reason":"malicious"}]}"#;
    let repo_rev_policy = parse_skill_admission_policy(repo_rev_json).unwrap();
    assert_eq!(
        cache
            .evaluate_cached(Some(&repo_rev_policy), "safe-skill", Some(&prov), &bundle)
            .unwrap(),
        AdmissionDecision::AllowedUnpinned
    );
    assert_eq!(
        cache
            .evaluate_cached(Some(&repo_rev_policy), "safe-skill", Some(&prov), &bundle)
            .unwrap(),
        AdmissionDecision::AllowedUnpinned
    );
    let evil_prov = SkillSourceProvenance {
        repo_url: Some("https://github.com/evil/repo".into()),
        ..prov.clone()
    };
    assert!(matches!(
        cache.evaluate_cached(
            Some(&repo_rev_policy),
            "safe-skill",
            Some(&evil_prov),
            &bundle
        ),
        Err(AdmissionError::Revoked { .. })
    ));
    assert!(matches!(
        evaluate_admission(Some(&repo_rev_policy), "safe-skill", None, &bundle),
        Err(AdmissionError::UnverifiableProvenance(_))
    ));

    let commit_rev_policy = parse_skill_admission_policy(&format!(
        r#"{{"schema_version":1,"require_pinned":false,"revocations":[{{"commit_sha":"{COMMIT_B}","reason":"bad commit"}}]}}"#
    ))
    .unwrap();
    assert!(matches!(
        evaluate_admission(Some(&commit_rev_policy), "safe-skill", None, &bundle),
        Err(AdmissionError::UnverifiableProvenance(_))
    ));

    // Policy change invalidates cache and revokes matching pin.
    let revoked_json = format!(
        r#"{{"schema_version":1,"require_pinned":false,"pins":[{{"skill_id":"safe-skill","content_sha256":"{}"}}],"revocations":[{{"content_sha256":"{}","reason":"CVE-2026-0001"}}]}}"#,
        bundle.content_sha256(),
        bundle.content_sha256()
    );
    let revoked_policy = parse_skill_admission_policy(&revoked_json).unwrap();
    assert!(matches!(
        cache.evaluate_cached(Some(&revoked_policy), "safe-skill", Some(&prov), &bundle),
        Err(AdmissionError::Revoked { .. })
    ));
}

#[tokio::test]
async fn file_skill_store_enforces_admission_policy_at_load_boundary() {
    let root = tempfile::tempdir().unwrap();
    let store = FileSkillStore::new(root.path().to_path_buf());
    let skill = Skill {
        name: "audit-skill".into(),
        content: "# Audit skill\nSafe body.".into(),
        category: None,
        description: Some("desc".into()),
    };
    store.save(&skill).await.expect("save skill");

    let bundle = read_and_fingerprint_skill_dir(&root.path().join("audit-skill")).unwrap();
    let pinned = parse_skill_admission_policy(&format!(
        r#"{{"schema_version":1,"require_pinned":true,"pins":[{{"skill_id":"audit-skill","repo_url":"https://github.com/org/skills","commit_sha":"{COMMIT_A}","content_sha256":"{}"}}]}}"#,
        bundle.content_sha256()
    ))
    .unwrap();
    let ok_store = FileSkillStore::new(root.path().to_path_buf())
        .with_admission_policy_result(Ok(Some(pinned)));
    let prov = SkillSourceProvenance {
        repo_url: Some("https://github.com/org/skills".into()),
        commit_sha: Some(COMMIT_A.into()),
        subdir: None,
    };
    assert_eq!(
        ok_store
            .load_with_provenance("audit-skill", Some(&prov))
            .await
            .unwrap()
            .unwrap()
            .name,
        "audit-skill"
    );
    assert!(ok_store.load("audit-skill").await.is_err());

    let revoked = parse_skill_admission_policy(
        r#"{"schema_version":1,"revocations":[{"skill_id":"audit-skill","reason":"revoked"}]}"#,
    )
    .unwrap();
    let rev_store = FileSkillStore::new(root.path().to_path_buf())
        .with_admission_policy_result(Ok(Some(revoked)));
    assert!(rev_store.load("audit-skill").await.is_err());

    let err_store = FileSkillStore::new(root.path().to_path_buf())
        .with_admission_policy_result(Err(AdmissionError::PolicyLoad("untrusted".into())));
    assert!(err_store.load("audit-skill").await.is_err());
}

#[test]
fn fingerprint_rejects_unsafe_files_git_dirs_and_budget_overflow() {
    let empty = tempfile::tempdir().unwrap();
    assert!(matches!(
        read_and_fingerprint_skill_dir(empty.path()),
        Err(AdmissionError::InvalidInput(_))
    ));

    let file_not_dir = empty.path().join("f.txt");
    fs::write(&file_not_dir, "x").unwrap();
    assert!(matches!(
        read_and_fingerprint_skill_dir(&file_not_dir),
        Err(AdmissionError::UnsafeFile(_))
    ));

    let with_git = tempfile::tempdir().unwrap();
    fs::create_dir_all(with_git.path().join(".git")).unwrap();
    fs::write(with_git.path().join("SKILL.md"), "x").unwrap();
    assert!(matches!(
        read_and_fingerprint_skill_dir(with_git.path()),
        Err(AdmissionError::UnsafeFile(_))
    ));

    let oversized = tempfile::tempdir().unwrap();
    fs::write(
        oversized.path().join("big.bin"),
        vec![0u8; MAX_SINGLE_SKILL_FILE_BYTES + 1],
    )
    .unwrap();
    assert!(matches!(
        read_and_fingerprint_skill_dir(oversized.path()),
        Err(AdmissionError::BudgetExceeded(_))
    ));

    let too_many = tempfile::tempdir().unwrap();
    for i in 0..=MAX_SKILL_FILE_COUNT {
        fs::write(too_many.path().join(format!("f{i}.txt")), "x").unwrap();
    }
    assert!(matches!(
        read_and_fingerprint_skill_dir(too_many.path()),
        Err(AdmissionError::BudgetExceeded(_))
    ));

    #[cfg(unix)]
    {
        let sym_dir = tempfile::tempdir().unwrap();
        let target = sym_dir.path().join("SKILL.md");
        fs::write(&target, "hi").unwrap();
        std::os::unix::fs::symlink(&target, sym_dir.path().join("link.md")).unwrap();
        assert!(matches!(
            read_and_fingerprint_skill_dir(sym_dir.path()),
            Err(AdmissionError::UnsafeFile(_))
        ));
    }

    for err in [
        AdmissionError::PolicyLoad("a".into()),
        AdmissionError::InvalidPolicy("b".into()),
        AdmissionError::InvalidInput("c".into()),
        AdmissionError::UnsafeFile("d".into()),
        AdmissionError::BudgetExceeded("e".into()),
        AdmissionError::from(std::io::Error::new(std::io::ErrorKind::NotFound, "f")),
        AdmissionError::Revoked { reason: "g".into() },
        AdmissionError::UnverifiableProvenance("h".into()),
        AdmissionError::PinMismatch("i".into()),
        AdmissionError::UnpinnedSkill("j".into()),
    ] {
        assert!(!err.to_string().is_empty());
    }
}
