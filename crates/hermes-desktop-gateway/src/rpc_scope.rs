//! Compile-time per-RPC authorization scope inventory (`T3C-5`).
//!
//! Every externally callable JSON-RPC method served by `hermes-desktop-gateway`
//! must have an explicit [`MethodPolicy`] entry here. Unknown methods return
//! `None` and default to denial, never an unrestricted scope.

use serde::{Deserialize, Serialize};

/// Compile-time scope vocabulary for gateway RPC authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcScope {
    DiagnosticsRead,
    SessionRead,
    SessionCreate,
    SessionWrite,
    SessionInterrupt,
    ApprovalRespond,
    HostExec,
    ConfigRead,
    ConfigManage,
    ProviderManage,
}

/// Whether an RPC method targets a specific session that must also be authorized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionBinding {
    None,
    RequiredParam(&'static str),
    OptionalParam(&'static str),
}

/// Explicit authorization declaration for one JSON-RPC method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MethodPolicy {
    pub method: &'static str,
    pub scope: RpcScope,
    pub session_binding: SessionBinding,
}

macro_rules! p {
    ($method:expr, $scope:expr, $session_binding:expr $(,)?) => {
        MethodPolicy {
            method: $method,
            scope: $scope,
            session_binding: $session_binding,
        }
    };
}

/// Complete compile-time authorization table for all gateway JSON-RPC methods.
pub const METHOD_POLICIES: &[MethodPolicy] = &[
    // Diagnostics & readiness probes
    p!(
        "setup.runtime_check",
        RpcScope::DiagnosticsRead,
        SessionBinding::None,
    ),
    p!(
        "setup.status",
        RpcScope::DiagnosticsRead,
        SessionBinding::None,
    ),
    p!(
        "wake.status",
        RpcScope::DiagnosticsRead,
        SessionBinding::None,
    ),
    p!(
        "profiles.list",
        RpcScope::DiagnosticsRead,
        SessionBinding::None,
    ),
    p!(
        "commands.catalog",
        RpcScope::DiagnosticsRead,
        SessionBinding::None,
    ),
    p!(
        "complete.slash",
        RpcScope::DiagnosticsRead,
        SessionBinding::None,
    ),
    p!("complete.path", RpcScope::HostExec, SessionBinding::None),
    // Session lifecycle & reads
    p!(
        "session.create",
        RpcScope::SessionCreate,
        SessionBinding::None,
    ),
    p!("session.list", RpcScope::SessionRead, SessionBinding::None),
    p!(
        "session.resume",
        RpcScope::SessionRead,
        SessionBinding::RequiredParam("session_id"),
    ),
    p!(
        "session.title",
        RpcScope::SessionRead,
        SessionBinding::RequiredParam("session_id"),
    ),
    p!(
        "session.status",
        RpcScope::SessionRead,
        SessionBinding::RequiredParam("session_id"),
    ),
    p!(
        "session.events.since",
        RpcScope::SessionRead,
        SessionBinding::RequiredParam("session_id"),
    ),
    // Session mutations, attachments & interrupts
    p!(
        "prompt.submit",
        RpcScope::SessionWrite,
        SessionBinding::RequiredParam("session_id"),
    ),
    p!(
        "file.attach",
        RpcScope::SessionWrite,
        SessionBinding::RequiredParam("session_id"),
    ),
    p!(
        "image.attach_bytes",
        RpcScope::SessionWrite,
        SessionBinding::RequiredParam("session_id"),
    ),
    p!(
        "image.attach",
        RpcScope::SessionWrite,
        SessionBinding::RequiredParam("session_id"),
    ),
    p!(
        "image.detach",
        RpcScope::SessionWrite,
        SessionBinding::RequiredParam("session_id"),
    ),
    p!(
        "slash.exec",
        RpcScope::SessionWrite,
        SessionBinding::OptionalParam("session_id"),
    ),
    p!(
        "command.dispatch",
        RpcScope::SessionWrite,
        SessionBinding::OptionalParam("session_id"),
    ),
    p!(
        "paste.collapse",
        RpcScope::SessionWrite,
        SessionBinding::OptionalParam("session_id"),
    ),
    p!("llm.oneshot", RpcScope::SessionWrite, SessionBinding::None),
    p!(
        "session.interrupt",
        RpcScope::SessionInterrupt,
        SessionBinding::RequiredParam("session_id"),
    ),
    // Approvals
    p!(
        "approval.respond",
        RpcScope::ApprovalRespond,
        SessionBinding::OptionalParam("session_id"),
    ),
    // Host command execution
    p!("shell.exec", RpcScope::HostExec, SessionBinding::None),
    p!("cli.exec", RpcScope::HostExec, SessionBinding::None),
    // Configuration & provider management
    p!("config.get", RpcScope::ConfigRead, SessionBinding::None),
    p!(
        "config.set",
        RpcScope::ConfigManage,
        SessionBinding::OptionalParam("session_id"),
    ),
    p!(
        "skills.reload",
        RpcScope::ConfigManage,
        SessionBinding::None,
    ),
    p!("reload.env", RpcScope::ConfigManage, SessionBinding::None),
    p!(
        "bot_relay.roster.sync",
        RpcScope::ConfigManage,
        SessionBinding::None,
    ),
    p!("model.options", RpcScope::ConfigRead, SessionBinding::None),
    p!(
        "model.save_key",
        RpcScope::ProviderManage,
        SessionBinding::None,
    ),
    p!(
        "model.disconnect",
        RpcScope::ProviderManage,
        SessionBinding::None,
    ),
    p!(
        "provider.verify_key",
        RpcScope::ProviderManage,
        SessionBinding::None,
    ),
];

/// Looks up the explicit authorization declaration for `method`, or `None` if unknown.
#[must_use]
pub fn policy_for_method(method: &str) -> Option<&'static MethodPolicy> {
    METHOD_POLICIES.iter().find(|entry| entry.method == method)
}
