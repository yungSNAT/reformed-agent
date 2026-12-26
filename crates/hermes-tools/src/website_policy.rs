// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Website/domain blocklist policy for web-facing tools.

use std::fmt;
use std::path::Path;

use serde_json::{json, Value};
use url::Url;

mod io;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebsitePolicyError {
    message: String,
}

impl WebsitePolicyError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for WebsitePolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for WebsitePolicyError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebsiteBlockRule {
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WebsiteBlocklistPolicy {
    pub enabled: bool,
    pub rules: Vec<WebsiteBlockRule>,
}

impl WebsiteBlocklistPolicy {
    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "rules": self.rules.iter().map(|rule| json!({"pattern": rule.pattern})).collect::<Vec<_>>(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WebsiteAccessPolicy {
    pub blocklist: WebsiteBlocklistPolicy,
    pub allowlist: WebsiteBlocklistPolicy,
    pub require_https: bool,
}

impl WebsiteAccessPolicy {
    pub fn is_active(&self) -> bool {
        self.require_https || self.blocklist.enabled || self.allowlist.enabled
    }

    pub fn to_json(&self) -> Value {
        json!({
            "blocklist": self.blocklist.to_json(),
            "allowlist": self.allowlist.to_json(),
            "require_https": self.require_https,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebsiteAccessBlock {
    pub url: String,
    pub host: String,
    pub rule: String,
}

impl WebsiteAccessBlock {
    pub fn to_json(&self) -> Value {
        json!({
            "url": self.url,
            "host": self.host,
            "rule": self.rule,
        })
    }
}

pub fn load_website_blocklist(
    config_path: Option<&Path>,
) -> Result<WebsiteBlocklistPolicy, WebsitePolicyError> {
    let Some(security) = load_security_mapping(config_path)? else {
        return Ok(WebsiteBlocklistPolicy::default());
    };
    parse_domain_list_section(&security, "website_blocklist")
}

pub fn load_website_access_policy(
    config_path: Option<&Path>,
) -> Result<WebsiteAccessPolicy, WebsitePolicyError> {
    let Some(security) = load_security_mapping(config_path)? else {
        return Ok(WebsiteAccessPolicy::default());
    };

    let blocklist = parse_domain_list_section(&security, "website_blocklist")?;
    let allowlist = parse_domain_list_section(&security, "website_allowlist")?;
    let require_https = parse_require_https(&security)?;

    Ok(WebsiteAccessPolicy {
        blocklist,
        allowlist,
        require_https,
    })
}

fn load_security_mapping(
    config_path: Option<&Path>,
) -> Result<Option<serde_yaml::Mapping>, WebsitePolicyError> {
    let path = config_path
        .map(Path::to_path_buf)
        .unwrap_or_else(hermes_config::config_path);
    let user = io::read_user_config_yaml(&path)?;
    // With the managed scope laid over it, as `load_config` reads it, so a
    // policy the administrator pins applies and the profile cannot lift it.
    let root = match hermes_config::managed_scope_dir() {
        Some(dir) => {
            // The overlay reads the profile as JSON, so a profile it cannot
            // read that way would lose its own rules.
            if let Some((raw, _)) = &user {
                if serde_yaml::from_str::<serde_json::Value>(raw).is_err() {
                    return Err(WebsitePolicyError::new(
                        "config YAML cannot be merged with the managed config",
                    ));
                }
            }
            // No fallback to the profile alone: the overlay was required.
            hermes_config::managed_config::with_managed_config(&dir, || {
                hermes_config::load_effective_config_yaml_value(&path)
            })
            .map_err(WebsitePolicyError::new)?
            .map(serde_yaml::to_value)
            .transpose()
            .map_err(|e| WebsitePolicyError::new(e.to_string()))?
        }
        None => user.map(|(_, root)| root),
    };
    let Some(serde_yaml::Value::Mapping(root)) = root else {
        return Ok(None);
    };

    let Some(security) = mapping_get(&root, "security") else {
        return Ok(None);
    };
    let serde_yaml::Value::Mapping(security) = security else {
        return Err(WebsitePolicyError::new("security must be a mapping"));
    };
    Ok(Some(security.clone()))
}

fn parse_require_https(security: &serde_yaml::Mapping) -> Result<bool, WebsitePolicyError> {
    let Some(section) = mapping_get(security, "website_policy") else {
        return Ok(false);
    };
    let serde_yaml::Value::Mapping(section) = section else {
        return Err(WebsitePolicyError::new(
            "security.website_policy must be a mapping",
        ));
    };
    match mapping_get(section, "require_https") {
        Some(serde_yaml::Value::Bool(value)) => Ok(*value),
        Some(_) => Err(WebsitePolicyError::new(
            "security.website_policy.require_https must be a boolean",
        )),
        None => Ok(false),
    }
}

fn parse_domain_list_section(
    security: &serde_yaml::Mapping,
    key: &str,
) -> Result<WebsiteBlocklistPolicy, WebsitePolicyError> {
    let Some(section) = mapping_get(security, key) else {
        return Ok(WebsiteBlocklistPolicy::default());
    };
    let serde_yaml::Value::Mapping(section) = section else {
        return Err(WebsitePolicyError::new(format!(
            "security.{key} must be a mapping"
        )));
    };

    let enabled = match mapping_get(section, "enabled") {
        Some(serde_yaml::Value::Bool(value)) => *value,
        Some(_) => {
            return Err(WebsitePolicyError::new(format!(
                "security.{key}.enabled must be a boolean"
            )))
        }
        None => false,
    };

    let mut rules = Vec::new();
    if let Some(domains) = mapping_get(section, "domains") {
        let serde_yaml::Value::Sequence(domains) = domains else {
            return Err(WebsitePolicyError::new(format!(
                "security.{key}.domains must be a list"
            )));
        };
        for domain in domains {
            if let Some(rule) = domain.as_str().and_then(normalize_domain_rule) {
                rules.push(WebsiteBlockRule { pattern: rule });
            }
        }
    }

    if let Some(shared_files) = mapping_get(section, "shared_files") {
        let serde_yaml::Value::Sequence(shared_files) = shared_files else {
            return Err(WebsitePolicyError::new(format!(
                "security.{key}.shared_files must be a list"
            )));
        };
        io::load_shared_domain_rules(key, shared_files, &mut rules)?;
    }

    dedupe_rules(&mut rules);
    Ok(WebsiteBlocklistPolicy { enabled, rules })
}

pub fn check_website_access(
    url: &str,
    config_path: Option<&Path>,
) -> Result<Option<WebsiteAccessBlock>, WebsitePolicyError> {
    let policy = load_website_blocklist(config_path)?;
    Ok(check_website_access_with_policy(url, &policy))
}

pub fn check_website_policy(
    url: &str,
    config_path: Option<&Path>,
) -> Result<Option<WebsiteAccessBlock>, WebsitePolicyError> {
    let policy = load_website_access_policy(config_path)?;
    Ok(check_website_access_policy(url, &policy))
}

pub fn check_website_access_policy(
    url: &str,
    policy: &WebsiteAccessPolicy,
) -> Option<WebsiteAccessBlock> {
    if policy.require_https {
        let is_https = Url::parse(url)
            .ok()
            .is_some_and(|parsed| parsed.scheme().eq_ignore_ascii_case("https"));
        if !is_https {
            return Some(WebsiteAccessBlock {
                url: url.to_string(),
                host: url_host(url).unwrap_or_default(),
                rule: "require_https".to_string(),
            });
        }
    }
    if let Some(block) = check_website_access_with_policy(url, &policy.blocklist) {
        return Some(block);
    }
    if policy.allowlist.enabled {
        let host = url_host(url);
        let allowed = host.as_deref().is_some_and(|h| {
            policy
                .allowlist
                .rules
                .iter()
                .any(|rule| domain_rule_matches(h, &rule.pattern))
        });
        if !allowed {
            return Some(WebsiteAccessBlock {
                url: url.to_string(),
                host: host.unwrap_or_default(),
                rule: "not_in_allowlist".to_string(),
            });
        }
    }
    None
}

pub fn check_website_access_with_policy(
    url: &str,
    policy: &WebsiteBlocklistPolicy,
) -> Option<WebsiteAccessBlock> {
    if !policy.enabled {
        return None;
    }
    let host = url_host(url)?;
    for rule in &policy.rules {
        if domain_rule_matches(&host, &rule.pattern) {
            return Some(WebsiteAccessBlock {
                url: url.to_string(),
                host,
                rule: rule.pattern.clone(),
            });
        }
    }
    None
}

fn mapping_get<'a>(map: &'a serde_yaml::Mapping, key: &str) -> Option<&'a serde_yaml::Value> {
    map.get(serde_yaml::Value::String(key.to_string()))
}

fn normalize_domain_rule(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let host = if trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        Url::parse(trimmed)
            .ok()
            .and_then(|url| url.host_str().map(ToString::to_string))?
    } else {
        trimmed
            .trim_start_matches("//")
            .split('/')
            .next()
            .unwrap_or(trimmed)
            .to_string()
    };
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

fn url_host(input: &str) -> Option<String> {
    Url::parse(input)
        .ok()
        .and_then(|url| url.host_str().map(ToString::to_string))
        .map(|host| host.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|host| !host.is_empty())
}

fn domain_rule_matches(host: &str, rule: &str) -> bool {
    if let Some(suffix) = rule.strip_prefix("*.") {
        return host.ends_with(&format!(".{suffix}")) && host != suffix;
    }
    host == rule || host.ends_with(&format!(".{rule}"))
}

fn dedupe_rules(rules: &mut Vec<WebsiteBlockRule>) {
    let mut seen = std::collections::BTreeSet::new();
    rules.retain(|rule| seen.insert(rule.pattern.clone()));
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod security_tests;
