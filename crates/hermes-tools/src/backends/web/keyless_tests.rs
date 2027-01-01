// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use serde_json::json;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy)]
enum Reply {
    Found,
    Nothing,
    Fails(&'static str),
    Hangs,
}

type Asked = Arc<Mutex<Vec<(&'static str, String, usize, Option<String>)>>>;

struct Scripted {
    name: &'static str,
    reply: Reply,
    asked: Asked,
}

#[async_trait]
impl WebSearchBackend for Scripted {
    async fn search(
        &self,
        query: &str,
        num_results: usize,
        category: Option<&str>,
    ) -> Result<String, ToolError> {
        let call = (
            self.name,
            query.to_owned(),
            num_results,
            category.map(str::to_owned),
        );
        self.asked.lock().unwrap().push(call);
        let results = match self.reply {
            Reply::Found => json!([{"url": "https://example.com"}]),
            Reply::Nothing => json!([]),
            Reply::Fails(reason) => return Err(ToolError::ExecutionFailed(reason.into())),
            Reply::Hangs => std::future::pending().await,
        };
        Ok(json!({"provider": self.name, "results": results}).to_string())
    }
}

/// Searches Keenable, Exa and Parallel, which give `replies`. Returns the outcome and who was asked.
async fn search(replies: [Reply; 3]) -> (Result<Value, String>, Vec<&'static str>) {
    let asked = Asked::default();
    let providers = ["keenable", "exa", "parallel"]
        .into_iter()
        .zip(replies)
        .map(|(name, reply)| {
            let asked = asked.clone();
            let provider = Scripted { name, reply, asked };
            (name, Box::new(provider) as Box<dyn WebSearchBackend>)
        })
        .collect();
    let keyless = KeylessSearchBackend {
        providers,
        timeout: Duration::from_millis(50),
    };
    let outcome = keyless.search("rust", 3, Some("news")).await;
    let asked = asked.lock().unwrap();
    for (_, query, num_results, category) in asked.iter() {
        assert_eq!((query.as_str(), *num_results), ("rust", 3));
        assert_eq!(category.as_deref(), Some("news"));
    }
    (
        outcome
            .map(|output| serde_json::from_str(&output).unwrap())
            .map_err(|err| err.to_string()),
        asked.iter().map(|call| call.0).collect(),
    )
}

#[tokio::test]
async fn the_first_provider_with_results_answers() {
    use Reply::{Fails, Found, Hangs, Nothing};
    for (replies, expected) in [
        ([Found, Found, Found], &["keenable"][..]),
        ([Fails("HTTP 429"), Found, Found], &["keenable", "exa"]),
        ([Nothing, Found, Found], &["keenable", "exa"]),
        (
            [Hangs, Fails("down"), Found],
            &["keenable", "exa", "parallel"],
        ),
    ] {
        let (answer, asked) = search(replies).await;
        let answer = answer.unwrap();
        assert_eq!(asked, expected);
        assert_eq!(answer["provider"], *expected.last().unwrap());
        assert!(answer.get("unavailable").is_none());
    }
}

#[tokio::test]
async fn nobody_answering_names_every_reason() {
    let replies = [Reply::Fails("HTTP 429"), Reply::Hangs, Reply::Fails("down")];
    let (answer, _) = search(replies).await;
    assert_eq!(
        answer.unwrap_err(),
        "Tool execution failed: No keyless search provider answered. \
         keenable: HTTP 429; exa: Tool timed out: no answer in 50ms; parallel: down. \
         Retry later, or set the API key of a search provider, such as EXA_API_KEY"
    );
}

#[tokio::test]
async fn finding_nothing_is_an_answer_that_says_who_was_not_heard() {
    let (answer, asked) = search([Reply::Nothing; 3]).await;
    assert_eq!(
        answer.unwrap(),
        json!({"provider": "keenable", "results": []})
    );
    assert_eq!(asked.len(), 3);

    let (answer, _) = search([Reply::Fails("HTTP 429"), Reply::Nothing, Reply::Hangs]).await;
    assert_eq!(
        answer.unwrap(),
        json!({
            "provider": "exa",
            "results": [],
            "unavailable": ["keenable: HTTP 429", "parallel: Tool timed out: no answer in 50ms"],
        })
    );
}

#[tokio::test]
async fn an_empty_query_is_not_sent() {
    let keyless = KeylessSearchBackend::from_env().unwrap();
    let err = keyless.search(" \n", 3, None).await.unwrap_err();
    assert!(matches!(err, ToolError::InvalidParams(_)), "{err}");
}
