// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Cross-platform integration tests for `skills audit` and `skills quality`
//! hoisted regex compilation, bounded reads, UTF-8 handling, links and what the
//! audit reports when it cannot read a file.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

const MAX_SCAN_BYTES: usize = hermes_skills::MAX_SINGLE_SKILL_FILE_BYTES;

const EXPECTED_AUDIT_FINDINGS: &[(&str, &str)] = &[
    ("[CRIT]", "Shell command injection (destructive command)"),
    ("[CRIT]", "Fork bomb pattern"),
    ("[CRIT]", "Privilege escalation attempt"),
    ("[CRIT]", "PATH environment manipulation"),
    ("[CRIT]", "Overly permissive file permissions"),
    ("[CRIT]", "Dynamic code evaluation (eval)"),
    ("[CRIT]", "Dynamic code execution (exec)"),
    ("[CRIT]", "Subprocess execution"),
    ("[CRIT]", "Path traversal (../)"),
    ("[WARN]", "Internal network URL (127.0.0.1)"),
    ("[WARN]", "Internal network URL (localhost)"),
    ("[WARN]", "Internal network URL (10.x.x.x)"),
    ("[WARN]", "Internal network URL (192.168.x.x)"),
    ("[WARN]", "Internal network URL (0.0.0.0)"),
    ("[WARN]", "Internal network URL (::1)"),
    ("[CRIT]", "Hardcoded password"),
    ("[CRIT]", "Hardcoded API key"),
    ("[CRIT]", "Hardcoded secret"),
    ("[CRIT]", "Exposed API key (sk-...)"),
    ("[CRIT]", "Exposed GitHub PAT"),
    ("[WARN]", "Base64 decode invocation (potential obfuscation)"),
    (
        "[WARN]",
        "Long base64-encoded content (potential obfuscation)",
    ),
];

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvRestore(Vec<(&'static str, Option<OsString>)>);

impl EnvRestore {
    fn set(pairs: &[(&'static str, OsString)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for (key, value) in pairs {
            saved.push((*key, std::env::var_os(key)));
            std::env::set_var(key, value);
        }
        Self(saved)
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (key, previous) in self.0.drain(..).rev() {
            match previous {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn resolve_llvm_profile_file(profile: OsString) -> OsString {
    if profile.to_str().is_some_and(|s| s.starts_with("%t")) {
        return profile;
    }
    std::path::absolute(&profile)
        .map(PathBuf::into_os_string)
        .unwrap_or(profile)
}

fn run_skills_subcommand(home: &Path, subcommand: &str) -> String {
    let managed = home.join("managed");
    fs::create_dir_all(&managed).expect("create managed config directory");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_reformed"));
    cmd.env_clear()
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("HERMES_HOME", home)
        .env("HERMES_MANAGED_DIR", &managed)
        .env("HERMES_BUNDLED_SKILLS", home.join("bundled"))
        .env("HERMES_OPTIONAL_SKILLS", home.join("optional"))
        .env("HERMES_SKILLS_EXECUTION_TIER", "open")
        .env("HERMES_SKILLS_TIER_BYPASS", "1")
        .args(["skills", subcommand]);
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", resolve_llvm_profile_file(profile));
    }
    for key in [
        "SystemRoot",
        "SYSTEMROOT",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let output = cmd.output().expect("spawn reformed skills command");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 stderr");
    assert!(
        output.status.success(),
        "reformed skills {subcommand} failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    exercise_in_process(home, &managed, subcommand);
    stdout
}

fn exercise_in_process(home: &Path, managed: &Path, subcommand: &str) {
    let _guard = env_lock().lock().expect("acquire env lock");
    let _restore = EnvRestore::set(&[
        ("HERMES_HOME", home.as_os_str().to_os_string()),
        ("HERMES_MANAGED_DIR", managed.as_os_str().to_os_string()),
        ("HERMES_SKILLS_EXECUTION_TIER", OsString::from("open")),
        ("HERMES_SKILLS_TIER_BYPASS", OsString::from("1")),
    ]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime");
    let result = runtime.block_on(hermes_cli::commands::handle_cli_skills(
        Some(subcommand.to_string()),
        None,
        None,
        false,
        false,
        false,
    ));
    assert!(
        result.is_ok(),
        "in-process handle_cli_skills({subcommand}) failed: {result:?}"
    );
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create fixture parent directories");
    }
    fs::write(path, bytes).expect("write fixture file");
}

fn assert_contains_all(output: &str, needles: &[&str]) {
    for needle in needles {
        assert!(
            output.contains(needle),
            "expected output to contain {needle:?}:\n{output}"
        );
    }
}

fn assert_row_contains(output: &str, prefix: &str, needles: &[&str]) {
    let row = output
        .lines()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("missing row starting with {prefix:?} in:\n{output}"));
    for needle in needles {
        assert!(
            row.contains(needle),
            "expected row for {prefix:?} to contain {needle:?}, got: {row}"
        );
    }
}

fn create_dir_link(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("create unix directory symlink");
    #[cfg(windows)]
    {
        use hermes_core::subprocess::CommandNoWindowExt;
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let cmd_exe = Path::new(&sys_root).join("System32").join("cmd.exe");
        let mut cmd = Command::new(cmd_exe);
        cmd.suppress_windows_console()
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target);
        let status = cmd.status().expect("run mklink /J for junction fixture");
        assert!(status.success(), "mklink /J failed with status {status}");
    }
}

fn create_file_or_junction_link(link: &Path, target_file: &Path, fallback_target_dir: &Path) {
    #[cfg(unix)]
    {
        let _ = fallback_target_dir;
        std::os::unix::fs::symlink(target_file, link).expect("create unix file symlink");
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_file(target_file, link).is_err() {
            create_dir_link(link, fallback_target_dir);
        }
    }
}

/// A folder link (a junction on Windows) at `link` whose target under
/// `scratch` no longer exists.
fn create_dangling_dir_link(link: &Path, scratch: &Path) {
    let target = scratch.join("gone");
    fs::create_dir_all(&target).expect("create link target");
    create_dir_link(link, &target);
    fs::remove_dir(&target).expect("remove link target");
}

fn padded_with_suffix(total_len: usize, prefix: &str, suffix: &str) -> Vec<u8> {
    assert!(
        prefix.len() + suffix.len() <= total_len,
        "prefix and suffix exceed target length"
    );
    let pad_len = total_len - prefix.len() - suffix.len();
    let mut buf = Vec::with_capacity(total_len);
    buf.extend_from_slice(prefix.as_bytes());
    buf.resize(prefix.len() + pad_len, b' ');
    buf.extend_from_slice(suffix.as_bytes());
    assert_eq!(buf.len(), total_len, "buffer must match exact byte size");
    buf
}

fn synthetic_credential_payload() -> String {
    let pw = format!("{} = '{}'", "password", "fixture_pass_1");
    let ak = format!("{} = \"{}\"", "api_key", "fixture_key_1");
    let sec = format!("{} = '{}'", "secret", "fixture_sec_1");
    let sk = format!("{}{}", "sk-", "a".repeat(24));
    let ghp = format!("{}{}", "ghp_", "b".repeat(36));
    format!("{pw}\n{ak}\n{sec}\n{sk}\n{ghp}\n")
}

fn full_frontmatter(name: &str) -> String {
    format!("---\nname: {name}\nversion: '1.0'\ndescription: Fixture skill\ncategory: tools\n---\n")
}

#[test]
fn skills_audit_covers_missing_dir_clean_non_matches_and_invalid_utf8() {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let home = tmp.path();

    let empty = run_skills_subcommand(home, "audit");
    assert_contains_all(&empty, &["No skills installed."]);

    let skills = home.join("skills");
    write_file(&skills.join("loose.txt"), b"not a directory\n");
    write_file(
        &skills.join("benign-skill/SKILL.md"),
        concat!(
            "# Benign Skill\n",
            "https://example.invalid/docs\n",
            "evaluate(value) and execute(step) and methodology\n",
            "chmod 0600 notes.txt and rm -r ./scratch\n",
            "password = 'ab'\n",
            "sk-short123 and ghp_short123\n",
            "YWJjZGVmZ2hpamtsbW5vcA==\n",
        )
        .as_bytes(),
    );
    let text_only = run_skills_subcommand(home, "audit");
    assert!(text_only.contains("benign-skill — clean"));
    assert!(!text_only.contains("non-UTF-8"));

    write_file(
        &skills.join("benign-skill/assets/blob.bin"),
        &[0xff, 0xfe, 0x00, 0x80],
    );
    write_file(&skills.join("binary-only/first"), &[0xff]);
    write_file(&skills.join("binary-only/nested/second"), &[0xfe]);

    let out = run_skills_subcommand(home, "audit");
    assert_contains_all(
        &out,
        &[
            "benign-skill — no findings in scanned text",
            "[INFO] Skipped 1 non-UTF-8 file(s)",
            "binary-only — no findings in scanned text",
            "[INFO] Skipped 2 non-UTF-8 file(s)",
            "Audited 2 skill(s)",
            "Critical: 0",
            "Warnings: 0",
            "All clear for scanned text",
        ],
    );
}

#[test]
fn skills_audit_matches_all_hoisted_regex_patterns() {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let home = tmp.path();
    let skill = home.join("skills/pattern-suite");

    let shell_payload = concat!(
        "rm -rf /tmp/x\n",
        "fork bomb\n",
        "sudo id\n",
        "export PATH=/tmp:$PATH\n",
        "chmod 0777 run.sh\n",
        "eval(src)\n",
        "exec(src)\n",
        "subprocess.run(cmd)\n",
        "cat ../escape.txt\n",
    );
    let net_payload = concat!(
        "http://127.0.0.1:8080\n",
        "http://localhost:3000\n",
        "http://10.1.2.3/api\n",
        "http://192.168.1.5/api\n",
        "http://0.0.0.0:9000\n",
        "http://[::1]:8080\n",
    );
    let b64_payload = format!("atob(blob)\n{}\n", "A".repeat(104));

    write_file(&skill.join("nested/shell.txt"), shell_payload.as_bytes());
    write_file(&skill.join("net.txt"), net_payload.as_bytes());
    write_file(
        &skill.join("creds.txt"),
        synthetic_credential_payload().as_bytes(),
    );
    write_file(&skill.join("b64.txt"), b64_payload.as_bytes());

    let out = run_skills_subcommand(home, "audit");
    for (sev, desc) in EXPECTED_AUDIT_FINDINGS {
        assert!(
            out.lines().any(|l| l.contains(sev) && l.contains(desc)),
            "missing finding ({sev}, {desc}) in:\n{out}"
        );
    }
    assert_contains_all(&out, &["Critical: 14", "Warnings: 8", "Action required"]);
}

#[test]
fn skills_audit_reports_unread_files_as_critical_and_reads_linked_skill_folders() {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let outside = tempfile::tempdir().expect("create outside tempdir");
    let linked_skill = tempfile::tempdir().expect("create linked skill tempdir");
    let home = tmp.path();
    let skills = home.join("skills");

    let outside_secret = outside.path().join("leak.md");
    write_file(&outside_secret, b"rm -rf /outside\n");

    let exact_bytes = padded_with_suffix(MAX_SCAN_BYTES, "# exact\n", "http://localhost:8080\n");
    write_file(&skills.join("exact-limit/SKILL.md"), &exact_bytes);

    let over_bytes = padded_with_suffix(MAX_SCAN_BYTES + 1, "rm -rf /oversized\n", "tail\n");
    write_file(&skills.join("over-limit/SKILL.md"), &over_bytes);

    let nested_skill = skills.join("link-skill");
    write_file(&nested_skill.join("SKILL.md"), b"# Clean body\n");
    create_dir_link(&nested_skill.join("linked_sub"), outside.path());
    create_file_or_junction_link(
        &nested_skill.join("linked_file.md"),
        &outside_secret,
        outside.path(),
    );
    write_file(&linked_skill.path().join("SKILL.md"), b"sudo id\n");
    create_dir_link(&skills.join("top-link"), linked_skill.path());
    create_dangling_dir_link(&skills.join("broken-link"), home);

    let out = run_skills_subcommand(home, "audit");
    assert_contains_all(
        &out,
        &[
            "Internal network URL (localhost)",
            "Not scanned: oversized file (> 1 MiB limit)",
            "Not scanned: symlink (not followed)",
            "top-link — 1 critical, 0 warning(s):",
            "Privilege escalation attempt",
            "broken-link — 1 critical, 0 warning(s):",
            " — Not scanned: unreadable skill folder\n",
            "Audited 5 skill(s)",
            "Critical: 5",
            "Warnings: 1",
            "Action required",
        ],
    );
    assert!(
        !out.contains("Shell command injection"),
        "neither oversized files nor links inside a skill may be read:\n{out}"
    );
}

#[cfg(unix)]
#[test]
fn skills_audit_and_quality_report_a_skills_folder_they_cannot_list() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return; // root lists any folder
    }
    let tmp = tempfile::tempdir().expect("create tempdir");
    let home = tmp.path();
    let skills = home.join("skills");
    write_file(&skills.join("hidden/SKILL.md"), b"rm -rf /\n");
    fs::set_permissions(&skills, fs::Permissions::from_mode(0o000)).expect("lock skills");

    let audit = run_skills_subcommand(home, "audit");
    let quality = run_skills_subcommand(home, "quality");
    fs::set_permissions(&skills, fs::Permissions::from_mode(0o700)).expect("unlock skills");

    assert_contains_all(
        &audit,
        &[
            "Not scanned: skills folder could not be listed in full (",
            "Critical: 1",
            "Action required",
        ],
    );
    assert_contains_all(&quality, &["Could not list every skill: "]);
    assert!(
        !quality.contains("No skills installed."),
        "an unlisted folder is not an empty one:\n{quality}"
    );
}

fn seed_quality_tier_fixtures(skills: &Path) {
    let alpha = skills.join("alpha-excellent");
    let alpha_doc = format!(
        "{}{}",
        full_frontmatter("alpha-excellent"),
        "Clear operational guidance with methodology and evaluate notes.\n".repeat(85)
    );
    write_file(&alpha.join("SKILL.md"), alpha_doc.as_bytes());
    for sub in ["scripts", "examples", "templates", "tests"] {
        fs::create_dir_all(alpha.join(sub)).expect("create alpha subdir");
    }
    let beta_doc = format!(
        "---\nname: beta-good\nversion: '1.0'\n---\n{}",
        "Standard line for good tier scoring.\n".repeat(25)
    );
    write_file(&skills.join("beta-good/SKILL.md"), beta_doc.as_bytes());
    let gamma_doc = format!(
        "{}{}FIXME refine check\neval(input)\n",
        full_frontmatter("gamma-watch"),
        "Helpful line for watch tier scoring.\n".repeat(22)
    );
    write_file(&skills.join("gamma-watch/SKILL.md"), gamma_doc.as_bytes());
}

#[test]
fn skills_quality_scores_all_tiers_and_hoisted_regexes() {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let home = tmp.path();

    let missing = run_skills_subcommand(home, "quality");
    assert_contains_all(&missing, &["No skills installed."]);

    let skills = home.join("skills");
    write_file(&skills.join("loose.txt"), b"loose file\n");
    fs::create_dir_all(skills.join("no-doc")).expect("create skill dir without SKILL.md");
    let no_rows = run_skills_subcommand(home, "quality");
    assert_contains_all(&no_rows, &["No skills installed."]);

    seed_quality_tier_fixtures(&skills);
    let out = run_skills_subcommand(home, "quality");
    assert_row_contains(&out, "alpha-excellent", &["100", "excellent"]);
    assert_row_contains(&out, "beta-good", &["80", "good"]);
    assert_row_contains(
        &out,
        "gamma-watch",
        &[
            "watch",
            "contains_placeholder_markers",
            "contains_risky_exec_pattern",
        ],
    );
    assert_contains_all(
        &out,
        &["Fallback recommendations: none (all tracked skills >= watch tier)."],
    );
}

#[test]
fn skills_quality_scores_unread_docs_as_fallback_and_reads_linked_skill_folders() {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let outside = tempfile::tempdir().expect("create outside tempdir");
    let home = tmp.path();
    let skills = home.join("skills");

    let outside_md = outside.path().join("SKILL.md");
    write_file(&outside_md, b"# Outside skill\nrm -rf /outside\n");

    write_file(
        &skills.join("delta-fallback/SKILL.md"),
        b"# Short\nstub doc\nrm -rf /tmp/x\n",
    );
    let exact_prefix = format!("{}{}", full_frontmatter("exact-doc"), "Line.\n".repeat(25));
    let exact_doc = padded_with_suffix(MAX_SCAN_BYTES, &exact_prefix, "\nplaceholder\n");
    write_file(&skills.join("exact-doc/SKILL.md"), &exact_doc);

    let over_doc = padded_with_suffix(MAX_SCAN_BYTES + 1, "exec(cmd)\n", "\n");
    write_file(&skills.join("over-doc/SKILL.md"), &over_doc);
    write_file(&skills.join("bad-utf8/SKILL.md"), &[0xff, 0xfe, 0x80, 0x00]);

    create_dir_link(&skills.join("linked-dir"), outside.path());
    fs::create_dir_all(skills.join("linked-md")).expect("create linked-md skill dir");
    create_file_or_junction_link(
        &skills.join("linked-md/SKILL.md"),
        &outside_md,
        outside.path(),
    );
    create_dangling_dir_link(&skills.join("broken-link"), home);

    let out = run_skills_subcommand(home, "quality");
    assert_row_contains(
        &out,
        "broken-link",
        &[" 0 ", "fallback", "skill_folder_unreadable"],
    );
    assert!(!out.contains("os error"), "no error text may leak:\n{out}");
    assert_row_contains(&out, "exact-doc", &["contains_placeholder_markers"]);
    assert_row_contains(&out, "delta-fallback", &["fallback"]);
    assert_row_contains(
        &out,
        "over-doc",
        &[" 0 ", "fallback", "skill_doc_oversized"],
    );
    assert_row_contains(&out, "bad-utf8", &["fallback", "short_skill_doc"]);
    assert_row_contains(&out, "linked-dir", &["contains_risky_exec_pattern"]);
    assert_row_contains(&out, "linked-md", &[" 0 ", "fallback", "skill_doc_symlink"]);
    for skill in [
        "broken-link",
        "delta-fallback",
        "over-doc",
        "bad-utf8",
        "linked-dir",
        "linked-md",
    ] {
        assert!(
            out.contains(&format!(
                "\n- {skill}: run `reformed skills update --apply`"
            )),
            "'{skill}' must be in the fallback recommendations:\n{out}"
        );
    }
    assert!(!out.contains("Skipping"), "no skill may be dropped:\n{out}");
}
