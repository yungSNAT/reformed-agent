// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Totals over saved session files for `reformed insights`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use hermes_core::UsageStats;
use serde_json::Value;

#[derive(Default)]
pub(super) struct InsightTotals {
    sessions: u64,
    messages: u64,
    input_tokens: u64,
    output_tokens: u64,
    cost_usd: f64,
    models: BTreeMap<String, u32>,
}

impl InsightTotals {
    /// Adds one `sessions/<name>.json`. Files saved before usage was recorded
    /// count without tokens. Files with `usage` at the top level name the
    /// tokens differently and give the cost in cents.
    pub(super) fn add(&mut self, data: &Value) {
        self.sessions += 1;
        self.messages += data["messages"].as_array().map_or(0, |all| all.len() as u64);
        let info = &data["session_info"];
        if let Ok(usage) = serde_json::from_value::<UsageStats>(info["usage"].clone()) {
            self.input_tokens += usage.prompt_tokens;
            self.output_tokens += usage.completion_tokens;
            self.cost_usd += usage.estimated_cost.unwrap_or(0.0);
        } else {
            let usage = &data["usage"];
            self.input_tokens += usage["input_tokens"].as_u64().unwrap_or(0);
            self.output_tokens += usage["output_tokens"].as_u64().unwrap_or(0);
            self.cost_usd += usage["cost"].as_f64().unwrap_or(0.0) / 100.0;
        }
        if let Some(model) = info["model"].as_str().or_else(|| data["model"].as_str()) {
            *self.models.entry(model.to_string()).or_insert(0) += 1;
        }
    }

    pub(super) fn report(&self) -> String {
        let total_tokens = self.input_tokens + self.output_tokens;
        let mut out = format!(
            "Sessions:       {}\nMessages:       {}\nInput tokens:   {}\nOutput tokens:  {}\nTotal tokens:   {total_tokens}\n",
            self.sessions, self.messages, self.input_tokens, self.output_tokens
        );
        if self.cost_usd > 0.0 {
            let _ = writeln!(out, "Estimated cost: ${:.4}", self.cost_usd);
        }
        if !self.models.is_empty() {
            out.push_str("\nModels Used:\n");
            let mut models: Vec<_> = self.models.iter().collect();
            models.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
            for (model, count) in models {
                let _ = writeln!(out, "  {model:30} {count:>5} session(s)");
            }
        }
        if self.sessions > 0 {
            let average = |total: u64| total as f64 / self.sessions as f64;
            let _ = write!(
                out,
                "\nAverages per session:\n  Messages: {:.1}\n  Tokens:   {:.0}\n",
                average(self.messages),
                average(total_tokens)
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn insights_add_up_the_usage_and_models_of_saved_sessions() {
        let mut totals = InsightTotals::default();
        assert_eq!(
            totals.report(),
            "Sessions:       0\nMessages:       0\nInput tokens:   0\nOutput tokens:  0\nTotal tokens:   0\n"
        );
        let usage = json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15});
        let mut priced = usage.clone();
        priced["estimated_cost"] = json!(0.25);
        let messages = json!([{"role": "User"}, {"role": "Assistant"}]);
        for data in [
            json!({"session_info": {"model": "rare", "usage": usage}, "messages": messages}),
            json!({"session_info": {"model": "used", "usage": priced}, "messages": messages}),
            json!({"session_info": {"model": "used", "usage": priced}, "messages": []}),
            json!({"model": "used"}),
            json!({"session_info": {}}),
        ] {
            totals.add(&data);
        }
        assert_eq!(
            totals.report(),
            "Sessions:       5\nMessages:       4\nInput tokens:   30\nOutput tokens:  15\nTotal tokens:   45\n\
             Estimated cost: $0.5000\n\nModels Used:\n\
             \x20 used                               3 session(s)\n\
             \x20 rare                               1 session(s)\n\n\
             Averages per session:\n  Messages: 0.8\n  Tokens:   9\n"
        );
    }
}
