// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

impl AgentLoop {
    pub(super) fn notify_post_tool_results(
        &self,
        tool_calls: &[ToolCall],
        results: &[ToolResult],
        total_turns: u32,
    ) {
        for res in results {
            let Some(tc) = tool_calls.iter().find(|tc| tc.id == res.tool_call_id) else {
                continue;
            };
            let tc_ctx = serde_json::json!({
                "tool": &tc.function.name,
                "is_error": res.is_error,
                "turn": total_turns,
            });
            self.invoke_hook(HookType::PostToolCall, &tc_ctx);
            if let Some(ref cb) = self.callbacks.on_tool_complete {
                cb(&tc.function.name, &res.content);
            }
            if let Some(ref cb) = self.callbacks.on_tool_outcome {
                cb(&tc.function.name, &res.content, res.is_error);
            }
            if let Some(ref cb) = self.callbacks.on_tool_call_outcome {
                cb(&tc.id, &tc.function.name, &res.content, res.is_error);
            }
        }
    }

    pub(super) fn apply_budget_pressure_to_tool_results(
        &self,
        total_turns: u32,
        results: &mut [ToolResult],
    ) {
        let w = budget_pressure_text(
            total_turns,
            self.config.max_turns,
            self.config.budget_caution_threshold,
            self.config.budget_warning_threshold,
            self.config.budget_pressure_enabled,
        );
        if let Some(ref text) = w {
            tracing::info!("{}", text);
        }
        inject_budget_pressure_into_last_tool_result(results, w.as_deref());
    }

    pub(super) fn emit_context_pressure_warning_if_needed(
        &self,
        ctx: &ContextManager,
        warned_at: &mut f64,
        last_warn_at: &mut Option<Instant>,
        last_warn_percent: &mut f64,
    ) {
        let total_chars = ctx.total_chars();
        let threshold = ((ctx.max_context_chars().max(1) as f64) * 0.8).max(1.0) as usize;
        let progress = total_chars as f64 / threshold as f64;
        let tier = if progress >= 0.95 {
            0.95
        } else if progress >= 0.85 {
            0.85
        } else {
            0.0
        };
        if Self::should_emit_context_pressure_warning(
            progress,
            tier,
            warned_at,
            last_warn_at,
            last_warn_percent,
        ) {
            let message = format!(
                "Context pressure {:.0}% of compaction threshold ({} / {})",
                progress * 100.0,
                total_chars,
                threshold
            );
            tracing::warn!("{}", message);
            self.emit_status("lifecycle", &message);
        }
    }

}
