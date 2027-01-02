// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Host-isolation and release-withheld execution policy for built-in tools.

use std::sync::Arc;

use async_trait::async_trait;
use hermes_core::{ToolError, ToolHandler, ToolSchema};
use serde_json::Value;

use crate::backends::computer_use::CuaDriverBackend;
use crate::terminal_requirements::{check_terminal_requirements, non_local_terminal_backend};

/// Tools this release withholds: each ran model-written code without the terminal's approval,
/// hardline and tool-guard checks. No setting turns them back on.
pub const WITHHELD_TOOLS: [&str; 2] = ["execute_code", "ultra-feature-13"];

pub(super) type AvailFn = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone, Copy)]
pub(super) enum HostParam {
    PathOrUrl(&'static str),
    ImageSource(&'static str),
    RemoteUri(&'static str),
    Path(&'static str),
}

fn is_http(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

fn is_allowed_image_item(item: &Value) -> bool {
    item.as_str()
        .map(str::trim)
        .is_some_and(|s| s.is_empty() || is_http(s) || s.starts_with("data:"))
}

fn is_remote_github_uri(uri: &str) -> bool {
    uri.strip_prefix("pr://")
        .or_else(|| uri.strip_prefix("issue://"))
        .is_some_and(|spec| spec.split('/').filter(|p| !p.is_empty()).count() == 3)
}

impl HostParam {
    fn allows(self, value: &Value) -> bool {
        match self {
            Self::PathOrUrl(_) => value.as_str().is_some_and(|s| s.is_empty() || is_http(s)),
            Self::ImageSource(_) => match value {
                Value::Array(items) => items.iter().all(is_allowed_image_item),
                _ => is_allowed_image_item(value),
            },
            Self::RemoteUri(_) => value
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && (is_http(s) || is_remote_github_uri(s))),
            Self::Path(_) => false,
        }
    }

    fn reaching_host(self, params: &Value) -> Option<&'static str> {
        let key = match self {
            Self::PathOrUrl(k) | Self::ImageSource(k) | Self::RemoteUri(k) | Self::Path(k) => k,
        };
        let value = params.get(key).filter(|v| !v.is_null())?;
        (!self.allows(value)).then_some(key)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Policy {
    Host(&'static [HostParam]),
    Withheld,
    HostWithheld,
}

fn check_host_policy(name: &str, guarded: &[HostParam], params: &Value) -> Result<(), ToolError> {
    let Some(backend) = non_local_terminal_backend() else {
        return Ok(());
    };
    if guarded.is_empty() {
        return Err(ToolError::ExecutionFailed(format!(
            "`{name}` works on this machine directly, so it is off whilst the terminal \
             backend is `{backend}`; use the terminal, read_file and write_file tools, \
             which run in that backend."
        )));
    }
    if let Some(key) = guarded.iter().find_map(|p| p.reaching_host(params)) {
        return Err(ToolError::ExecutionFailed(format!(
            "`{name}` would use the path in `{key}` on this machine, which is off whilst \
             the terminal backend is `{backend}`; leave `{key}` out or give an http(s) \
             URL where the tool takes one."
        )));
    }
    Ok(())
}

fn withheld_error(name: &str) -> ToolError {
    ToolError::ExecutionFailed(format!(
        "`{name}` is withheld in this release because it ran code without the terminal's \
         approval checks. Use the `terminal` tool instead. No setting turns it back on."
    ))
}

impl Policy {
    fn check(self, name: &str, params: &Value) -> Result<(), ToolError> {
        match self {
            Self::Host(guarded) => check_host_policy(name, guarded, params),
            Self::Withheld => Err(withheld_error(name)),
            Self::HostWithheld => {
                check_host_policy(name, &[], params)?;
                Err(withheld_error(name))
            }
        }
    }
}

pub(super) struct GuardedHandler(pub(super) Arc<dyn ToolHandler>, pub(super) Policy);

#[async_trait]
impl ToolHandler for GuardedHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        self.1.check(&self.0.schema().name, &params)?;
        self.0.execute(params).await
    }

    fn schema(&self) -> ToolSchema {
        self.0.schema()
    }
}

#[derive(Clone, Copy)]
pub(super) enum Gate {
    Always,
    Terminal,
    Host(&'static [HostParam]),
    Withheld,
    HostWithheld,
    Cua,
    Flag(bool),
}

fn always_true() -> bool {
    true
}

fn always_false() -> bool {
    false
}

fn host_is_local() -> bool {
    non_local_terminal_backend().is_none()
}

fn cua_available() -> bool {
    host_is_local() && CuaDriverBackend::command_available_from_env()
}

fn flag_check(ok: bool) -> AvailFn {
    let check: fn() -> bool = if ok { always_true } else { always_false };
    Arc::new(check)
}

fn guard(handler: Arc<dyn ToolHandler>, policy: Policy) -> Arc<dyn ToolHandler> {
    Arc::new(GuardedHandler(handler, policy))
}

impl Gate {
    pub(super) fn apply(self, handler: Arc<dyn ToolHandler>) -> (Arc<dyn ToolHandler>, AvailFn) {
        match self {
            Self::Always => (handler, Arc::new(always_true)),
            Self::Terminal => (handler, Arc::new(check_terminal_requirements)),
            Self::Flag(ok) => (handler, flag_check(ok)),
            Self::Host(&[]) => (guard(handler, Policy::Host(&[])), Arc::new(host_is_local)),
            Self::Host(params) => (guard(handler, Policy::Host(params)), Arc::new(always_true)),
            Self::Withheld => (guard(handler, Policy::Withheld), Arc::new(always_false)),
            Self::HostWithheld => (guard(handler, Policy::HostWithheld), Arc::new(always_false)),
            Self::Cua => (guard(handler, Policy::Host(&[])), Arc::new(cua_available)),
        }
    }
}

pub(super) const TERM: Gate = Gate::Terminal;
pub(super) const CUA: Gate = Gate::Cua;
pub(super) const HOST: Gate = Gate::Host(&[]);
pub(super) const HOST_WITHHELD: Gate = Gate::HostWithheld;
pub(super) const VISION_GATE: Gate = Gate::Host(&[HostParam::PathOrUrl("image_url")]);
pub(super) const TTS_GATE: Gate = Gate::Host(&[HostParam::Path("output_path")]);
pub(super) const IMAGE_GATE: Gate = Gate::Host(&[
    HostParam::ImageSource("image_url"),
    HostParam::ImageSource("reference_image_urls"),
    HostParam::ImageSource("reference_images"),
]);

pub(super) fn ultra_feature_gate(name: &str) -> Gate {
    match name {
        n if WITHHELD_TOOLS.contains(&n) => Gate::Withheld,
        "ultra-feature-3" | "ultra-feature-4" => Gate::Host(&[HostParam::RemoteUri("uri")]),
        "ultra-feature-2" | "ultra-feature-5" | "ultra-feature-6" | "ultra-feature-7"
        | "ultra-feature-8" | "ultra-feature-9" | "ultra-feature-12" | "ultra-feature-15"
        | "ultra-feature-16" => HOST,
        _ => Gate::Always,
    }
}
