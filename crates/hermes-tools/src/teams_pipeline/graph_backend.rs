// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

mod auth;
mod client;
mod download;
#[cfg(test)]
mod download_tests;
mod meetings;
mod retry;
#[cfg(test)]
mod retry_tests;

pub use download::GraphDownloadResult;
pub use meetings::MicrosoftGraphTeamsBackend;
pub use retry::{DEFAULT_GRAPH_MAX_RETRIES, DEFAULT_TOKEN_SKEW_SECONDS};

use client::{AttemptBodyError, GraphAttempt};
use download::{
    download_parent_dir, promote_temp_file, stream_response_to_temp_file, StreamWriteError,
};
use retry::DEFAULT_GRAPH_RETRY_BASE_DELAY;

#[derive(Debug, Clone)]
pub struct MicrosoftGraphClient {
    pub(super) client: Client,
    pub(super) token_provider: MicrosoftGraphTokenProvider,
    pub(super) base_url: String,
    pub(super) max_retries: usize,
    pub(super) retry_base_delay: Duration,
}

impl MicrosoftGraphClient {
    pub fn from_env() -> TeamsPipelineResult<Self> {
        Ok(Self {
            client: graph_http_client(),
            token_provider: MicrosoftGraphTokenProvider::from_env()?,
            base_url: env_nonempty("MSGRAPH_BASE_URL")
                .unwrap_or_else(|| "https://graph.microsoft.com/v1.0".into()),
            max_retries: DEFAULT_GRAPH_MAX_RETRIES,
            retry_base_delay: DEFAULT_GRAPH_RETRY_BASE_DELAY,
        })
    }

    pub fn new(token_provider: MicrosoftGraphTokenProvider, base_url: impl Into<String>) -> Self {
        Self {
            client: graph_http_client(),
            token_provider,
            base_url: base_url.into(),
            max_retries: DEFAULT_GRAPH_MAX_RETRIES,
            retry_base_delay: DEFAULT_GRAPH_RETRY_BASE_DELAY,
        }
    }

    /// Overrides the retry budget and exponential-backoff base delay.
    pub fn with_retry_policy(mut self, max_retries: usize, retry_base_delay: Duration) -> Self {
        self.max_retries = max_retries;
        self.retry_base_delay = retry_base_delay;
        self
    }

    pub fn token_provider(&self) -> &MicrosoftGraphTokenProvider {
        &self.token_provider
    }

    pub async fn get_json(
        &self,
        path: &str,
        params: &[(&str, String)],
    ) -> TeamsPipelineResult<Value> {
        self.request_json(Method::GET, path, params, None).await
    }

    pub async fn post_json(&self, path: &str, body: Value) -> TeamsPipelineResult<Value> {
        self.request_json(Method::POST, path, &[], Some(body)).await
    }

    pub async fn patch_json(&self, path: &str, body: Value) -> TeamsPipelineResult<Value> {
        self.request_json(Method::PATCH, path, &[], Some(body))
            .await
    }

    pub async fn delete_json(&self, path: &str) -> TeamsPipelineResult<Value> {
        self.request_json(Method::DELETE, path, &[], None).await
    }

    pub async fn collect_paginated(&self, path: &str) -> TeamsPipelineResult<Vec<Value>> {
        let mut next = Some(path.to_string());
        let mut values = Vec::new();
        while let Some(url) = next {
            let payload = self.get_json(&url, &[]).await?;
            if let Some(items) = payload.get("value").and_then(Value::as_array) {
                values.extend(items.iter().cloned());
            }
            next = payload
                .get("@odata.nextLink")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
        }
        Ok(values)
    }

    pub async fn download_bytes(&self, path_or_url: &str) -> TeamsPipelineResult<Vec<u8>> {
        let request = GraphAttempt {
            method: Method::GET,
            url: self.build_url(path_or_url, &[])?,
            body: None,
            transport_label: "Graph download failed",
        };
        self.run_with_retries(request, |response| async move {
            response
                .bytes()
                .await
                .map(|bytes| bytes.to_vec())
                .map_err(AttemptBodyError::Read)
        })
        .await
    }

    /// Streams a Graph resource directly to `destination` via a unique sibling
    /// temporary file and atomically promotes it into place on success.
    pub async fn download_to_file(
        &self,
        path_or_url: &str,
        destination: &Path,
    ) -> TeamsPipelineResult<GraphDownloadResult> {
        if destination.as_os_str().is_empty() {
            return Err(TeamsPipelineError::Invalid(
                "Graph download destination path must not be empty.".into(),
            ));
        }
        let url = self.build_url(path_or_url, &[])?;
        let parent_dir = download_parent_dir(destination);
        tokio::fs::create_dir_all(parent_dir).await?;
        let request = GraphAttempt {
            method: Method::GET,
            url,
            body: None,
            transport_label: "Graph download failed",
        };
        let staged = self
            .run_with_retries(request, |response| async move {
                stream_response_to_temp_file(response, parent_dir)
                    .await
                    .map_err(|err| match err {
                        StreamWriteError::Read(read_err) => AttemptBodyError::Read(read_err),
                        StreamWriteError::Io(io_err) => {
                            AttemptBodyError::Fatal(TeamsPipelineError::from(io_err))
                        }
                    })
            })
            .await?;
        promote_temp_file(staged.temp_path, destination)?;
        Ok(GraphDownloadResult {
            path: destination.to_path_buf(),
            size_bytes: staged.size_bytes,
            content_type: staged.content_type,
        })
    }

    async fn request_json(
        &self,
        method: Method,
        path: &str,
        params: &[(&str, String)],
        body: Option<Value>,
    ) -> TeamsPipelineResult<Value> {
        let request = GraphAttempt {
            method,
            url: self.build_url(path, params)?,
            body: body.as_ref(),
            transport_label: "Graph request failed",
        };
        self.run_with_retries(request, |response| async move {
            read_graph_json_response(response)
                .await
                .map_err(AttemptBodyError::Fatal)
        })
        .await
    }

    fn build_url(
        &self,
        path: &str,
        params: &[(&str, String)],
    ) -> TeamsPipelineResult<reqwest::Url> {
        let mut url = if path.starts_with("http://") || path.starts_with("https://") {
            reqwest::Url::parse(path)
        } else {
            let base = self.base_url.trim_end_matches('/');
            let path = path.trim_start_matches('/');
            reqwest::Url::parse(&format!("{base}/{path}"))
        }
        .map_err(|e| TeamsPipelineError::Config(format!("invalid Graph URL: {e}")))?;
        {
            let mut query = url.query_pairs_mut();
            for (key, value) in params {
                query.append_pair(key, value);
            }
        }
        Ok(url)
    }
}

fn graph_http_client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(45))
        .build()
        .unwrap_or_else(|_| Client::new())
}

async fn read_graph_json_response(response: reqwest::Response) -> TeamsPipelineResult<Value> {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if status == StatusCode::NO_CONTENT || text.trim().is_empty() {
        return Ok(json!({"success": true, "status_code": status.as_u16(), "empty": true}));
    }
    serde_json::from_str(&text).map_err(TeamsPipelineError::from)
}

fn friendly_graph_error(status: StatusCode, text: &str) -> TeamsPipelineError {
    let detail = extract_graph_error_message(text);
    let message = match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            format!("Microsoft Graph permission denied or token expired: {detail}")
        }
        StatusCode::NOT_FOUND => format!("Microsoft Graph resource not found: {detail}"),
        StatusCode::TOO_MANY_REQUESTS => format!("Microsoft Graph rate limited: {detail}"),
        _ => detail,
    };
    TeamsPipelineError::Graph {
        status: status.as_u16(),
        message,
    }
}

fn extract_graph_error_message(text: &str) -> String {
    let fallback = text.trim().to_string();
    let Ok(payload) = serde_json::from_str::<Value>(text) else {
        return fallback;
    };
    payload
        .get("error")
        .and_then(|error| {
            error
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| error.as_str())
        })
        .unwrap_or(&fallback)
        .to_string()
}

fn parse_organizer_user_id(payload: &Value) -> Option<String> {
    payload
        .get("organizer")
        .and_then(|v| v.get("identity"))
        .and_then(|v| v.get("user"))
        .and_then(|v| v.get("id"))
        .and_then(value_to_string)
}

fn parse_thread_id(payload: &Value) -> Option<String> {
    payload
        .get("chatInfo")
        .and_then(|v| v.get("threadId"))
        .and_then(value_to_string)
        .or_else(|| payload.get("threadId").and_then(value_to_string))
}

fn normalize_artifact(
    artifact_type: &str,
    payload: &Value,
    default_source_url: Option<String>,
) -> TeamsPipelineResult<MeetingArtifact> {
    let object = payload.as_object().cloned().unwrap_or_default();
    let download_url = object
        .get("@microsoft.graph.downloadUrl")
        .and_then(value_to_string)
        .or_else(|| object.get("downloadUrl").and_then(value_to_string))
        .or_else(|| object.get("recordingContentUrl").and_then(value_to_string))
        .or_else(|| object.get("transcriptContentUrl").and_then(value_to_string));
    let source_url = object
        .get("webUrl")
        .and_then(value_to_string)
        .or_else(|| object.get("contentUrl").and_then(value_to_string))
        .or(default_source_url);
    let artifact = MeetingArtifact {
        artifact_type: artifact_type.into(),
        artifact_id: object
            .get("id")
            .and_then(value_to_string)
            .unwrap_or_default(),
        display_name: object
            .get("displayName")
            .and_then(value_to_string)
            .or_else(|| object.get("name").and_then(value_to_string)),
        content_type: object
            .get("contentType")
            .and_then(value_to_string)
            .or_else(|| object.get("fileMimeType").and_then(value_to_string)),
        source_url,
        download_url,
        created_at: object.get("createdDateTime").and_then(value_to_string),
        available_at: object
            .get("lastModifiedDateTime")
            .and_then(value_to_string)
            .or_else(|| object.get("meetingEndDateTime").and_then(value_to_string)),
        size_bytes: object.get("size").and_then(Value::as_u64),
        metadata: object,
    };
    artifact.validate()?;
    Ok(artifact)
}

pub fn select_preferred_transcript(candidates: &[MeetingArtifact]) -> Option<MeetingArtifact> {
    let mut transcripts = candidates
        .iter()
        .filter(|candidate| candidate.artifact_type == "transcript")
        .cloned()
        .collect::<Vec<_>>();
    transcripts.sort_by_key(transcript_sort_key);
    transcripts.pop()
}

fn transcript_sort_key(artifact: &MeetingArtifact) -> (u8, u8, String) {
    let status = artifact
        .metadata
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_completed = u8::from(matches!(
        status.as_str(),
        "available" | "completed" | "succeeded"
    ));
    let has_download = u8::from(artifact.download_url.is_some() || artifact.source_url.is_some());
    let timestamp = artifact
        .available_at
        .clone()
        .or_else(|| artifact.created_at.clone())
        .unwrap_or_default();
    (is_completed, has_download, timestamp)
}

fn fetch_call_record_artifact_from_payload(payload: &Value) -> Option<MeetingArtifact> {
    let object = payload.as_object()?;
    let id = object.get("id").and_then(value_to_string)?;
    let sessions = object
        .get("sessions")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let participants = object
        .get("participants")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let mut metrics = Map::new();
    if let Some(version) = object.get("version") {
        metrics.insert("version".into(), version.clone());
    }
    if let Some(modalities) = object.get("modalities") {
        metrics.insert("modalities".into(), modalities.clone());
    }
    metrics.insert("participant_count".into(), json!(participants));
    if sessions > 0 {
        metrics.insert("session_count".into(), json!(sessions));
    }
    if let Some(organizer) = parse_organizer_user_id(payload) {
        metrics.insert("organizer".into(), Value::String(organizer));
    }
    let mut metadata = Map::new();
    metadata.insert("call_record".into(), payload.clone());
    metadata.insert("metrics".into(), Value::Object(metrics));
    Some(MeetingArtifact {
        artifact_type: "call_record".into(),
        artifact_id: id,
        display_name: object
            .get("type")
            .and_then(value_to_string)
            .or_else(|| Some("call_record".into())),
        content_type: None,
        source_url: object.get("webUrl").and_then(value_to_string),
        download_url: None,
        created_at: object.get("startDateTime").and_then(value_to_string),
        available_at: object.get("endDateTime").and_then(value_to_string),
        size_bytes: None,
        metadata,
    })
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "graph_backend_coverage_gen.rs"]
mod coverage_gen;
