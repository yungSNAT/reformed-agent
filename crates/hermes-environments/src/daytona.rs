//! Attach the terminal backend to a running Daytona V0 sandbox.

mod http_guard;
#[cfg(test)]
mod http_guard_edge_tests;
#[cfg(test)]
mod http_guard_tests;

use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, Method, RequestBuilder, StatusCode};

use hermes_core::{AgentError, CommandOutput, TerminalBackend};

use self::http_guard::{
    append_path_segments, build_bearer_header, build_daytona_client, checked_response,
    classify_request_error, execute_response_limit, read_bounded_bytes, resolve_toolbox_target,
    ValidatedToolbox, MAX_DAYTONA_DOWNLOAD_BYTES,
};

/// `read_file` downloads the whole file, even for an `offset` and `limit`.
const DOWNLOAD_LIMIT_HINT: &str = "; read a file this large in parts with a shell command";

/// A terminal backend for an explicitly selected Daytona sandbox.
pub struct DaytonaBackend {
    toolbox: Result<ValidatedToolbox, AgentError>,
    api_key: Option<String>,
    default_timeout: u64,
    max_output_size: usize,
    client: OnceLock<Result<Client, AgentError>>,
}

impl DaytonaBackend {
    /// Attach using a trusted Toolbox base URL before the sandbox ID.
    ///
    /// Missing arguments use DAYTONA_TOOLBOX_URL, DAYTONA_API_KEY and
    /// DAYTONA_SANDBOX_ID. DAYTONA_WORKSPACE_ID remains an alias for the ID.
    /// An explicitly customised control plane also needs a Toolbox URL.
    pub fn new(
        toolbox_url: Option<String>,
        api_key: Option<String>,
        sandbox_id: Option<String>,
        default_timeout: u64,
        max_output_size: usize,
    ) -> Self {
        let toolbox_url = toolbox_url.or_else(|| std::env::var("DAYTONA_TOOLBOX_URL").ok());
        let sandbox_id = sandbox_id
            .or_else(|| std::env::var("DAYTONA_SANDBOX_ID").ok())
            .or_else(|| std::env::var("DAYTONA_WORKSPACE_ID").ok());
        let api_url = std::env::var("DAYTONA_API_URL").ok();
        let toolbox = resolve_toolbox_target(
            toolbox_url.as_deref(),
            sandbox_id.as_deref(),
            api_url.as_deref(),
        );
        Self {
            toolbox,
            api_key: api_key.or_else(|| std::env::var("DAYTONA_API_KEY").ok()),
            default_timeout,
            max_output_size,
            client: OnceLock::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_client_result(mut self, result: Result<Client, AgentError>) -> Self {
        let cell = OnceLock::new();
        let _ = cell.set(result);
        self.client = cell;
        self
    }

    fn request(
        &self,
        method: Method,
        path: &[&str],
        timeout_secs: u64,
    ) -> Result<RequestBuilder, AgentError> {
        let target = self.toolbox.as_ref().map_err(Clone::clone)?;
        let auth_header = build_bearer_header(self.api_key.as_deref())?;
        let client = self
            .client
            .get_or_init(|| build_daytona_client(target.is_loopback))
            .as_ref()
            .map_err(Clone::clone)?;
        let mut url = target.base_url.clone();
        append_path_segments(&mut url, path)?;
        Ok(client
            .request(method, url)
            .header(AUTHORIZATION, auth_header)
            .timeout(Duration::from_secs(timeout_secs.saturating_add(10))))
    }
}

#[derive(serde::Serialize)]
struct ExecuteRequest<'a> {
    command: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<&'a str>,
    timeout: u64,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecuteResponse {
    exit_code: i32,
    result: Option<String>,
}

#[async_trait]
impl TerminalBackend for DaytonaBackend {
    async fn execute_command(
        &self,
        command: &str,
        timeout: Option<u64>,
        workdir: Option<&str>,
        _background: bool,
        _pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        let timeout = timeout.unwrap_or(self.default_timeout);
        let response = self
            .request(Method::POST, &["process", "execute"], timeout)?
            .json(&ExecuteRequest {
                command,
                cwd: workdir,
                timeout,
            })
            .send()
            .await
            .map_err(|error| classify_request_error("execute", error))?;
        let response = checked_response(response, "execute")?;
        let body = read_bounded_bytes(
            response,
            execute_response_limit(self.max_output_size),
            "execute response",
            "",
        )
        .await?;
        let data: ExecuteResponse = serde_json::from_slice(&body)
            .map_err(|_| AgentError::Io("Daytona execute response was invalid JSON".into()))?;
        let mut stdout = data.result.unwrap_or_default();
        stdout.truncate(stdout.floor_char_boundary(self.max_output_size));
        Ok(CommandOutput {
            exit_code: data.exit_code,
            stdout,
            stderr: String::new(),
        })
    }

    async fn read_file(
        &self,
        path: &str,
        offset: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, AgentError> {
        let response = self
            .request(Method::GET, &["files", "download"], self.default_timeout)?
            .query(&[("path", path)])
            .send()
            .await
            .map_err(|error| classify_request_error("download", error))?;
        let response = checked_response(response, "download")?;
        let body = read_bounded_bytes(
            response,
            MAX_DAYTONA_DOWNLOAD_BYTES,
            "download response",
            DOWNLOAD_LIMIT_HINT,
        )
        .await?;
        let content = String::from_utf8_lossy(&body).into_owned();
        if offset.is_none() && limit.is_none() {
            return Ok(content);
        }

        let start = usize::try_from(offset.unwrap_or(0)).unwrap_or(usize::MAX);
        let count = limit
            .and_then(|limit| usize::try_from(limit).ok())
            .unwrap_or(usize::MAX);
        Ok(content
            .lines()
            .skip(start)
            .take(count)
            .collect::<Vec<_>>()
            .join("\n"))
    }

    async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError> {
        let response = self
            .request(Method::POST, &["files", "upload-v2"], self.default_timeout)?
            .query(&[("path", path)])
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(content.to_owned())
            .send()
            .await
            .map_err(|error| classify_request_error("upload", error))?;
        checked_response(response, "upload")?;
        Ok(())
    }

    async fn file_exists(&self, path: &str) -> Result<bool, AgentError> {
        let response = self
            .request(Method::GET, &["files", "info"], self.default_timeout)?
            .query(&[("path", path)])
            .send()
            .await
            .map_err(|error| classify_request_error("file info", error))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        checked_response(response, "file info")?;
        Ok(true)
    }
}
