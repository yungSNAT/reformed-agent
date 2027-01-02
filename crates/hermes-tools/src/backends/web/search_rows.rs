// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What the backends of public, untrusted search services share: limits, the objective they send
//! and the shape of their output.

use hermes_core::ToolError;
use reqwest::Response;
use serde_json::json;
use url::Url;

use super::{ranked_search_results, search_result, source_quality_summary};

pub(super) const SEARCH_LIMIT: usize = 20;
pub(super) const MAX_RESPONSE_BYTES: usize = 512 * 1024;
pub(super) const MAX_RAW_RESULTS: usize = 40;
pub(super) const MAX_TITLE_CHARS: usize = 300;
pub(super) const MAX_URL_BYTES: usize = 2048;
pub(super) const MAX_DESCRIPTION_CHARS: usize = 2000;
/// The longest objective that Keenable takes, which is the shortest limit of the services.
const MAX_OBJECTIVE_CHARS: usize = 1000;
/// `2026-03-26`, without the time that some providers add.
const DATE_CHARS: usize = 10;

/// One search hit as a provider sent it, before any limit applies.
#[derive(Debug, Default, PartialEq)]
pub(super) struct SearchHit {
    pub(super) title: String,
    pub(super) url: String,
    pub(super) description: String,
    pub(super) published: String,
}

pub(super) fn truncate_chars(input: &str, max_chars: usize) -> String {
    input.chars().take(max_chars).collect()
}

/// What the search is for. The services rank by this text and have no argument for the category, so
/// it is named here. A long query makes room for it.
pub(super) fn objective(query: &str, category: Option<&str>) -> String {
    let category = category.map_or_else(String::new, |name| format!(" (category: {name})"));
    let room = MAX_OBJECTIVE_CHARS.saturating_sub(category.chars().count());
    let objective = truncate_chars(query, room) + &category;
    truncate_chars(&objective, MAX_OBJECTIVE_CHARS)
}

fn is_allowed_result_url(raw: &str) -> bool {
    raw.len() <= MAX_URL_BYTES
        && Url::parse(raw).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// The tool output for `hits`: web links only, cut to the limits above, best sources first.
pub(super) fn search_output(
    provider: &str,
    hits: impl IntoIterator<Item = SearchHit>,
    limit: usize,
) -> String {
    let rows = hits
        .into_iter()
        .take(MAX_RAW_RESULTS)
        .filter(|hit| is_allowed_result_url(hit.url.trim()))
        .enumerate()
        .map(|(index, hit)| {
            let mut row = search_result(
                truncate_chars(&hit.title, MAX_TITLE_CHARS),
                hit.url.trim(),
                truncate_chars(&hit.description, MAX_DESCRIPTION_CHARS),
                None,
                index + 1,
            );
            if !hit.published.is_empty() {
                row["published"] = json!(truncate_chars(&hit.published, DATE_CHARS));
            }
            row
        })
        .collect();
    let results: Vec<_> = ranked_search_results(rows)
        .into_iter()
        .take(limit)
        .collect();
    json!({
        "provider": provider,
        "source_quality_summary": source_quality_summary(&results),
        "results": results,
    })
    .to_string()
}

/// The body of `response`, refused once it passes `max_bytes`.
pub(super) async fn read_bounded_body(
    mut response: Response,
    provider: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, ToolError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        ToolError::ExecutionFailed(format!("Failed to read {provider} search response: {e}"))
    })? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ToolError::ExecutionFailed(format!(
                "{provider} search response exceeded {max_bytes}-byte limit"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn hit(url: &str, published: &str) -> SearchHit {
        SearchHit {
            title: "A".into(),
            url: url.into(),
            description: "Text".into(),
            published: published.into(),
        }
    }

    #[test]
    fn output_keeps_web_links_and_shows_a_known_date_without_its_time() {
        let hits = [
            hit("file:///etc/passwd", ""),
            hit(" https://example.com/one ", "2026-03-26T00:00:00Z"),
            hit("https://example.com/two", ""),
        ];
        let output: Value = serde_json::from_str(&search_output("exa", hits, 5)).unwrap();
        assert_eq!(output["provider"], "exa");
        assert_eq!(output["source_quality_summary"]["secondary"], 2);
        let rows = output["results"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["url"], "https://example.com/one");
        assert_eq!(rows[0]["published"], "2026-03-26");
        assert_eq!(rows[0]["original_position"], 1);
        assert_eq!(rows[1]["original_position"], 2);
        assert!(rows[1].get("published").is_none());
    }

    #[test]
    fn an_objective_fits_the_limit_and_keeps_its_category() {
        assert_eq!(objective("rust", None), "rust");
        assert_eq!(objective("rust", Some("news")), "rust (category: news)");
        let long = "é".repeat(MAX_OBJECTIVE_CHARS + 1);
        assert_eq!(objective(&long, None).chars().count(), MAX_OBJECTIVE_CHARS);
        let cut = objective(&long, Some("news"));
        assert_eq!(cut.chars().count(), MAX_OBJECTIVE_CHARS);
        assert!(cut.ends_with("é (category: news)"));
        let only_category = objective("rust", Some(&long));
        assert_eq!(only_category.chars().count(), MAX_OBJECTIVE_CHARS);
    }

    #[test]
    fn a_result_url_is_held_to_its_length_limit() {
        let longest = format!("https://example.com/{}", "x".repeat(MAX_URL_BYTES - 20));
        assert_eq!(longest.len(), MAX_URL_BYTES);
        assert!(is_allowed_result_url(&longest));
        assert!(!is_allowed_result_url(&format!("{longest}x")));
    }
}
