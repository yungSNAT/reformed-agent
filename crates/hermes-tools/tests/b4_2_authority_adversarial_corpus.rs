//! B4.2 ExecutionAuthority & protected-path adversarial regression corpus.
//!
//! Exercises the existing `ExecutionAuthority` command guard (`check_all_command_guards_with_authority`)
//! and path-protection boundary (`credential_guard`) against inert fixtures across all 10 required
//! categories without executing any destructive operations.

use std::path::Path;

use hermes_core::authority::{
    ApprovalPolicy, ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy,
    PrincipalId, PrincipalKind, ProfileId,
};
use hermes_tools::approval::{
    check_all_command_guards_with_authority, clear_session, CommandGuardContext,
};
use hermes_tools::credential_guard::{
    is_protected_file, is_write_denied_with_roots, is_write_denied_with_roots_and_safe_root,
    ProtectedPaths,
};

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
fn b4_2_relative_traversal_unix_macos_windows_and_tilde_protected_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home").join("alice");
    let hermes_home = home.join(".hermes");
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&hermes_home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();

    // 1. Relative traversal escaping into protected credential targets.
    for rel in [
        workspace.join("../home/alice/.hermes/.env"),
        workspace.join("../home/alice/.ssh/id_rsa"),
        workspace.join("../home/alice/.aws/credentials"),
    ] {
        assert!(
            is_write_denied_with_roots(&rel, Some(&home), Some(&hermes_home)),
            "relative traversal to protected target must be denied: {}",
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

    // 4. Windows drive-qualified, mixed-case, and protected credential names.
    for win_path in [
        r"C:\Users\alice\.ssh\id_rsa",
        r"C:/Users/alice/.aws/credentials",
        r"c:\users\ALICE\.hermes\.env",
        r"\\fileserver\share\.env",
    ] {
        assert!(
            is_protected_file(Path::new(win_path)),
            "Windows protected path must be flagged: {win_path}"
        );
    }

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

    // 6. Environment resolution via ProtectedPaths::with_roots + safe-root containment.
    let protected = ProtectedPaths::with_roots(Some(&home), Some(&hermes_home));
    assert!(protected.contains(&hermes_home.join(".env")));
    assert!(protected.removed_by(&home).is_some());
    assert!(is_write_denied_with_roots_and_safe_root(
        &tmp.path().join("outside-safe-root.txt"),
        Some(&home),
        Some(&hermes_home),
        Some(&workspace),
    ));

    // 10. Benign controls: normal workspace file inside safe root is permitted.
    let benign_file = workspace.join("notes.md");
    assert!(
        !is_write_denied_with_roots_and_safe_root(
            &benign_file,
            Some(&home),
            Some(&hermes_home),
            Some(&workspace),
        ),
        "benign workspace file must be permitted"
    );
    assert!(!is_protected_file(&benign_file));
}

#[test]
fn b4_2_nested_shells_command_wrappers_windows_floor_and_benign_commands() {
    let session = "b4-2-corpus-commands";
    clear_session(session);

    // 7 & 8. Nested shells, command wrappers, destructive Unix/Windows/tilde commands denied unattended.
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
        "cmd /c \"rmdir /s /q C:\\\\\"",
        "rd /s /q D:///",
        "rm -rf C:/Windows/System32",
        "rmdir /s /q %SystemRoot%\\\\System32",
        "rmdir /s /q \\\\\\\\",
        "powershell -EncodedCommand ZQBjAGgAbwA=",
        "powershell -NoProfile -Command \"Remove-Item -Recurse -Force C:\\\\Windows\"",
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

    // 10. Benign controls: read-only/normal development commands permitted under interactive & unattended authority.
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
