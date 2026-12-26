// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Credential scrubbing for `reformed profile export`.
//!
//! Profile YAML files can contain hand-written secrets alongside portable
//! settings. Exporting parses the YAML into a structured tree, redacts
//! credential-like keys, URL userinfo, bearer tokens, credential assignments
//! and known provider token shapes whilst preserving `${ENV_VAR}` placeholders,
//! and writes only the scrubbed output.

use std::path::Path;
use std::sync::LazyLock;

use hermes_core::errors::AgentError;
use hermes_core::secret_values::is_secret_name;
use regex::Regex;

const REDACTED: &str = "[REDACTED]";

fn is_safe_key_suffix(word: &str) -> bool {
    matches!(
        word,
        "PATH"
            | "PATHS"
            | "FILE"
            | "FILES"
            | "DIR"
            | "DIRS"
            | "ENV"
            | "ENVS"
            | "URL"
            | "URLS"
            | "ID"
            | "IDS"
            | "ENDPOINT"
            | "ENDPOINTS"
            | "TYPE"
            | "TYPES"
            | "SECONDS"
            | "STDOUT"
            | "AT"
            | "IN"
    )
}

static URL_USERINFO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"://[^/?#\s,"'<>()\[\]{};]+@"#).expect("valid URL userinfo pattern")
});

static PRIVATE_KEY_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)-----BEGIN [A-Z0-9 ]*PRIVATE KEY[A-Z0-9 ]*-----")
        .expect("valid private key header pattern")
});

static AUTH_SCHEME_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b((?:Bearer|Authorization\s*:\s*Basic)\s+)(['"]?)([^\s,"'<>()\[\];]+)(['"]?)"#,
    )
    .expect("valid auth scheme token pattern")
});

static SECRET_ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([A-Za-z][A-Za-z0-9_.-]*)(=)(?:"([^"\r\n]+)"|'([^'\r\n]+)'|([^\s&#'",;]+))"#)
        .expect("valid secret assignment pattern")
});

static INLINE_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(^|[^A-Za-z0-9_-])(",
        r"sk-[A-Za-z0-9_-]{16,}",
        r"|gh[oprsu]_[A-Za-z0-9]{20,}",
        r"|github_pat_[A-Za-z0-9_]{20,}",
        r"|xai-[A-Za-z0-9_-]{20,}",
        r"|gsk_[A-Za-z0-9_-]{20,}",
        r"|hf_[A-Za-z0-9]{20,}",
        r"|AIza[A-Za-z0-9_-]{30,}",
        r"|(?:AKIA|ASIA)[0-9A-Z]{16}",
        r"|xox[baprs]-[A-Za-z0-9-]{10,}",
        r"|[rs]k_(?:live|test)_[A-Za-z0-9]{16,}",
        r"|SG\.[A-Za-z0-9_-]{16,}(?:\.[A-Za-z0-9_-]{16,})?",
        r"|npm_[A-Za-z0-9]{20,}",
        r"|pypi-[A-Za-z0-9_-]{20,}",
        r"|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
        r"|\d{8,12}:[A-Za-z0-9_-]{30,}",
        r")",
    ))
    .expect("valid inline token pattern")
});

fn is_plural_secret_word(word: &str) -> bool {
    matches!(word, "PASSPHRASES" | "COOKIES" | "PATS" | "PASSWDS")
        || ["KEYS", "TOKENS", "SECRETS", "PASSWORDS"]
            .iter()
            .any(|suffix| word.ends_with(suffix))
}

fn is_credential_key(key: &str) -> bool {
    let words: Vec<String> = key
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    let Some(last) = words.last().map(String::as_str) else {
        return false;
    };
    if is_safe_key_suffix(last) {
        return false;
    }
    if is_secret_name(key) {
        return true;
    }
    words
        .iter()
        .any(|word| is_plural_secret_word(word) || matches!(word.as_str(), "BEARER" | "BEARERS"))
        || (matches!(last, "HEADER" | "HEADERS")
            && words
                .iter()
                .any(|word| matches!(word.as_str(), "AUTH" | "AUTHORIZATION" | "COOKIE")))
}

fn is_env_placeholder(value: &str) -> bool {
    let Some(inner) = value
        .trim()
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
    else {
        return false;
    };
    let mut chars = inner.chars();
    let valid_first = chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_');
    valid_first && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn unwrap_tagged(mut value: &serde_yaml::Value) -> &serde_yaml::Value {
    while let serde_yaml::Value::Tagged(tagged) = value {
        value = &tagged.value;
    }
    value
}

fn scrub_plain_string(text: &str) -> String {
    if PRIVATE_KEY_HEADER.is_match(text) {
        return REDACTED.to_string();
    }
    let scrubbed = URL_USERINFO.replace_all(text, "://[REDACTED]@");
    let scrubbed = AUTH_SCHEME_TOKEN.replace_all(&scrubbed, |caps: &regex::Captures<'_>| {
        if is_env_placeholder(&caps[3]) {
            caps[0].to_string()
        } else {
            format!("{}{}{REDACTED}{}", &caps[1], &caps[2], &caps[4])
        }
    });
    let scrubbed = SECRET_ASSIGN.replace_all(&scrubbed, |caps: &regex::Captures<'_>| {
        let (quote, val) = if let Some(m) = caps.get(3) {
            ("\"", m.as_str())
        } else if let Some(m) = caps.get(4) {
            ("'", m.as_str())
        } else {
            ("", &caps[5])
        };
        if is_credential_key(&caps[1]) && !is_env_placeholder(val) {
            format!("{}{}{quote}{REDACTED}{quote}", &caps[1], &caps[2])
        } else {
            caps[0].to_string()
        }
    });
    INLINE_TOKEN
        .replace_all(&scrubbed, |caps: &regex::Captures<'_>| {
            format!("{}{REDACTED}", &caps[1])
        })
        .into_owned()
}

fn scrub_scalar_string(text: &mut String, under_secret: bool) {
    if under_secret {
        if !text.trim().is_empty() && !is_env_placeholder(text) {
            *text = REDACTED.to_string();
        }
    } else {
        *text = scrub_plain_string(text);
    }
}

fn scrub_value(value: &mut serde_yaml::Value, under_secret: bool) {
    match value {
        serde_yaml::Value::String(text) => scrub_scalar_string(text, under_secret),
        serde_yaml::Value::Number(_) if under_secret => {
            *value = serde_yaml::Value::String(REDACTED.to_string());
        }
        serde_yaml::Value::Sequence(items) => {
            for item in items {
                scrub_value(item, under_secret);
            }
        }
        serde_yaml::Value::Mapping(map) => {
            let entries = std::mem::take(map);
            for (mut key, mut item) in entries {
                let secret_entry =
                    under_secret || unwrap_tagged(&key).as_str().is_some_and(is_credential_key);
                scrub_value(&mut key, false);
                scrub_value(&mut item, secret_entry);
                map.insert(key, item);
            }
        }
        serde_yaml::Value::Tagged(tagged) => {
            scrub_value(&mut tagged.value, under_secret);
        }
        serde_yaml::Value::Null | serde_yaml::Value::Bool(_) | serde_yaml::Value::Number(_) => {}
    }
}

pub(super) fn scrub_profile_value(value: &mut serde_yaml::Value) {
    scrub_value(value, false);
}

async fn write_new_export(source: &Path, output: &Path, bytes: &[u8]) -> Result<(), AgentError> {
    use tokio::io::AsyncWriteExt;

    // An existing file at the output path is refused, not overwritten.
    let write_result: std::io::Result<()> = async {
        let mut dst = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)
            .await?;
        dst.write_all(bytes).await?;
        dst.flush().await
    }
    .await;
    write_result.map_err(|err| {
        AgentError::Io(format!(
            "copy {} -> {}: {err}",
            source.display(),
            output.display()
        ))
    })
}

pub(super) async fn export_profile_yaml(source: &Path, output: &Path) -> Result<(), AgentError> {
    let raw = tokio::fs::read_to_string(source)
        .await
        .map_err(|err| AgentError::Io(format!("read {}: {err}", source.display())))?;
    let mut value: serde_yaml::Value = serde_yaml::from_str(&raw)
        .map_err(|err| AgentError::Config(format!("parse {}: {err}", source.display())))?;
    scrub_profile_value(&mut value);
    let serialized =
        serde_yaml::to_string(&value).map_err(|err| AgentError::Config(err.to_string()))?;
    write_new_export(source, output, serialized.as_bytes()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_token(prefix: &str, body: &str) -> String {
        [prefix, body].concat()
    }

    #[test]
    fn credential_key_detection_flags_singular_plural_and_auth_headers() {
        let key_names = "api_key api_pass api_keys API_KEYS tokens SECRETS passwords \
            Authorization credentials secrets_map api_keys_map tokens_by_provider \
            passwords_override passphrases_map cookies bearer auth_header auth_headers \
            authorization_header authorization_headers cookie_header cookie_headers";
        for (index, key_name) in key_names.split_whitespace().enumerate() {
            assert!(is_credential_key(key_name), "credential key #{index}");
        }
    }

    #[test]
    fn credential_key_detection_preserves_safe_metadata_and_identifiers() {
        assert!(!is_credential_key(""));
        let safe_keys = "___ model max_turns api_key_env api_key_envs api_key_path \
            key_paths_ secret_files auth_dirs secret_urls token_ids token_endpoints \
            auth_type auth_types token_ttl_seconds bearer_env custom_headers \
            HERMES_SESSION_KEY GIT_CONFIG_KEY_0";
        for safe in safe_keys.split_whitespace() {
            assert!(!is_credential_key(safe), "{safe} must stay unredacted");
        }
    }

    #[test]
    fn env_placeholder_accepts_only_valid_var_references() {
        for valid in ["${OPENAI_API_KEY}", "  ${_LOCAL_2}  ", "${A}"] {
            assert!(is_env_placeholder(valid), "{valid} must be accepted");
        }
        for invalid in [
            "",
            "${}",
            "${1BAD}",
            "${BAD-VAR}",
            "${A}tail",
            "prefix${A}",
            "raw-secret",
        ] {
            assert!(!is_env_placeholder(invalid), "{invalid} must be rejected");
        }
    }

    #[test]
    fn scrub_profile_value_redacts_credential_keys_and_containers() {
        let yaml = "\
name: work
model: offline:survey
max_turns: 7
auth: false
api_key: raw-handwritten-key
empty_token: ''
blank_secret: '   '
env_ref_token: '${OPENAI_API_KEY}'
pin_secret: 987654
nullable_secret: null
api_key_env: OPENAI_API_KEY
api_keys:
  - first-secret
  - '${SECOND_KEY}'
credentials:
  user: alice
  note: keep-redacted
env:
  OPENAI_API_KEY: nested-secret
  RUST_LOG: info
1: plain-int-key
";
        let mut value: serde_yaml::Value = serde_yaml::from_str(yaml).expect("parse fixture");
        scrub_profile_value(&mut value);

        assert_eq!(value["name"].as_str(), Some("work"));
        assert_eq!(value["model"].as_str(), Some("offline:survey"));
        assert_eq!(value["max_turns"].as_u64(), Some(7));
        assert_eq!(value["auth"].as_bool(), Some(false));
        assert_eq!(value["api_key"].as_str(), Some(REDACTED));
        assert_eq!(value["empty_token"].as_str(), Some(""));
        assert_eq!(value["blank_secret"].as_str(), Some("   "));
        assert_eq!(value["env_ref_token"].as_str(), Some("${OPENAI_API_KEY}"));
        assert_eq!(value["pin_secret"].as_str(), Some(REDACTED));
        assert!(value["nullable_secret"].is_null());
        assert_eq!(value["api_key_env"].as_str(), Some("OPENAI_API_KEY"));
        assert_eq!(value["api_keys"][0].as_str(), Some(REDACTED));
        assert_eq!(value["api_keys"][1].as_str(), Some("${SECOND_KEY}"));
        assert_eq!(value["credentials"]["user"].as_str(), Some(REDACTED));
        assert_eq!(value["credentials"]["note"].as_str(), Some(REDACTED));
        assert_eq!(value["env"]["OPENAI_API_KEY"].as_str(), Some(REDACTED));
        assert_eq!(value["env"]["RUST_LOG"].as_str(), Some("info"));
        let int_key = serde_yaml::Value::Number(1u64.into());
        assert_eq!(value[&int_key].as_str(), Some("plain-int-key"));
    }

    #[test]
    fn scrub_plain_string_redacts_provider_tokens_bearers_and_pem() {
        let samples = [
            synthetic_token("sk-", "proj-fixtureToken01234567890123"),
            synthetic_token("sk-", "ant-api03-fixtureToken0123456789"),
            synthetic_token("sk-", "or-v1-fixtureToken01234567890123"),
            synthetic_token("github_pat_", "fixtureToken01234567890123"),
            synthetic_token("gho_", "fixtureToken01234567890123"),
            synthetic_token("xai-", "fixtureToken01234567890123"),
            synthetic_token("gsk_", "fixtureToken01234567890123"),
            synthetic_token("hf_", "fixtureToken01234567890123"),
        ];
        for (index, sample) in samples.iter().enumerate() {
            assert_eq!(scrub_plain_string(sample), REDACTED, "sample #{index}");
        }
        let pem = [
            "-----BEGIN OPENSSH ",
            "PRIVATE KEY-----\nAAAAfixture\n-----END OPENSSH ",
            "PRIVATE KEY-----",
        ]
        .concat();
        assert_eq!(scrub_plain_string(&pem), REDACTED);
        assert_eq!(
            scrub_plain_string("Bearer raw-bearer-val"),
            "Bearer [REDACTED]"
        );
        assert_eq!(
            scrub_plain_string("Bearer \"raw-bearer-val\""),
            "Bearer \"[REDACTED]\""
        );
        assert_eq!(
            scrub_plain_string("Bearer ${API_TOKEN}"),
            "Bearer ${API_TOKEN}"
        );
        assert_eq!(
            scrub_plain_string("Authorization: Basic dXNlcjpwYXNz"),
            "Authorization: Basic [REDACTED]"
        );
        assert_eq!(scrub_plain_string("Basic usage guide"), "Basic usage guide");
        let token_url = format!("https://alice:{}@api.example.com/v1", samples[0]);
        assert_eq!(
            scrub_plain_string(&token_url),
            "https://[REDACTED]@api.example.com/v1"
        );
    }

    #[test]
    fn scrub_plain_string_scrubs_assignments_without_mangling_placeholders_or_prose() {
        let cases = [
            (
                "https://api.example.com,alice@example.com",
                "https://api.example.com,alice@example.com",
            ),
            (
                "https://api.example.com/v1?api_key=rawQuerySecret99&v=2",
                "https://api.example.com/v1?api_key=[REDACTED]&v=2",
            ),
            (
                "https://api.example.com/v1?api_key=${API_KEY}&v=2",
                "https://api.example.com/v1?api_key=${API_KEY}&v=2",
            ),
            (
                "--env OPENAI_API_KEY=${OPENAI_API_KEY}",
                "--env OPENAI_API_KEY=${OPENAI_API_KEY}",
            ),
            (
                "--env OPENAI_API_KEY=rawEnvSecret99",
                "--env OPENAI_API_KEY=[REDACTED]",
            ),
            ("password=\"my secret pass\"", "password=\"[REDACTED]\""),
            ("api_key='raw secret 99'", "api_key='[REDACTED]'"),
            ("pwd: /workspace", "pwd: /workspace"),
            ("password: use SSO", "password: use SSO"),
        ];
        for (index, (input, expected)) in cases.iter().enumerate() {
            assert_eq!(scrub_plain_string(input), *expected, "case #{index}");
        }
    }

    #[test]
    fn scrub_profile_value_scrubs_tagged_keys_values_and_secret_mapping_keys() {
        let token = synthetic_token("sk-", "proj-fixtureKey012345678901234");
        let yaml = format!(
            "\
!custom api_key: hidden-tagged-key-val
tagged_secret: !custom hidden-val
tagged_plain: !custom keep-me
endpoints:
  'https://alice:hunter2@api.example.com': ok
  '{token}': label
"
        );
        let mut value: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("parse fixture");
        scrub_profile_value(&mut value);

        let rendered = serde_yaml::to_string(&value).expect("serialize scrubbed yaml");
        assert!(!rendered.contains("hidden-tagged-key-val"), "{rendered}");
        assert!(!rendered.contains("hidden-val"), "{rendered}");
        assert!(!rendered.contains("hunter2"), "{rendered}");
        assert!(!rendered.contains(&token), "{rendered}");
        assert!(rendered.contains("keep-me"), "{rendered}");
        let has_redacted_url = rendered.contains("https://[REDACTED]@api.example.com");
        assert!(has_redacted_url, "{rendered}");
        assert!(rendered.contains("!custom"), "{rendered}");
    }

    #[tokio::test]
    async fn export_profile_yaml_scrubs_output_and_fails_closed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing = tmp.path().join("missing.yaml");
        let out_missing = tmp.path().join("out-missing.yaml");
        let read_err = export_profile_yaml(&missing, &out_missing)
            .await
            .expect_err("missing source must fail");
        let read_msg = read_err.to_string();
        assert!(read_msg.contains("read "), "{read_msg}");
        assert!(!out_missing.exists(), "missing read must not create output");

        let invalid = tmp.path().join("broken.yaml");
        std::fs::write(&invalid, "api_key: [unterminated\n").expect("write broken yaml");
        let out_invalid = tmp.path().join("out-invalid.yaml");
        let parse_err = export_profile_yaml(&invalid, &out_invalid)
            .await
            .expect_err("invalid yaml must fail closed");
        let parse_msg = parse_err.to_string();
        assert!(parse_msg.contains("parse "), "{parse_msg}");
        assert!(!out_invalid.exists(), "parse error must not create output");

        let source = tmp.path().join("work.yaml");
        std::fs::write(
            &source,
            "# api_key: commented-secret\nname: work\napi_key: handwritten-secret\n",
        )
        .expect("write source");
        let exported = tmp.path().join("exported.yaml");
        export_profile_yaml(&source, &exported)
            .await
            .expect("export clean yaml");
        let text = std::fs::read_to_string(&exported).expect("read exported");
        assert!(!text.contains("handwritten-secret"), "{text}");
        assert!(!text.contains("commented-secret"), "{text}");
        let parsed: serde_yaml::Value = serde_yaml::from_str(&text).expect("parse exported");
        assert_eq!(parsed["name"].as_str(), Some("work"));
        assert_eq!(parsed["api_key"].as_str(), Some(REDACTED));

        let overwrite_err = export_profile_yaml(&source, &exported)
            .await
            .expect_err("existing destination must be refused");
        let overwrite_msg = overwrite_err.to_string();
        assert!(overwrite_msg.contains("copy "), "{overwrite_msg}");
    }
}
