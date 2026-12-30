// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::path::Path;

use super::{sensitive, SENSITIVE_DIRS, SENSITIVE_EXTENSIONS, SENSITIVE_FILES};

#[test]
fn sensitive_constants_stay_lowercase_and_complete() {
    assert_eq!(SENSITIVE_FILES.len(), 56);
    assert_eq!(SENSITIVE_EXTENSIONS.len(), 9);
    assert_eq!(SENSITIVE_DIRS.len(), 39);
    for ext in SENSITIVE_EXTENSIONS {
        assert!(!ext.starts_with('.'), "unexpected leading dot in {ext}");
        assert_eq!(ext, ext.to_ascii_lowercase(), "non-lowercase {ext}");
    }
    for name in SENSITIVE_FILES {
        assert_eq!(name, name.to_ascii_lowercase(), "non-lowercase {name}");
    }
    for seq in SENSITIVE_DIRS {
        for part in seq {
            assert_eq!(*part, part.to_ascii_lowercase(), "non-lowercase {part}");
        }
    }
}

#[test]
fn sensitive_key_and_keystore_extensions_match_case_insensitively() {
    for blocked in [
        "/h/proj/server.pem",
        "/h/proj/SERVER.PEM",
        "/h/proj/tls.prod.PeM",
        "/h/proj/private.key",
        "/h/proj/PRIVATE.KEY",
        "/h/proj/cert.\u{212A}ey",
        "/h/proj/bundle.p12",
        "/h/proj/BUNDLE.P12",
        "/h/proj/client.pfx",
        "/h/proj/Client.PfX",
        "/h/proj/secrets.kdbx",
        "/h/proj/SECRETS.KDBX",
        "/h/proj/putty.ppk",
        "/h/proj/PUTTY.PPK",
        "/h/proj/truststore.jks",
        "/h/proj/TRUSTSTORE.JKS",
        "/h/proj/export.pkcs12",
        "/h/proj/Export.PKCS12",
        "/h/proj/.pem",
        "/h/proj/.KEY",
        "/h/proj/..p12",
        "server.pem",
        "refs/heads/server.key",
    ] {
        assert!(sensitive(Path::new(blocked)), "expected blocked: {blocked}");
    }
}

#[test]
fn sensitive_extension_components_and_windows_trailing_variants_are_blocked() {
    for blocked in [
        "/h/proj/server.pem.",
        "/h/proj/server.pem ",
        "/h/proj/server.KEY. . ",
        "/h/proj/bundle.p12 .",
        "/h/proj/export.PKCS12...",
        "/h/proj/server.pem/x",
        "/h/proj/vault.kdbx/entry.txt",
        "/h/proj/dir.p12./nested",
        "/h/proj/auth.json.",
        "/h/proj/auth.json ",
        "/h/proj/id_rsa .",
        "/h/.ssh./notes.txt",
        "/h/.aws /notes.txt",
        "/h/.config /gh./hosts.yml",
        "/h/proj/server.pem::$DATA",
        "/h/proj/server.key:Zone.Identifier",
        "/h/proj/server.key .:$DATA",
        "/h/proj/server.pem:notes.txt",
        "/h/proj/:stream.pem",
        "/h/proj/auth.json::$DATA",
        "/h/.ssh:stream/notes.txt",
        "/h/.hermes/lumio.json",
        "/h/.hermes/mcp_auth.json",
        "/h/.hermes/hub_token",
        "/h/.hermes/honcho.json",
        "/h/.hermes/auth/tokens.json",
        "/h/.reformed-agent/auth/pool.json",
        "/h/proj/secrets.yaml",
        "/h/proj/oauth_creds.json",
        "/h/proj/service_account.json",
        "/h/proj/service-account.json",
        "/h/.gitconfig",
        "/h/.bashrc",
        "/h/.zsh_history",
        "/h/.config/git/config",
        "/h/.hermes/vault/store.bin",
        "/h/.hermes/webhooks.json",
        "/h/.hermes/.nous_oauth.json",
        "/h/.hermes/pairing/device.bin",
        "/h/.hermes/browser-profile/state.bin",
        "/h/.reformed-agent/vault/store.bin",
        "/h/.reformed-agent/pairing/device.bin",
        "/h/.reformed-agent/browser-profile/state.bin",
        "/h/.hermes/skills/.hub/index.bin",
        "/h/.honcho/state.bin",
        "/h/.hindsight/state.bin",
        "/h/proj/release.keystore",
        "/h/proj/secrets.yml",
        "/h/proj/secrets.json",
        "/h/proj/credentials.json",
        "/h/.claude/.credentials.json",
        "/h/_netrc",
        "/h/.bash_profile",
        "/h/.zshrc",
        "/h/.zprofile",
        "/h/.profile",
        "/h/.bash_history",
        "/h/keys/authorized_keys",
    ] {
        assert!(sensitive(Path::new(blocked)), "expected blocked: {blocked}");
    }
}

#[test]
fn safe_paths_with_key_like_stems_or_benign_suffixes_are_allowed() {
    for allowed in [
        "",
        "/",
        ".",
        "..",
        "/h/proj/keyboard.md",
        "/h/proj/monkey.txt",
        "/h/proj/primary_key.sql",
        "/h/proj/key.txt",
        "/h/proj/key",
        "/h/proj/pem",
        "/h/proj/jks",
        "/h/proj/pem_decoder.rs",
        "/h/proj/keys/public.pub",
        "/h/proj/key/readme.md",
        "/h/proj/server.pem.example",
        "/h/proj/server.key.sample",
        "/h/proj/certs.p12.md",
        "/h/proj/space ",
        "/h/proj/notes.txt.",
        "/h/proj/notes.txt ",
        "/h/proj/credentials/store.rs",
        "/h/proj/cookies/jar.rs",
        "/h/proj/2026-12-18T10:30:00.log",
        "/h/proj/:stream.txt",
        "/h/proj/primary_key:notes.txt",
        "/h/.config/nvim/init.lua",
        "/h/proj/cookie-banner.tsx",
        "/h/envelope.txt",
        // Near misses for the names and folders in the lists.
        "/h/proj/credentials.json.example",
        "/h/proj/oauth_creds.rs",
        "/h/proj/service_account.md",
        "/h/proj/secrets.md",
        "/h/proj/webhooks.ts",
        "/h/proj/lumio.rs",
        "/h/proj/profile",
        "/h/proj/gitconfig.md",
        "/h/proj/authorized_keys.md",
        "/h/proj/id_rsa.pub",
        "/h/proj/bashrc",
        "/h/.config/gitui/theme.ron",
        "/h/.config/ghostty/config",
        "/h/.config/opera-notes/a.txt",
        "/h/proj/docker/compose.yaml",
        "/h/proj/git/config",
        "/h/.hermes/skills/x/SKILL.md",
        "/h/.hermes/authors.md",
        "/h/proj/auth/login.rs",
        "/h/proj/vault/readme.md",
        "/h/proj/pairing/readme.md",
        "/h/proj/browser-profile/readme.md",
        "/h/proj/skills/hub/a.md",
        "/h/proj/whatsapp/sessions/a.rs",
        "/h/.local/share/fonts/a.ttf",
        "/h/proj/library/books/a.md",
        "/h/Library/Application Support/Notes/a.txt",
    ] {
        assert!(!sensitive(Path::new(allowed)), "false positive: {allowed}");
    }
}

#[test]
fn existing_env_file_and_directory_rules_are_preserved() {
    for blocked in [
        "/h/.env",
        "/h/.env.local",
        "/h/.env_backup",
        "/h/.ENV_PROD/deep/file",
        "/h/.env.example/nested.txt",
        "/h/.env.example.",
        "/h/.env.example ",
        "/h/.env.example::$DATA",
        "/h/.env/sub",
        "/h/Auth.JSON",
        "/h/backup/id_ed25519",
        "/h/.mozilla/firefox/p/prefs.js",
        "/Users/u/Library/Application Support/Google/Chrome/Default/Preferences",
        "/h/proj/key4.db",
    ] {
        assert!(sensitive(Path::new(blocked)), "expected blocked: {blocked}");
    }
    for allowed in ["/h/proj/.env.example", "/h/proj/.ENV.EXAMPLE"] {
        assert!(
            !sensitive(Path::new(allowed)),
            "expected allowed: {allowed}"
        );
    }
}
