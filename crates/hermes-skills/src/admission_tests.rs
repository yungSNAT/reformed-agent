use std::fs;
use std::path::Path;

use hermes_config::managed_policy::{ManagedPolicyError, PolicyFs};

use super::{
    canonicalize_commit_sha, canonicalize_repo_url, canonicalize_sha256, canonicalize_skill_id,
    canonicalize_subdir, default_skill_admission_policy_path, evaluate_admission,
    load_skill_admission_policy, load_skill_admission_policy_with, parse_skill_admission_policy,
    read_and_fingerprint_skill_dir, AdmissionCache, AdmissionDecision, AdmissionError,
    SkillSourceProvenance,
};
use crate::guard::{MAX_SINGLE_SKILL_FILE_BYTES, MAX_SKILL_FILE_COUNT};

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
fn canonicalisers_accept_valid_inputs_and_reject_traversal_or_non_https() {
    assert_eq!(
        canonicalize_skill_id("  My-Skill_1.0 ").unwrap(),
        "my-skill_1.0"
    );
    for bad in [
        "",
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
        "https://github.com/Org/Repo"
    );
    for bad in [
        "http://github.com/org/repo",
        "https://user@github.com/org/repo",
        "https://github.com:443/org/repo",
        "https://github.com/org/repo?x=1",
        "https://github.com/org/repo#frag",
        "https://github.com",
        "https://../org/repo",
        "https://github.com/org/../repo",
        "https://github.com/org//repo",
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
    for bad in ["", "/abs", "a\\b", "C:drive", "a/../b", "a//b", "."] {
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
fn fingerprint_and_admission_enforce_revocation_precedence_pins_and_cache_revalidation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sub = dir.path().join("prompts");
    fs::create_dir_all(&sub).expect("mkdir");
    fs::write(dir.path().join("SKILL.md"), "# Safe skill\n").expect("write");
    fs::write(sub.join("helper.txt"), "helper").expect("write helper");

    let bundle = read_and_fingerprint_skill_dir(dir.path()).expect("fingerprint");
    assert_eq!(bundle.files.len(), 2);
    assert_eq!(bundle.files["SKILL.md"], b"# Safe skill\n");
    assert_eq!(bundle.content_sha256.len(), 64);

    let prov = SkillSourceProvenance {
        repo_url: Some("https://github.com/org/skills.git".into()),
        commit_sha: Some(COMMIT_A.into()),
        subdir: Some("skills/safe".into()),
    };

    // Absent policy allows.
    assert_eq!(
        evaluate_admission(None, "safe-skill", Some(&prov), &bundle).unwrap(),
        AdmissionDecision::AllowedNoPolicy
    );

    // Matching pin allows; mismatched hash/repo/commit/subdir fail closed.
    let pin_json = format!(
        r#"{{"schema_version":1,"require_pinned":true,"pins":[{{"skill_id":"safe-skill","repo_url":"https://github.com/org/skills","commit_sha":"{COMMIT_A}","subdir":"skills/safe","content_sha256":"{}"}}]}}"#,
        bundle.content_sha256
    );
    let policy = parse_skill_admission_policy(&pin_json).expect("policy");
    assert_eq!(
        evaluate_admission(Some(&policy), "safe-skill", Some(&prov), &bundle).unwrap(),
        AdmissionDecision::AllowedPinned
    );
    assert!(matches!(
        evaluate_admission(Some(&policy), "other-skill", Some(&prov), &bundle),
        Err(AdmissionError::UnpinnedSkill(_))
    ));

    let mut wrong_bundle = bundle.clone();
    wrong_bundle.content_sha256 = "b".repeat(64);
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

    // Cache hit, then policy change with revocation unconditionally overrides matching pin!
    let mut cache = AdmissionCache::new();
    assert_eq!(
        cache
            .evaluate_cached(Some(&policy), "safe-skill", Some(&prov), &bundle)
            .unwrap(),
        AdmissionDecision::AllowedPinned
    );
    assert_eq!(
        cache
            .evaluate_cached(Some(&policy), "safe-skill", Some(&prov), &bundle)
            .unwrap(),
        AdmissionDecision::AllowedPinned
    );

    let revoked_json = format!(
        r#"{{"schema_version":1,"require_pinned":false,"pins":[{{"skill_id":"safe-skill","content_sha256":"{}"}}],"revocations":[{{"content_sha256":"{}","reason":"CVE-2026-0001"}}]}}"#,
        bundle.content_sha256, bundle.content_sha256
    );
    let revoked_policy = parse_skill_admission_policy(&revoked_json).expect("revoked policy");
    let err = cache
        .evaluate_cached(Some(&revoked_policy), "safe-skill", Some(&prov), &bundle)
        .expect_err("revocation must override pin and invalidate cache");
    assert!(matches!(err, AdmissionError::Revoked { .. }));

    // Unpinned allowed when require_pinned = false and not revoked.
    let permissive =
        parse_skill_admission_policy(r#"{"schema_version":1,"require_pinned":false}"#).unwrap();
    assert_eq!(
        evaluate_admission(Some(&permissive), "unpinned-skill", None, &bundle).unwrap(),
        AdmissionDecision::AllowedUnpinned
    );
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
        AdmissionError::PinMismatch("h".into()),
        AdmissionError::UnpinnedSkill("i".into()),
    ] {
        assert!(!err.to_string().is_empty());
    }
}
