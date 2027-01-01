// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Exa and Parallel search through their public MCP servers, which need no API key.

use async_trait::async_trait;
use hermes_core::ToolError;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::hosted_mcp::HostedMcp;
use super::search_rows::{search_output, truncate_chars, SearchHit, SEARCH_LIMIT};
use crate::tools::web::WebSearchBackend;

const EXA_URL: &str = "https://mcp.exa.ai/mcp";
const PARALLEL_URL: &str = "https://search.parallel.ai/mcp";
/// Exa refuses an objective past 4096 characters.
const MAX_OBJECTIVE_CHARS: usize = 2000;
const EXA_SEPARATOR: &str = "\n---\n";
const EXA_TITLE: &str = "Title:";
/// Exa says in words that it found nothing.
const EXA_NO_RESULTS: &str = "No search results found";

/// Both servers need to be told what the search is for. `web_search` has only the query to say it
/// with, and the category that neither takes as an argument.
fn objective(query: &str, category: Option<&str>) -> String {
    let query = truncate_chars(query, MAX_OBJECTIVE_CHARS);
    match category {
        Some(category) => format!("{query} (category: {category})"),
        None => query,
    }
}

pub(super) struct HostedExaSearch {
    mcp: HostedMcp,
}

impl HostedExaSearch {
    pub(super) fn new() -> Result<Self, ToolError> {
        Self::with_url(EXA_URL)
    }

    fn with_url(url: &str) -> Result<Self, ToolError> {
        Ok(Self {
            mcp: HostedMcp::new("Exa", url)?,
        })
    }
}

#[async_trait]
impl WebSearchBackend for HostedExaSearch {
    async fn search(
        &self,
        query: &str,
        num_results: usize,
        category: Option<&str>,
    ) -> Result<String, ToolError> {
        let limit = num_results.clamp(1, SEARCH_LIMIT);
        let arguments = json!({
            "query": query,
            "numResults": limit,
            "objective": objective(query, category),
        });
        let text = self.mcp.call("web_search_exa", arguments).await?;
        let hits = exa_hits(&text);
        if hits.is_empty() && !text.contains(EXA_NO_RESULTS) {
            return Err(self.mcp.error("returned an unreadable answer"));
        }
        Ok(search_output("exa", hits, limit))
    }
}

/// Whether `part` opens with a result's title and link. A page's own text can hold a rule, and a
/// title below it.
fn is_exa_result(part: &str) -> bool {
    let mut lines = part.trim_start().lines();
    let mut next_is = |label| lines.next().is_some_and(|line| line.starts_with(label));
    next_is(EXA_TITLE) && next_is("URL:")
}

/// The results in Exa's text answer, which has a rule between them.
fn exa_hits(text: &str) -> Vec<SearchHit> {
    let mut blocks: Vec<String> = Vec::new();
    for part in text.split(EXA_SEPARATOR) {
        match blocks.last_mut() {
            Some(block) if !is_exa_result(part) => {
                block.push_str(EXA_SEPARATOR);
                block.push_str(part);
            }
            _ => blocks.push(part.to_owned()),
        }
    }
    blocks.iter().filter_map(|block| exa_hit(block)).collect()
}

/// One result: labelled lines, then the page's text. A note from Exa can come before the title.
fn exa_hit(block: &str) -> Option<SearchHit> {
    let mut lines = block
        .lines()
        .skip_while(|line| !line.starts_with(EXA_TITLE))
        .peekable();
    let mut hit = SearchHit::default();
    while let Some((label, value)) = lines.peek().and_then(|line| line.split_once(':')) {
        let value = value.trim();
        let value = if value == "N/A" { "" } else { value };
        match label {
            "Title" => hit.title = value.to_owned(),
            "URL" => hit.url = value.to_owned(),
            "Published" => hit.published = value.to_owned(),
            "Author" => {}
            _ => break,
        }
        lines.next();
    }
    let body = lines.collect::<Vec<_>>().join("\n");
    let body = body.trim();
    hit.description = body
        .strip_prefix("Highlights:")
        .unwrap_or(body)
        .trim()
        .to_owned();
    (!hit.url.is_empty()).then_some(hit)
}

pub(super) struct HostedParallelSearch {
    mcp: HostedMcp,
    /// Parallel counts its free quota by this and asks for one id per conversation. It is random
    /// and says nothing about the user.
    session_id: String,
}

#[derive(Deserialize)]
struct ParallelAnswer {
    results: Vec<ParallelRow>,
}

#[derive(Deserialize)]
struct ParallelRow {
    url: Option<String>,
    title: Option<String>,
    publish_date: Option<String>,
    excerpts: Option<Vec<String>>,
}

impl From<ParallelRow> for SearchHit {
    fn from(row: ParallelRow) -> Self {
        Self {
            title: row.title.unwrap_or_default(),
            url: row.url.unwrap_or_default(),
            description: row.excerpts.unwrap_or_default().join("\n…\n"),
            published: row.publish_date.unwrap_or_default(),
        }
    }
}

impl HostedParallelSearch {
    pub(super) fn new() -> Result<Self, ToolError> {
        Self::with_url(PARALLEL_URL)
    }

    fn with_url(url: &str) -> Result<Self, ToolError> {
        Ok(Self {
            mcp: HostedMcp::new("Parallel", url)?,
            session_id: Uuid::new_v4().simple().to_string(),
        })
    }
}

#[async_trait]
impl WebSearchBackend for HostedParallelSearch {
    async fn search(
        &self,
        query: &str,
        num_results: usize,
        category: Option<&str>,
    ) -> Result<String, ToolError> {
        let arguments = json!({
            "objective": objective(query, category),
            "search_queries": [query],
            "session_id": self.session_id,
        });
        let text = self.mcp.call("web_search", arguments).await?;
        let answer: ParallelAnswer = serde_json::from_str(&text)
            .map_err(|_| self.mcp.error("returned an unreadable answer"))?;
        // Parallel takes no number of results and sends about ten.
        let limit = num_results.clamp(1, SEARCH_LIMIT);
        let hits = answer.results.into_iter().map(SearchHit::from);
        Ok(search_output("parallel", hits, limit))
    }
}

#[cfg(test)]
#[path = "hosted_search_tests.rs"]
mod tests;
