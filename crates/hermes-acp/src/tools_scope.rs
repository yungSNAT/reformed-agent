//! Per-turn editor tool scoping and session workspace enforcement.
//!
//! Combines canonical session workspace validation ([`WorkspaceBoundary`]) with
//! per-turn permission grants ([`PermissionStore`]) and an RAII turn guard that
//! automatically revokes grants when a turn exits.

use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use crate::permissions::{
    PermissionStore, TurnGrantAuthorization, TurnGrantDecision, TurnGrantError, TurnGrantScope,
};
use crate::session::{PathRejection, SessionManager, WorkspaceBoundary, WorkspaceBoundaryError};

/// High-level editor/runtime category used for workspace and approval scoping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorToolClass {
    ReadFile,
    EditFile,
    SearchFiles,
    Terminal,
    Other,
}

/// Approval policy applied by [`TurnToolScope`] during a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolApprovalPolicy {
    /// Enforce workspace binding and tool allowlist without requiring grants.
    WorkspaceOnly,
    /// Require a turn-scoped grant for mutating or command-executing tools.
    #[default]
    RequireGrantForMutations,
    /// Require a turn-scoped grant for every tool invocation in the turn.
    RequireGrantForAll,
}

/// Failure returned when scoping or authorizing a tool invocation for a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum ToolScopeError {
    /// Turn identifiers must be positive (starting from 1).
    InvalidTurnId,
    /// Tool name was empty or contained control characters.
    InvalidToolName,
    /// Invocation referenced a different session than the bound turn scope.
    CrossSession {
        expected_session: String,
        actual_session: String,
    },
    /// Invocation referenced a different turn than the bound turn scope.
    TurnMismatch {
        expected_turn: u64,
        actual_turn: u64,
    },
    /// Tool is not included in the turn's explicit tool allowlist.
    ToolNotAllowed { tool_name: String },
    /// Editor file operation omitted or supplied a non-string target path.
    MissingTargetPath { tool_name: String },
    /// Workspace boundary validation failed.
    Workspace(WorkspaceBoundaryError),
    /// Per-turn permission grant check failed.
    PermissionDenied(TurnGrantError),
}

impl From<WorkspaceBoundaryError> for ToolScopeError {
    fn from(err: WorkspaceBoundaryError) -> Self {
        Self::Workspace(err)
    }
}

impl From<TurnGrantError> for ToolScopeError {
    fn from(err: TurnGrantError) -> Self {
        Self::PermissionDenied(err)
    }
}

impl fmt::Display for ToolScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTurnId => write!(f, "turn_id must be greater than zero"),
            Self::InvalidToolName => {
                write!(
                    f,
                    "tool name must be non-empty and free of control characters"
                )
            }
            Self::CrossSession {
                expected_session,
                actual_session,
            } => write!(
                f,
                "tool scope cross-session mismatch (expected '{expected_session}', got '{actual_session}')"
            ),
            Self::TurnMismatch {
                expected_turn,
                actual_turn,
            } => write!(
                f,
                "tool scope turn mismatch (expected turn {expected_turn}, got turn {actual_turn})"
            ),
            Self::ToolNotAllowed { tool_name } => {
                write!(f, "tool '{tool_name}' is not enabled for this turn")
            }
            Self::MissingTargetPath { tool_name } => {
                write!(
                    f,
                    "editor tool '{tool_name}' requires a valid string path argument"
                )
            }
            Self::Workspace(err) => write!(f, "{err}"),
            Self::PermissionDenied(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for ToolScopeError {}

/// Verified tool execution context produced by [`TurnToolScope::authorize_tool_call`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedToolCall {
    pub session_id: String,
    pub turn_id: u64,
    pub tool_name: String,
    pub resolved_path: Option<PathBuf>,
    pub target_scope: String,
    pub grant: Option<TurnGrantAuthorization>,
}

/// Classify a tool name into its editor/runtime scoping category.
#[must_use]
pub fn classify_editor_tool(tool_name: &str) -> EditorToolClass {
    match tool_name {
        "read_file" | "read" => EditorToolClass::ReadFile,
        "write_file" | "write" | "patch" | "edit" => EditorToolClass::EditFile,
        "search_files" | "grep" | "glob" => EditorToolClass::SearchFiles,
        "terminal" | "bash" | "process" | "execute_code" => EditorToolClass::Terminal,
        _ => EditorToolClass::Other,
    }
}

/// Whether `tool_name` mutates workspace state or executes commands and therefore
/// requires a turn-scoped grant under [`ToolApprovalPolicy::RequireGrantForMutations`].
#[must_use]
pub fn tool_requires_mutation_grant(tool_name: &str) -> bool {
    matches!(
        classify_editor_tool(tool_name),
        EditorToolClass::EditFile | EditorToolClass::Terminal
    ) || tool_name == "skill_manage"
}

/// Per-turn tool execution boundary binding workspace containment, tool allowlist,
/// and turn-scoped permission verification to one `(session_id, turn_id)`.
#[derive(Clone)]
pub struct TurnToolScope {
    workspace: WorkspaceBoundary,
    turn_id: u64,
    permission_store: Arc<PermissionStore>,
    allowed_tools: Option<BTreeSet<String>>,
    approval_policy: ToolApprovalPolicy,
}

impl TurnToolScope {
    /// Construct a turn-scoped tool boundary for an already-bound workspace.
    pub fn try_new(
        workspace: WorkspaceBoundary,
        turn_id: u64,
        permission_store: Arc<PermissionStore>,
    ) -> Result<Self, ToolScopeError> {
        if turn_id == 0 {
            return Err(ToolScopeError::InvalidTurnId);
        }
        Ok(Self {
            workspace,
            turn_id,
            permission_store,
            allowed_tools: None,
            approval_policy: ToolApprovalPolicy::default(),
        })
    }

    /// Construct a turn scope bound to the currently active, non-cancelled turn of `session_id`.
    pub fn for_active_session_turn(
        sessions: &SessionManager,
        session_id: &str,
        turn_id: u64,
        permission_store: Arc<PermissionStore>,
    ) -> Result<Self, ToolScopeError> {
        if turn_id == 0 {
            return Err(ToolScopeError::InvalidTurnId);
        }
        let Some(state) = sessions.get_session(session_id) else {
            return Err(ToolScopeError::Workspace(
                WorkspaceBoundaryError::UnboundSession {
                    session_id: session_id.to_string(),
                    reason: "session not found".to_string(),
                },
            ));
        };
        if state.turn_seq != Some(turn_id) || sessions.cancel_pending(session_id) {
            return Err(ToolScopeError::PermissionDenied(
                TurnGrantError::TurnClosed {
                    session_id: session_id.to_string(),
                    turn_id,
                },
            ));
        }
        let workspace = state.workspace_boundary()?;
        Self::try_new(workspace, turn_id, permission_store)
    }

    /// Restrict this turn to an explicit set of permitted tool names.
    pub fn with_allowed_tools(
        mut self,
        tools: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, ToolScopeError> {
        let mut allowed = BTreeSet::new();
        for tool in tools {
            let clean = normalize_tool_name(&tool.into())?;
            allowed.insert(clean);
        }
        self.allowed_tools = Some(allowed);
        Ok(self)
    }

    /// Override the approval policy applied during this turn.
    #[must_use]
    pub fn with_approval_policy(mut self, policy: ToolApprovalPolicy) -> Self {
        self.approval_policy = policy;
        self
    }

    /// Session identifier bound to this turn scope.
    #[must_use]
    pub fn session_id(&self) -> &str {
        self.workspace.session_id()
    }

    /// Turn sequence number bound to this turn scope.
    #[must_use]
    pub fn turn_id(&self) -> u64 {
        self.turn_id
    }

    /// Canonical session workspace boundary enforced by this turn scope.
    #[must_use]
    pub fn workspace(&self) -> &WorkspaceBoundary {
        &self.workspace
    }

    /// Compute the canonical [`TurnGrantScope`] for `(tool_name, arguments)` inside this turn.
    pub fn grant_scope_for(
        &self,
        tool_name: &str,
        arguments: Option<&Value>,
    ) -> Result<TurnGrantScope, ToolScopeError> {
        let tool_name = normalize_tool_name(tool_name)?;
        let (_, target_scope) = self.resolve_target(self.session_id(), &tool_name, arguments)?;
        Ok(TurnGrantScope::try_new(
            self.session_id(),
            self.turn_id,
            tool_name,
            target_scope,
        )?)
    }

    /// Validate session, turn, tool allowlist, canonical workspace confinement,
    /// and (when required by policy) an active turn-scoped permission grant.
    pub fn authorize_tool_call(
        &self,
        session_id: &str,
        turn_id: u64,
        tool_name: &str,
        arguments: Option<&Value>,
    ) -> Result<AuthorizedToolCall, ToolScopeError> {
        if session_id != self.session_id() {
            return Err(ToolScopeError::CrossSession {
                expected_session: self.session_id().to_string(),
                actual_session: session_id.to_string(),
            });
        }
        if turn_id != self.turn_id {
            return Err(ToolScopeError::TurnMismatch {
                expected_turn: self.turn_id,
                actual_turn: turn_id,
            });
        }
        let tool_name = normalize_tool_name(tool_name)?;
        if let Some(allowed) = &self.allowed_tools {
            if !allowed.contains(&tool_name) {
                return Err(ToolScopeError::ToolNotAllowed { tool_name });
            }
        }
        let (resolved_path, target_scope) =
            self.resolve_target(session_id, &tool_name, arguments)?;
        let grant = self.check_approval_grant(&tool_name, &target_scope)?;
        Ok(AuthorizedToolCall {
            session_id: session_id.to_string(),
            turn_id,
            tool_name,
            resolved_path,
            target_scope,
            grant,
        })
    }

    fn resolve_target(
        &self,
        session_id: &str,
        tool_name: &str,
        arguments: Option<&Value>,
    ) -> Result<(Option<PathBuf>, String), ToolScopeError> {
        TargetResolver {
            workspace: &self.workspace,
            session_id,
            tool_name,
            arguments,
        }
        .resolve()
    }

    /// Revoke every turn-scoped grant and pending scoped request for this turn.
    pub fn revoke(&self) -> usize {
        self.permission_store
            .revoke_turn(self.session_id(), self.turn_id)
    }

    /// Wrap this scope in an RAII guard that revokes the turn's grants on drop.
    #[must_use]
    pub fn into_guard(self) -> TurnScopeGuard {
        TurnScopeGuard { scope: self }
    }

    fn check_approval_grant(
        &self,
        tool_name: &str,
        target_scope: &str,
    ) -> Result<Option<TurnGrantAuthorization>, ToolScopeError> {
        let needs_grant = match self.approval_policy {
            ToolApprovalPolicy::WorkspaceOnly => false,
            ToolApprovalPolicy::RequireGrantForMutations => tool_requires_mutation_grant(tool_name),
            ToolApprovalPolicy::RequireGrantForAll => true,
        };
        if !needs_grant {
            return Ok(None);
        }
        let scope =
            TurnGrantScope::try_new(self.session_id(), self.turn_id, tool_name, target_scope)?;
        match self.permission_store.authorize_turn_tool(&scope) {
            TurnGrantDecision::Allowed(auth) => Ok(Some(auth)),
            TurnGrantDecision::Denied(err) => Err(ToolScopeError::PermissionDenied(err)),
        }
    }
}

/// RAII guard that revokes a turn's permission grants automatically when dropped.
pub struct TurnScopeGuard {
    scope: TurnToolScope,
}

impl TurnScopeGuard {
    /// Borrow the underlying [`TurnToolScope`].
    #[must_use]
    pub fn scope(&self) -> &TurnToolScope {
        &self.scope
    }

    /// Delegate to [`TurnToolScope::grant_scope_for`].
    pub fn grant_scope_for(
        &self,
        tool_name: &str,
        arguments: Option<&Value>,
    ) -> Result<TurnGrantScope, ToolScopeError> {
        self.scope.grant_scope_for(tool_name, arguments)
    }

    /// Delegate to [`TurnToolScope::authorize_tool_call`].
    pub fn authorize_tool_call(
        &self,
        session_id: &str,
        turn_id: u64,
        tool_name: &str,
        arguments: Option<&Value>,
    ) -> Result<AuthorizedToolCall, ToolScopeError> {
        self.scope
            .authorize_tool_call(session_id, turn_id, tool_name, arguments)
    }
}

impl Drop for TurnScopeGuard {
    fn drop(&mut self) {
        let _ = self.scope.revoke();
    }
}

fn normalize_tool_name(tool_name: &str) -> Result<String, ToolScopeError> {
    let trimmed = tool_name.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(ToolScopeError::InvalidToolName);
    }
    Ok(trimmed.to_string())
}

struct TargetResolver<'a> {
    workspace: &'a WorkspaceBoundary,
    session_id: &'a str,
    tool_name: &'a str,
    arguments: Option<&'a Value>,
}

impl TargetResolver<'_> {
    fn resolve(&self) -> Result<(Option<PathBuf>, String), ToolScopeError> {
        match classify_editor_tool(self.tool_name) {
            EditorToolClass::ReadFile | EditorToolClass::EditFile => self.resolve_file(),
            EditorToolClass::SearchFiles => {
                let resolved = self.resolve_or_root(&["path", "directory", "root"])?;
                let scope = resolved.to_string_lossy().into_owned();
                Ok((Some(resolved), scope))
            }
            EditorToolClass::Terminal => self.resolve_terminal(),
            EditorToolClass::Other => self.resolve_other(),
        }
    }

    fn resolve_file(&self) -> Result<(Option<PathBuf>, String), ToolScopeError> {
        let raw_path = self.optional_path(&["path", "file_path"])?.ok_or_else(|| {
            ToolScopeError::MissingTargetPath {
                tool_name: self.tool_name.to_string(),
            }
        })?;
        let resolved = self
            .workspace
            .validate_for_session(self.session_id, raw_path)?;
        for key in ["destination", "target_path", "new_path"] {
            if let Some(secondary) = self.optional_path(&[key])? {
                let _ = self
                    .workspace
                    .validate_for_session(self.session_id, secondary)?;
            }
        }
        let scope = resolved.to_string_lossy().into_owned();
        Ok((Some(resolved), scope))
    }

    fn resolve_terminal(&self) -> Result<(Option<PathBuf>, String), ToolScopeError> {
        let workdir = self.resolve_or_root(&["workdir", "cwd", "working_directory"])?;
        let mut scope = workdir.to_string_lossy().into_owned();
        if let Some(command) = extract_optional_command_arg(self.arguments, &["command", "code"]) {
            let sanitized = sanitize_command_scope(command)?;
            scope = format!("{scope}::{sanitized}");
        }
        Ok((Some(workdir), scope))
    }

    fn resolve_other(&self) -> Result<(Option<PathBuf>, String), ToolScopeError> {
        if let Some(raw) = self.optional_path(&["path", "file_path", "workdir", "cwd"])? {
            let resolved = self.workspace.validate_for_session(self.session_id, raw)?;
            let scope = resolved.to_string_lossy().into_owned();
            return Ok((Some(resolved), scope));
        }
        Ok((None, self.tool_name.to_string()))
    }

    fn resolve_or_root(&self, keys: &[&str]) -> Result<PathBuf, ToolScopeError> {
        match self.optional_path(keys)? {
            Some(raw) => Ok(self.workspace.validate_for_session(self.session_id, raw)?),
            None => Ok(self.workspace.root().to_path_buf()),
        }
    }

    fn optional_path(&self, keys: &[&str]) -> Result<Option<&str>, ToolScopeError> {
        extract_optional_path_arg(self.arguments, keys, self.tool_name)
    }
}

fn extract_optional_path_arg<'a>(
    arguments: Option<&'a Value>,
    keys: &[&str],
    tool_name: &str,
) -> Result<Option<&'a str>, ToolScopeError> {
    let Some(obj) = arguments.and_then(Value::as_object) else {
        return Ok(None);
    };
    for key in keys {
        let Some(value) = obj.get(*key) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        return value
            .as_str()
            .map(Some)
            .ok_or_else(|| ToolScopeError::MissingTargetPath {
                tool_name: tool_name.to_string(),
            });
    }
    Ok(None)
}

fn extract_optional_command_arg<'a>(
    arguments: Option<&'a Value>,
    keys: &[&str],
) -> Option<&'a str> {
    let obj = arguments.and_then(Value::as_object)?;
    for key in keys {
        if let Some(text) = obj.get(*key).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return Some(text);
            }
        }
    }
    None
}

fn sanitize_command_scope(command: &str) -> Result<String, WorkspaceBoundaryError> {
    let trimmed = command.trim();
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                return Err(WorkspaceBoundaryError::InvalidPath {
                    path: trimmed.to_string(),
                    reason: PathRejection::ControlCharacter,
                });
            }
            c => out.push(c),
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "tools_scope_tests.rs"]
mod tests;
