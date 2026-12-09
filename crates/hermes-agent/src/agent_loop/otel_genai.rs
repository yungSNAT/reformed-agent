//! OpenTelemetry GenAI semantic-convention span helpers (`A5` OTLP interop).
//!
//! Emits standard `gen_ai.*` attributes on `hermes.llm` and `hermes.tool`
//! `tracing` spans so any OTLP collector or telemetry consumer (including
//! BigSister's OTLP importer) can attribute model usage, cache hits, session
//! scope and tool calls without exposing prompts, tool arguments or outputs.

use hermes_core::UsageStats;

/// Starts a `hermes.llm` span carrying both legacy Hermes fields and standard
/// OpenTelemetry GenAI inference attributes (`gen_ai.operation.name = "chat"`).
pub(crate) fn start_llm_span(
    turn: u32,
    request_model: &str,
    session_id: &str,
    streaming: bool,
) -> tracing::Span {
    let span = tracing::info_span!(
        "hermes.llm",
        turn = turn,
        request_model = %request_model,
        response_model = tracing::field::Empty,
        api_time_ms = tracing::field::Empty,
        finish_reason = tracing::field::Empty,
        tool_call_count = tracing::field::Empty,
        streaming = streaming,
        "gen_ai.operation.name" = "chat",
        "gen_ai.request.model" = %request_model,
        "gen_ai.response.model" = tracing::field::Empty,
        "gen_ai.conversation.id" = tracing::field::Empty,
        "gen_ai.usage.input_tokens" = tracing::field::Empty,
        "gen_ai.usage.output_tokens" = tracing::field::Empty,
        "gen_ai.usage.cache_read.input_tokens" = tracing::field::Empty,
        "gen_ai.usage.cache_write.input_tokens" = tracing::field::Empty,
    );
    if !session_id.is_empty() {
        span.record("gen_ai.conversation.id", session_id);
    }
    span
}

/// Records LLM response metadata and observed token usage onto `span`.
///
/// Only records `gen_ai.usage.*` counters when `usage` is `Some(_)`, never
/// fabricating zero usage when a provider omitted usage statistics.
pub(crate) fn record_llm_response(
    span: &tracing::Span,
    response_model: &str,
    api_time_ms: u64,
    finish_reason: Option<&str>,
    tool_call_count: usize,
    usage: Option<&UsageStats>,
) {
    span.record("response_model", response_model);
    span.record("api_time_ms", api_time_ms);
    if let Some(reason) = finish_reason {
        span.record("finish_reason", reason);
    }
    span.record("tool_call_count", tool_call_count);
    if !response_model.is_empty() {
        span.record("gen_ai.response.model", response_model);
    }
    if let Some(u) = usage {
        span.record("gen_ai.usage.input_tokens", u.prompt_tokens);
        span.record("gen_ai.usage.output_tokens", u.completion_tokens);
        if u.cache_read_tokens.saturating_add(u.cache_write_tokens) <= u.prompt_tokens {
            span.record("gen_ai.usage.cache_read.input_tokens", u.cache_read_tokens);
            span.record(
                "gen_ai.usage.cache_write.input_tokens",
                u.cache_write_tokens,
            );
        }
    }
}

/// Starts a `hermes.tool` span carrying standard OpenTelemetry GenAI tool
/// attributes (`gen_ai.operation.name = "execute_tool"`).
///
/// Never records tool arguments or outputs to prevent secret leakage.
pub(crate) fn start_tool_span(tool_name: &str, call_id: &str, session_id: &str) -> tracing::Span {
    let span = tracing::info_span!(
        "hermes.tool",
        "gen_ai.operation.name" = "execute_tool",
        "gen_ai.tool.name" = %tool_name,
        "gen_ai.tool.call.id" = %call_id,
        "gen_ai.conversation.id" = tracing::field::Empty,
    );
    if !session_id.is_empty() {
        span.record("gen_ai.conversation.id", session_id);
    }
    span
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Default)]
    struct Capture(Arc<Mutex<Vec<(String, BTreeMap<String, String>)>>>);

    struct FieldMap(BTreeMap<String, String>);

    impl Visit for FieldMap {
        fn record_u64(&mut self, field: &Field, value: u64) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }
        fn record_bool(&mut self, field: &Field, value: bool) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    impl<S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>>
        tracing_subscriber::Layer<S> for Capture
    {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            id: &tracing::span::Id,
            ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fm = FieldMap(BTreeMap::new());
            attrs.record(&mut fm);
            if let Some(span) = ctx.span(id) {
                span.extensions_mut().insert(fm.0);
            }
        }

        fn on_record(
            &self,
            id: &tracing::span::Id,
            values: &tracing::span::Record<'_>,
            ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if let Some(span) = ctx.span(id) {
                let mut exts = span.extensions_mut();
                if let Some(map) = exts.get_mut::<BTreeMap<String, String>>() {
                    let mut fm = FieldMap(std::mem::take(map));
                    values.record(&mut fm);
                    *map = fm.0;
                }
            }
        }

        fn on_close(&self, id: tracing::span::Id, ctx: tracing_subscriber::layer::Context<'_, S>) {
            if let Some(span) = ctx.span(&id) {
                let name = span.name().to_owned();
                let fields = span
                    .extensions()
                    .get::<BTreeMap<String, String>>()
                    .cloned()
                    .unwrap_or_default();
                self.0.lock().expect("lock").push((name, fields));
            }
        }
    }

    #[test]
    fn llm_and_tool_spans_emit_genai_otlp_attributes_without_fabricating_missing_usage() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let sub = tracing_subscriber::registry().with(Capture(Arc::clone(&recorded)));
        tracing::subscriber::with_default(sub, || {
            let usage = UsageStats {
                prompt_tokens: 1200,
                completion_tokens: 340,
                total_tokens: 1540,
                estimated_cost: None,
                cache_read_tokens: 500,
                cache_write_tokens: 200,
            };
            let s1 = start_llm_span(1, "claude-sonnet-4-6", "sess-42", false);
            record_llm_response(&s1, "claude-sonnet-4-6", 250, Some("stop"), 2, Some(&usage));
            drop(s1);

            let s2 = start_llm_span(2, "gpt-6-sol", "", true);
            record_llm_response(&s2, "", 100, None, 0, None);
            drop(s2);

            let bad_cache = UsageStats {
                prompt_tokens: 100,
                completion_tokens: 20,
                total_tokens: 120,
                estimated_cost: None,
                cache_read_tokens: 80,
                cache_write_tokens: 50,
            };
            let s3 = start_llm_span(3, "gpt-6-sol", "sess-bad", false);
            record_llm_response(&s3, "gpt-6-sol", 50, Some("stop"), 0, Some(&bad_cache));
            drop(s3);

            let t1 = start_tool_span("read_file", "call-9", "sess-42");
            drop(t1);
            let t2 = start_tool_span("grep", "call-10", "");
            drop(t2);
        });

        let spans = recorded.lock().expect("lock");
        assert_eq!(spans.len(), 5);

        let (name0, f0) = &spans[0];
        assert_eq!(name0, "hermes.llm");
        assert_eq!(
            f0.get("gen_ai.operation.name").map(String::as_str),
            Some("chat")
        );
        assert_eq!(
            f0.get("gen_ai.request.model").map(String::as_str),
            Some("claude-sonnet-4-6")
        );
        assert_eq!(
            f0.get("gen_ai.response.model").map(String::as_str),
            Some("claude-sonnet-4-6")
        );
        assert_eq!(
            f0.get("gen_ai.conversation.id").map(String::as_str),
            Some("sess-42")
        );
        assert_eq!(
            f0.get("gen_ai.usage.input_tokens").map(String::as_str),
            Some("1200")
        );
        assert_eq!(
            f0.get("gen_ai.usage.output_tokens").map(String::as_str),
            Some("340")
        );
        assert_eq!(
            f0.get("gen_ai.usage.cache_read.input_tokens")
                .map(String::as_str),
            Some("500")
        );
        assert_eq!(
            f0.get("gen_ai.usage.cache_write.input_tokens")
                .map(String::as_str),
            Some("200")
        );

        let (_, f1) = &spans[1];
        assert!(!f1.contains_key("gen_ai.conversation.id"));
        assert!(!f1.contains_key("gen_ai.response.model"));
        assert!(!f1.contains_key("gen_ai.usage.input_tokens"));
        assert!(!f1.contains_key("gen_ai.usage.output_tokens"));

        let (_, f2) = &spans[2];
        assert_eq!(
            f2.get("gen_ai.usage.input_tokens").map(String::as_str),
            Some("100")
        );
        assert!(!f2.contains_key("gen_ai.usage.cache_read.input_tokens"));
        assert!(!f2.contains_key("gen_ai.usage.cache_write.input_tokens"));

        let (name3, f3) = &spans[3];
        assert_eq!(name3, "hermes.tool");
        assert_eq!(
            f3.get("gen_ai.operation.name").map(String::as_str),
            Some("execute_tool")
        );
        assert_eq!(
            f3.get("gen_ai.tool.name").map(String::as_str),
            Some("read_file")
        );
        assert_eq!(
            f3.get("gen_ai.tool.call.id").map(String::as_str),
            Some("call-9")
        );
        assert_eq!(
            f3.get("gen_ai.conversation.id").map(String::as_str),
            Some("sess-42")
        );
        assert!(!f3.contains_key("gen_ai.tool.call.arguments"));

        let (_, f4) = &spans[4];
        assert!(!f4.contains_key("gen_ai.conversation.id"));
    }
}
