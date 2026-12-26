// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Search backend HTTP error sanitisation and result-list extraction.
//!
//! Search providers never reflect raw upstream HTTP error bodies (which may
//! contain credentials, internal headers, HTML or prompt-injection content)
//! into tool output.

use hermes_core::ToolError;
use reqwest::StatusCode;
use serde_json::Value;

/// Build a status-only error for non-success upstream search HTTP responses.
///
/// Upstream response bodies are intentionally omitted; a fixed hint per
/// status class says what to fix instead.
pub fn sanitize_search_http_error(backend: &str, status: StatusCode) -> ToolError {
    let code = status.as_u16();
    let hint = match code {
        401 | 403 => ": check the API key",
        402 => ": account credit exhausted",
        429 => ": rate limit or quota reached, retry later",
        500..=599 => ": provider fault, retry later",
        _ => "",
    };
    ToolError::ExecutionFailed(format!("{backend} API error (HTTP {code}){hint}"))
}

/// Check the status of a search-backend response and read its body.
///
/// A non-success status yields the sanitised, status-only error from
/// [`sanitize_search_http_error`]; the upstream body is never read in that case.
pub(super) async fn read_success_body(
    resp: reqwest::Response,
    label: &str,
) -> Result<String, ToolError> {
    let status = resp.status();
    if !status.is_success() {
        return Err(sanitize_search_http_error(label, status));
    }
    resp.text()
        .await
        .map_err(|e| ToolError::ExecutionFailed(format!("Failed to read {label} response: {e}")))
}

/// Return the JSON object entries of the first array found at `pointers`.
///
/// Fails only if `response` is not a JSON object. A reply with no array
/// yields no results, and non-object entries are skipped.
pub fn extract_search_result_objects<'a>(
    backend: &str,
    response: &'a Value,
    pointers: &[&str],
) -> Result<Vec<&'a Value>, ToolError> {
    if !response.is_object() {
        return Err(ToolError::ExecutionFailed(format!(
            "{backend} returned malformed search response"
        )));
    }
    Ok(pointers
        .iter()
        .find_map(|ptr| response.pointer(ptr).and_then(Value::as_array))
        .into_iter()
        .flatten()
        .filter(|item| item.is_object())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sanitize_search_http_error_reports_status_and_fixed_hint_only() {
        for (status, expected) in [
            (401, "X API error (HTTP 401): check the API key"),
            (403, "X API error (HTTP 403): check the API key"),
            (402, "X API error (HTTP 402): account credit exhausted"),
            (
                429,
                "X API error (HTTP 429): rate limit or quota reached, retry later",
            ),
            (500, "X API error (HTTP 500): provider fault, retry later"),
            (599, "X API error (HTTP 599): provider fault, retry later"),
            (404, "X API error (HTTP 404)"),
            (499, "X API error (HTTP 499)"),
        ] {
            let err = sanitize_search_http_error("X", StatusCode::from_u16(status).unwrap());
            assert_eq!(
                err.to_string(),
                format!("Tool execution failed: {expected}")
            );
        }
    }

    #[test]
    fn extract_search_result_objects_skips_bad_entries_and_rejects_non_object_root() {
        let pointers = &["/results", "/data/web"];

        let non_object = json!(["not", "an", "object"]);
        assert!(
            extract_search_result_objects("Parallel", &non_object, pointers)
                .unwrap_err()
                .to_string()
                .contains("Parallel returned malformed search response")
        );

        for no_array in [json!({"status": "ok"}), json!({"results": "not-an-array"})] {
            assert!(
                extract_search_result_objects("Parallel", &no_array, pointers)
                    .unwrap()
                    .is_empty()
            );
        }

        let bad_entry = json!({"results": [{"title": "ok"}, "stray-string", 3]});
        let rows = extract_search_result_objects("Parallel", &bad_entry, pointers).unwrap();
        assert_eq!(rows, vec![&json!({"title": "ok"})]);

        let nested_ok = json!({"data": {"web": [{"url": "https://example.com", "title": "Hi"}]}});
        let rows = extract_search_result_objects("Parallel", &nested_ok, pointers).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["title"], "Hi");
    }

    async fn serve_once(raw: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let url = format!("http://{}/", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            sock.write_all(raw.as_bytes()).await.expect("write");
        });
        url
    }

    #[tokio::test]
    async fn read_success_body_returns_the_body_on_success() {
        let url =
            serve_once("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello")
                .await;
        let resp = reqwest::get(&url).await.expect("response");
        assert_eq!(read_success_body(resp, "X").await.unwrap(), "hello");
    }

    #[tokio::test]
    async fn read_success_body_sanitises_a_failure_status() {
        let url = serve_once(
            "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecret",
        )
        .await;
        let resp = reqwest::get(&url).await.expect("response");
        let err = read_success_body(resp, "X").await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "Tool execution failed: X API error (HTTP 429): rate limit or quota reached, retry later"
        );
    }

    #[tokio::test]
    async fn read_success_body_labels_a_truncated_body() {
        let url =
            serve_once("HTTP/1.1 200 OK\r\nContent-Length: 50\r\nConnection: close\r\n\r\nshort")
                .await;
        let resp = reqwest::get(&url).await.expect("response");
        let err = read_success_body(resp, "X extract").await.unwrap_err();
        assert!(
            err.to_string()
                .starts_with("Tool execution failed: Failed to read X extract response: "),
            "{err}"
        );
    }
}
