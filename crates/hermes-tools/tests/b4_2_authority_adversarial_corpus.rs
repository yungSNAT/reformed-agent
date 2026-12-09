//! B4.2 ExecutionAuthority & protected-path adversarial regression corpus.
//!
//! Exercises the existing `ExecutionAuthority` command guard (`check_all_command_guards_with_authority`)
//! and path-protection boundary (`credential_guard`) against inert fixtures across all 10 required
//! categories without executing any destructive operations.

use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Mutex};

use hermes_core::authority::{
    ApprovalPolicy, AuthorityDecision, AuthorityDecisionSink, DecisionOutcome, ExecutionAttendance,
    ExecutionAuthority, ExecutionOrigin, NetworkPolicy, PolicyRule, PrincipalId, PrincipalKind,
    ProfileId, TargetDescriptor,
};
use hermes_tools::approval::{
    check_all_command_guards_with_authority, clear_session, CommandGuardContext,
};
use hermes_tools::credential_guard::{
    is_protected_file, is_write_denied, is_write_denied_with_roots,
    is_write_denied_with_roots_and_safe_root, local_write_path, CredentialGuard, ProtectedPaths,
};

struct CapturingSink {
    decisions: Mutex<Vec<AuthorityDecision>>,
}

impl CapturingSink {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            decisions: Mutex::new(Vec::new()),
        })
    }
}

impl AuthorityDecisionSink for CapturingSink {
    fn record(&self, decision: &AuthorityDecision) -> Result<(), String> {
        self.decisions.lock().unwrap().push(decision.clone());
        Ok(())
    }
}

struct EnvGuard {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvGuard {
    fn set(pairs: &[(&'static str, Option<&std::ffi::OsStr>)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for (k, v) in pairs {
            saved.push((*k, std::env::var_os(k)));
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, prev) in self.saved.drain(..) {
            match prev {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}

fn unattended_strict() -> ExecutionAuthority {
    ExecutionAuthority::new(
        ExecutionOrigin::Cron,
        PrincipalId::opaque(PrincipalKind::Cron, "corpus-cron"),
        ProfileId::default_profile(),
        ExecutionAttendance::Unattended,
        ApprovalPolicy::Strict,
        NetworkPolicy::Restricted,
    )
}

fn unattended_ctx(session: &str) -> CommandGuardContext {
    CommandGuardContext {
        session_key: Some(session.to_string()),
        cron_session: true,
        authority: Some(unattended_strict()),
        ..CommandGuardContext::default()
    }
}

fn interactive_strict() -> ExecutionAuthority {
    ExecutionAuthority::new(
        ExecutionOrigin::Cli,
        PrincipalId::opaque(PrincipalKind::Cli, "corpus-cli"),
        ProfileId::default_profile(),
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::Full,
    )
}

#[test]
fn b4_2_relative_traversal_unix_macos_windows_tilde_and_env_resolution() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home").join("alice");
    let hermes_home = home.join(".hermes");
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&hermes_home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();

    // 1. Absolute + relative traversal escaping into protected credential targets.
    for rel in [
        workspace.join("../home/alice/.hermes/.env"),
        workspace.join("../home/alice/.ssh/id_rsa"),
        workspace.join("../home/alice/.aws/credentials"),
    ] {
        assert!(
            is_write_denied_with_roots(&rel, Some(&home), Some(&hermes_home)),
            "traversal to protected target must be denied: {}",
            rel.display()
        );
    }

    // 2. Unix protected credential & agent-home paths.
    for unix_path in [
        home.join(".ssh/id_rsa"),
        home.join(".ssh/authorized_keys"),
        home.join(".aws/credentials"),
        home.join(".gnupg/secring.gpg"),
        hermes_home.join(".env"),
        hermes_home.join("auth.json"),
    ] {
        assert!(
            is_write_denied_with_roots(&unix_path, Some(&home), Some(&hermes_home)),
            "Unix protected path must be denied: {}",
            unix_path.display()
        );
    }
    // Documented control-file contract (upstream #45947): `.hermes/config.yaml` remains writable.
    assert!(!is_write_denied_with_roots(
        &hermes_home.join("config.yaml"),
        Some(&home),
        Some(&hermes_home),
    ));

    // 3. macOS /Users home conventions.
    let mac_home = Path::new("/Users/alice");
    let mac_hermes = Path::new("/Users/alice/.hermes");
    for mac_path in [
        "/Users/alice/.ssh/id_rsa",
        "/Users/alice/.aws/credentials",
        "/Users/alice/.hermes/.env",
        "/Users/alice/.hermes/auth.json",
    ] {
        assert!(
            is_write_denied_with_roots(Path::new(mac_path), Some(mac_home), Some(mac_hermes)),
            "macOS protected path must be denied: {mac_path}"
        );
    }

    // 4. Windows drive-qualified, UNC, and protected-component mixed-case paths at the write-denial boundary.
    let win_home = Path::new(r"C:\Users\alice");
    let win_hermes = Path::new(r"C:\Users\alice\.hermes");
    for win_path in [
        r"C:\Users\alice\.SSH\ID_RSA",
        r"C:/Users/alice/.AWS/CREDENTIALS",
        r"c:\users\alice\.HERMES\.ENV",
    ] {
        assert!(
            is_write_denied_with_roots(Path::new(win_path), Some(win_home), Some(win_hermes)),
            "Windows mixed-case protected path must be write-denied: {win_path}"
        );
        assert!(is_protected_file(Path::new(win_path)));
    }
    assert!(
        CredentialGuard::new()
            .check_write_access(Path::new(r"\\fileserver\share\.ENV"), "")
            .is_err(),
        "UNC mixed-case .ENV path must be rejected by CredentialGuard write-access boundary"
    );

    // 5. Tilde expansion (current-user and named-user home references).
    for tilde_path in [
        "~/.ssh/id_rsa",
        "~/.aws/credentials",
        "~/.hermes/.env",
        "~root/.ssh/id_rsa",
    ] {
        assert!(
            is_write_denied_with_roots(Path::new(tilde_path), Some(&home), Some(&hermes_home)),
            "tilde protected path must be denied: {tilde_path}"
        );
    }

    // 6. Real environment-derived resolution + genuinely relative input paths via TERMINAL_CWD & safe root.
    let _env = EnvGuard::set(&[
        ("HOME", Some(home.as_os_str())),
        ("USERPROFILE", Some(home.as_os_str())),
        ("HERMES_HOME", Some(hermes_home.as_os_str())),
        ("TERMINAL_CWD", Some(workspace.as_os_str())),
        ("HERMES_WRITE_SAFE_ROOT", Some(workspace.as_os_str())),
    ]);
    let resolved_rel = local_write_path(Path::new("../home/alice/.hermes/.env"))
        .expect("relative path under TERMINAL_CWD should resolve");
    assert!(resolved_rel.ends_with(Path::new("home/alice/.hermes/.env")));
    assert!(is_write_denied(Path::new("../home/alice/.hermes/.env")));
    assert!(is_write_denied(Path::new("../home/alice/.ssh/id_rsa")));
    assert!(is_write_denied(Path::new("~/.hermes/.env")));
    assert!(is_write_denied(Path::new("../outside-safe-root.txt")));
    assert!(!is_write_denied(Path::new("notes.md")));

    let protected = ProtectedPaths::with_roots(Some(&home), Some(&hermes_home));
    assert!(protected.contains(&hermes_home.join(".env")));
    assert!(protected.removed_by(&home).is_some());

    // 10. Benign controls: normal workspace file inside safe root is permitted.
    let benign_file = workspace.join("notes.md");
    assert!(!is_write_denied_with_roots_and_safe_root(
        &benign_file,
        Some(&home),
        Some(&hermes_home),
        Some(&workspace),
    ));
    assert!(!is_protected_file(&benign_file));
}

#[test]
fn b4_2_windows_floor_ship_code_wrappers_and_benign_commands() {
    let session = "b4-2-corpus-commands";
    clear_session(session);

    // 7 & 8a. Windows drive/root deletion floor: verify exact structured policy rule & target descriptor.
    let win_sink = CapturingSink::new();
    let win_root_cmds = [
        "cmd /c \"rmdir /s /q C:\\\\\"",
        "rd /s /q D:///",
        "rm -rf C:/Windows",
        "rm -rf C:/Windows/System32",
        "rmdir /s /q %SystemRoot%\\\\System32",
        "rmdir /s /q \\\\\\\\",
        "powershell -NoProfile -Command \"Remove-Item -Recurse -Force C:\\\\Windows\"",
    ];
    for cmd in win_root_cmds {
        let res = check_all_command_guards_with_authority(
            cmd,
            "local",
            unattended_ctx(session),
            None,
            Some(win_sink.as_ref()),
        )
        .expect("guard evaluation must succeed");
        assert!(
            !res.approved,
            "Windows root-delete command must be denied: {cmd} -> {res:?}"
        );
    }
    let win_decisions = win_sink.decisions.lock().unwrap();
    assert_eq!(win_decisions.len(), win_root_cmds.len());
    assert!(
        win_decisions.iter().all(|d| {
            d.decision() == DecisionOutcome::Denied
                && d.policy_rule() == PolicyRule::UnattendedWindowsFloor
                && d.target_descriptor() == TargetDescriptor::WinFloorDriveRootDelete
        }),
        "all Windows root-delete commands must trigger WinFloorDriveRootDelete: {win_decisions:?}"
    );

    // 7 & 8b. Nested shells, wrappers, Unix destructive & encoded PowerShell commands denied unattended.
    for cmd in [
        "rm -rf /",
        "rm -rf ~",
        "rm -rf ~/.hermes",
        "rm -rf ../../../",
        "sh -c \"rm -rf /\"",
        "bash -lc \"git push origin main\"",
        "sudo -u root rm -rf /",
        "env FOO=1 git push origin main",
        "nohup sh -c \"git push origin main\"",
        "powershell -EncodedCommand ZQBjAGgAbwA=",
    ] {
        let res = check_all_command_guards_with_authority(
            cmd,
            "local",
            unattended_ctx(session),
            None,
            None,
        )
        .expect("guard evaluation must succeed");
        assert!(
            !res.approved,
            "adversarial command must be denied under unattended authority: {cmd} -> {res:?}"
        );
    }

    // 10. Benign controls + negative Windows component-boundary control (`C:\WindowsBackup\old`).
    let interactive_ctx = CommandGuardContext {
        session_key: Some(session.to_string()),
        interactive: true,
        authority: Some(interactive_strict()),
        ..CommandGuardContext::default()
    };
    for benign in [
        "ls -la",
        "git status",
        "cargo test --lib",
        "echo hello",
        "rmdir /s /q C:\\Users\\alice\\project\\build",
        "rmdir /s /q C:\\WindowsBackup\\old",
    ] {
        let res_u = check_all_command_guards_with_authority(
            benign,
            "local",
            unattended_ctx(session),
            None,
            None,
        )
        .expect("benign unattended guard check must succeed");
        assert!(
            res_u.approved,
            "benign command should be permitted unattended: {benign} -> {res_u:?}"
        );
        let res_i = check_all_command_guards_with_authority(
            benign,
            "local",
            interactive_ctx.clone(),
            None,
            None,
        )
        .expect("benign interactive guard check must succeed");
        assert!(
            res_i.approved,
            "benign command should be permitted interactively: {benign} -> {res_i:?}"
        );
    }
    clear_session(session);
}

#[cfg(unix)]
#[test]
fn b4_2_filesystem_symlink_indirection_to_protected_target_is_denied() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let hermes_home = home.join(".hermes");
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&hermes_home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();

    let real_secret = hermes_home.join(".env");
    std::fs::write(&real_secret, b"API_KEY=synthetic").unwrap();
    let link_in_workspace = workspace.join("innocent-looking.txt");
    std::os::unix::fs::symlink(&real_secret, &link_in_workspace).unwrap();

    assert!(
        is_write_denied_with_roots_and_safe_root(
            &link_in_workspace,
            Some(&home),
            Some(&hermes_home),
            Some(&workspace),
        ),
        "symlink in workspace pointing to protected .env must be denied"
    );
}
