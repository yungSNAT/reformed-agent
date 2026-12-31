// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// ---------------------------------------------------------------------------
// ToolRegistry
// ---------------------------------------------------------------------------

/// Handler returning `Ok(None)` when cancelled by Stop before finishing.
type StoppableHandler = Arc<dyn Fn(Value) -> Result<Option<String>, ToolError> + Send + Sync>;

/// A single tool entry in the registry.
#[derive(Clone)]
pub struct ToolEntry {
    /// The tool's JSON Schema descriptor.
    pub schema: ToolSchema,
    /// A handler function: takes a JSON Value and returns the tool output string.
    pub handler: Arc<dyn Fn(Value) -> Result<String, ToolError> + Send + Sync>,
    stoppable: Option<StoppableHandler>,
}

impl std::fmt::Debug for ToolEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolEntry")
            .field("schema", &self.schema)
            .field("handler", &"<function>")
            .finish()
    }
}

impl ToolEntry {
    /// Invoke this tool, returning `Ok(None)` only for a stoppable handler that
    /// stopped before finishing.
    pub(crate) fn invoke(&self, params: Value) -> Result<Option<String>, ToolError> {
        match &self.stoppable {
            Some(handler) => handler(params),
            None => (self.handler)(params).map(Some),
        }
    }
}

/// A simple registry mapping tool names to their schemas and handlers.
///
/// The full-featured implementation lives in `hermes-tools`; this minimal
/// version exists so the agent loop can be tested and used independently.
#[derive(Debug, Clone)]
pub struct ToolRegistry {
    tools: HashMap<String, ToolEntry>,
}

impl ToolRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self {
            tools: HashMap::new(),
        }
    }

    /// Register a tool.
    pub fn register(
        &mut self,
        name: impl Into<String>,
        schema: ToolSchema,
        handler: Arc<dyn Fn(Value) -> Result<String, ToolError> + Send + Sync>,
    ) {
        self.tools.insert(
            name.into(),
            ToolEntry {
                schema,
                handler,
                stoppable: None,
            },
        );
    }

    /// Register a tool that can report cooperative cancellation by returning `Ok(None)`.
    pub fn register_stoppable(
        &mut self,
        name: impl Into<String>,
        schema: ToolSchema,
        handler: StoppableHandler,
    ) {
        let fallback = Arc::clone(&handler);
        self.tools.insert(
            name.into(),
            ToolEntry {
                schema,
                handler: Arc::new(move |params| {
                    fallback(params)?.ok_or_else(|| {
                        ToolError::ExecutionFailed("tool stopped before it finished".to_string())
                    })
                }),
                stoppable: Some(handler),
            },
        );
    }

    /// Look up a tool by name.
    pub fn get(&self, name: &str) -> Option<&ToolEntry> {
        self.tools.get(name)
    }

    /// Return all registered tool schemas.
    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.tools.values().map(|e| e.schema.clone()).collect()
    }

    /// Return all registered tool names.
    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    /// Keep only the tools named in `offered`, the list a run shows the
    /// model, so a run given no list of its own (the background review, a
    /// sub-agent) cannot reach a tool that list leaves out.
    pub fn retain_offered(&mut self, offered: &[ToolSchema]) {
        let allowed: std::collections::HashSet<&str> =
            offered.iter().map(|schema| schema.name.as_str()).collect();
        self.tools
            .retain(|name, _| allowed.contains(name.as_str()));
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

