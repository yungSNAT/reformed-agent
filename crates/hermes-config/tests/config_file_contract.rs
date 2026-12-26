// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::fs;

use hermes_config::loader::{
    load_from_json, load_prefill_messages_file, load_user_config_file, ConfigError,
};
use hermes_core::MessageRole;

#[cfg(windows)]
#[test]
fn powershell_preserves_unreadable_profile_entries_and_reports_other_errors() {
    let tree = tempfile::tempdir().unwrap();
    let checks = r#"
. ./scripts/install.ps1 -HermesHome $env:INSTALL_FIXTURE
$current = Join-Path $env:INSTALL_FIXTURE current
$earlier = Join-Path $env:INSTALL_FIXTURE earlier
$marker = Join-Path $current config.yaml
function Confirm-Home($Expected) {
    $selected = Resolve-ProfileHome -Current $current -Earlier $earlier
    if ($selected -cne $Expected) { throw "Unexpected profile $selected" }
}
Confirm-Home $current
New-Item -ItemType Directory -Path $current, $earlier | Out-Null
Set-Content -LiteralPath (Join-Path $earlier config.yaml) -Value 'earlier'
Confirm-Home $earlier
Set-Content -LiteralPath $marker -Value 'current'
Confirm-Home $current
if ((Resolve-ProfileHome -Selected $earlier -Current $current -Earlier $earlier) -cne $earlier) {
    throw 'Ignored explicit choice'
}

# Block both attribute lookup and the directory enumeration fallback inside the fixture.
function Deny-Probe($Path, $Right) {
    $acl = Get-Acl -LiteralPath $Path
    $user = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($user, $Right, 'Deny'))
    Set-Acl -LiteralPath $Path -AclObject $acl
}
$folderAcl = Get-Acl -LiteralPath $current
$fileAcl = Get-Acl -LiteralPath $marker
try {
    Deny-Probe $marker ReadAttributes
    Deny-Probe $current ListDirectory
    try {
        Test-Path -LiteralPath $marker -ErrorAction Stop
        throw 'Expected a genuine permission error'
    } catch [UnauthorizedAccessException] {}
    Confirm-Home $current
    $leaf = Test-ProfileEntry -Path $marker -PathType Leaf
    if ($leaf -isnot [bool] -or -not $leaf) { throw 'Lost the unreadable settings file' }
} finally {
    Set-Acl -LiteralPath $current -AclObject $folderAcl
    Set-Acl -LiteralPath $marker -AclObject $fileAcl
}
if ((Get-Content -LiteralPath $marker) -cne 'current') { throw 'Changed the settings file' }

function Test-Path {
    [CmdletBinding()]
    param([string]$LiteralPath, [string]$PathType)
    throw [IO.IOException]::new('read failure')
}
try {
    Test-ProfileEntry -Path broken
    throw 'swallowed I/O error'
} catch [IO.IOException] {
    if ($_.Exception.Message -ne 'read failure') { throw }
    Write-Output 'I/O failure propagated'
}
"#;
    let output = std::process::Command::new("pwsh")
        .env("INSTALL_FIXTURE", tree.path())
        .current_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args(["-NoProfile", "-NonInteractive", "-Command", checks])
        .output()
        .expect("run the profile discovery checks in PowerShell");
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("I/O failure propagated"));
}

#[test]
fn prefill_requires_an_array_of_valid_messages() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("prefill.json");
    assert!(load_prefill_messages_file(&path).is_empty());
    assert!(load_prefill_messages_file(home.path()).is_empty());

    for invalid in [
        "[",
        r#"{"role":"system","content":"plain object"}"#,
        r#"[{"role":"system","content":"keep only complete arrays"},{"role":"unknown"}]"#,
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(
            load_prefill_messages_file(&path).is_empty(),
            "unexpected messages from {invalid:?}"
        );
    }

    fs::write(
        &path,
        r#"[{"role":"system","content":"Catalogue the field notes"},
            {"role":"assistant","content":"Ready for notes"}]"#,
    )
    .unwrap();
    let messages = load_prefill_messages_file(&path);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, MessageRole::System);
    assert_eq!(
        messages[0].content.as_deref(),
        Some("Catalogue the field notes")
    );
    assert_eq!(messages[1].role, MessageRole::Assistant);
    assert_eq!(messages[1].content.as_deref(), Some("Ready for notes"));
}

#[test]
fn json_config_loads_legacy_discord_allowlist_and_preserves_canonical_users() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.json");
    assert!(matches!(
        load_from_json(&path),
        Err(ConfigError::ParseError(_))
    ));
    fs::write(&path, "{").unwrap();
    assert!(matches!(
        load_from_json(&path),
        Err(ConfigError::ParseError(_))
    ));

    fs::write(
        &path,
        r#"{"platforms":{"discord":{"allow_from":" field-user, survey-user, "}}}"#,
    )
    .unwrap();
    let config = load_from_json(&path).unwrap();
    assert_eq!(
        config.platforms["discord"].allowed_users,
        ["field-user", "survey-user"]
    );

    fs::write(
        &path,
        r#"{"platforms":{"discord":{"allowed_users":["observer"],"allow_from":"field-user"}}}"#,
    )
    .unwrap();
    let config = load_from_json(&path).unwrap();
    assert_eq!(config.platforms["discord"].allowed_users, ["observer"]);
}

#[test]
fn blank_provider_fields_are_discarded_when_loading_user_config() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.yaml");
    fs::write(
        &path,
        r#"llm_providers:
  blank-fixture:
    api_key_env: " "
    base_url: "\t"
    oauth_client_id: " "
  ollama-local:
    base_url: http://127.0.0.1:9/v1
"#,
    )
    .unwrap();

    let config = load_user_config_file(&path).unwrap();
    assert!(!config.llm_providers.contains_key("blank-fixture"));
    assert_eq!(
        config.llm_providers["ollama-local"].base_url.as_deref(),
        Some("http://127.0.0.1:9/v1")
    );
}
