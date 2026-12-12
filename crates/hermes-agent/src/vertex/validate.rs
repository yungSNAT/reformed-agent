//! Raw pre-trim validation for Vertex project/region, metadata authorities, and OAuth endpoints.

use std::net::{Ipv4Addr, Ipv6Addr};

use url::{Host, Url};

use super::{EnvLookup, VERTEX_DEFAULT_REGION};

const MAX_PROJECT_ID_LEN: usize = 128;
const METADATA_LINK_LOCAL_IP: Ipv4Addr = Ipv4Addr::new(169, 254, 169, 254);

#[derive(Clone)]
pub(super) struct ValidatedEndpoint {
    pub(super) url: Url,
    pub(super) is_loopback: bool,
    pub(super) is_localhost_domain: bool,
    pub(super) port: u16,
}

pub(super) fn raw_env_value(env: &EnvLookup, key: &str) -> Option<String> {
    env(key).filter(|value| !value.is_empty())
}

pub(super) fn trimmed_env_value(env: &EnvLookup, key: &str) -> Option<String> {
    env(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(super) fn validate_region(region: &str) -> Result<(), String> {
    if region.is_empty()
        || region.len() > 63 - "-aiplatform".len()
        || region.starts_with('-')
        || region.ends_with('-')
        || !region
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err("invalid Vertex region; expected a Google Cloud location name".to_string());
    }
    Ok(())
}

pub(super) fn validate_project_id(project_id: &str) -> Result<(), String> {
    if project_id.is_empty()
        || project_id.len() > MAX_PROJECT_ID_LEN
        || matches!(project_id, "." | "..")
        || project_id.contains("..")
        || project_id.starts_with(['.', ':'])
        || project_id.ends_with(['.', ':'])
        || !project_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b':'))
    {
        return Err("invalid Vertex project ID or project number".to_string());
    }
    Ok(())
}

pub(super) fn build_vertex_base_url(project_id: &str, region: &str) -> Result<String, String> {
    let origin = if region == VERTEX_DEFAULT_REGION {
        "https://aiplatform.googleapis.com".to_string()
    } else {
        format!("https://{region}-aiplatform.googleapis.com")
    };
    build_base_url_for_origin(&origin, project_id, region)
}

pub(super) fn build_base_url_for_origin(
    origin: &str,
    project_id: &str,
    region: &str,
) -> Result<String, String> {
    validate_region(region)?;
    validate_project_id(project_id)?;
    Ok(format!(
        "{origin}/v1beta1/projects/{project_id}/locations/{region}/endpoints/openapi"
    ))
}

fn validate_raw_port(port_str: &str, label: &str) -> Result<u16, String> {
    if port_str.is_empty()
        || port_str.starts_with('0')
        || !port_str.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(format!("invalid {label} authority"));
    }
    port_str
        .parse::<u16>()
        .map_err(|_| format!("invalid {label} authority"))
}

fn split_raw_authority<'a>(raw: &'a str, label: &str) -> Result<(&'a str, Option<u16>), String> {
    if raw.is_empty()
        || raw.contains(['/', '?', '#', '\\', '@', '%'])
        || raw.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(format!("invalid {label} authority"));
    }
    if raw.starts_with('[') {
        let close = raw
            .find(']')
            .ok_or_else(|| format!("invalid {label} authority"))?;
        let host = &raw[..=close];
        let tail = &raw[close + 1..];
        if tail.is_empty() {
            return Ok((host, None));
        }
        let port_str = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("invalid {label} authority"))?;
        return Ok((host, Some(validate_raw_port(port_str, label)?)));
    }
    if let Some((host, port_str)) = raw.split_once(':') {
        return Ok((host, Some(validate_raw_port(port_str, label)?)));
    }
    Ok((raw, None))
}

/// Independently restricts `GCE_METADATA_IP` to the GCE link-local IP or explicit loopback IPs.
pub(super) fn validate_metadata_ip_authority(raw: &str) -> Result<ValidatedEndpoint, String> {
    let (host, port_opt) = split_raw_authority(raw, "GCE_METADATA_IP")?;
    let is_loopback = host == "127.0.0.1" || host == "[::1]";
    let is_gce_ip = host == "169.254.169.254";
    if !is_loopback && !is_gce_ip {
        return Err("invalid GCE_METADATA_IP authority".to_string());
    }
    let url = Url::parse(&format!("http://{raw}/")).expect("validated metadata IP authority");
    debug_assert!(
        matches!(
            url.host(),
            Some(Host::Ipv4(ip)) if ip == METADATA_LINK_LOCAL_IP || ip == Ipv4Addr::LOCALHOST
        ) || matches!(url.host(), Some(Host::Ipv6(ip)) if ip == Ipv6Addr::LOCALHOST)
    );
    Ok(ValidatedEndpoint {
        url,
        is_loopback,
        is_localhost_domain: false,
        port: port_opt.unwrap_or(80),
    })
}

/// Independently restricts `GCE_METADATA_HOST` / `GCE_METADATA_ROOT` to Google's metadata host,
/// the GCE link-local IP, or explicit loopback authorities.
pub(super) fn validate_metadata_host_authority(
    raw: &str,
    label: &str,
) -> Result<ValidatedEndpoint, String> {
    let (host, port_opt) = split_raw_authority(raw, label)?;
    let is_ipv4_loopback = host == "127.0.0.1";
    let is_ipv6_loopback = host == "[::1]";
    let is_localhost_domain = host.eq_ignore_ascii_case("localhost");
    let is_gce_host =
        host == "169.254.169.254" || host.eq_ignore_ascii_case("metadata.google.internal");
    let is_loopback = is_ipv4_loopback || is_ipv6_loopback || is_localhost_domain;
    if !is_loopback && !is_gce_host {
        return Err(format!("invalid {label} authority"));
    }
    let url = Url::parse(&format!("http://{raw}/computeMetadata/v1/"))
        .expect("validated metadata host authority");
    Ok(ValidatedEndpoint {
        url,
        is_loopback,
        is_localhost_domain,
        port: port_opt.unwrap_or(80),
    })
}

pub(super) fn validate_oauth_endpoint_url(raw: &str) -> Result<ValidatedEndpoint, String> {
    if raw.is_empty()
        || raw.contains('\\')
        || raw.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err("invalid Vertex OAuth token endpoint URL".to_string());
    }
    let (scheme, rest) = raw
        .split_once("://")
        .filter(|(scheme, rest)| matches!(*scheme, "http" | "https") && !rest.starts_with('/'))
        .ok_or_else(|| "invalid Vertex OAuth token endpoint URL".to_string())?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (raw_host, raw_port) = split_raw_authority(&rest[..end], "Vertex OAuth token endpoint")?;
    let url = Url::parse(raw).map_err(|_| "invalid Vertex OAuth token endpoint URL".to_string())?;
    if url.fragment().is_some() || url.query().is_some() {
        return Err("invalid Vertex OAuth token endpoint URL".to_string());
    }
    let is_localhost_domain = raw_host.eq_ignore_ascii_case("localhost");
    let is_canonical_loopback =
        raw_host == "127.0.0.1" || raw_host == "[::1]" || is_localhost_domain;
    let parsed_is_loopback = matches!(url.host(), Some(Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(url.host(), Some(Host::Ipv6(ip)) if ip.is_loopback())
        || matches!(
            url.host(),
            Some(Host::Domain(d))
                if d.eq_ignore_ascii_case("localhost") || d.eq_ignore_ascii_case("localhost.")
        );
    if parsed_is_loopback && !is_canonical_loopback {
        return Err("invalid Vertex OAuth token endpoint URL".to_string());
    }
    if scheme != "https" && !parsed_is_loopback {
        return Err("Vertex OAuth token endpoint must use HTTPS or loopback HTTP".to_string());
    }
    Ok(ValidatedEndpoint {
        url,
        is_loopback: parsed_is_loopback,
        is_localhost_domain,
        port: raw_port.unwrap_or(if scheme == "http" { 80 } else { 443 }),
    })
}

pub(super) fn check_metadata_mtls_mode(env: &EnvLookup) -> Result<(), String> {
    let Some(mode) = raw_env_value(env, "GCE_METADATA_MTLS_MODE") else {
        return Ok(());
    };
    if mode.eq_ignore_ascii_case("none") {
        return Ok(());
    }
    let safe_mode = if mode
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        && mode.len() <= 32
    {
        mode
    } else {
        "custom".to_string()
    };
    Err(format!(
        "GCE_METADATA_MTLS_MODE={safe_mode} requires mutual TLS to the metadata server, \
         which this Rust port does not implement."
    ))
}
