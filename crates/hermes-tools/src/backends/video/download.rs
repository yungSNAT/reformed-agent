use std::path::{Path, PathBuf};
use std::time::Duration;

use hermes_core::ToolError;

use super::{detect_video_mime_type, VisionFrameSamplingVideoBackend};
use crate::tools::url_safety::{
    checked_get_bytes, CheckedFetchError, CheckedFetchPolicy, CheckedGetOptions, SafeFetchClient,
    DEFAULT_CONNECT_TIMEOUT,
};

pub(super) const VIDEO_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
pub(super) const VIDEO_DOWNLOAD_MAX_BYTES: u64 = 104_857_600;

pub(super) fn is_remote_video_url(video_url: &str) -> bool {
    let trimmed = video_url.trim();
    trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

fn map_video_fetch_error(err: CheckedFetchError) -> ToolError {
    match err {
        CheckedFetchError::Transport("truncated response body" | "body read failed") => {
            ToolError::ExecutionFailed(format!("video download read failed: {err}"))
        }
        CheckedFetchError::HttpStatus(status) => {
            ToolError::ExecutionFailed(format!("video download failed with status {status}"))
        }
        other => ToolError::ExecutionFailed(format!("video download failed: {other}")),
    }
}

impl VisionFrameSamplingVideoBackend {
    pub(super) fn download_client(&self) -> Result<SafeFetchClient, CheckedFetchError> {
        #[cfg(test)]
        if let Some(client) = &self.test_fetch_client {
            return Ok(client.clone());
        }
        SafeFetchClient::new(
            CheckedFetchPolicy::HonorPrivateUrlsConfig,
            DEFAULT_CONNECT_TIMEOUT,
        )
    }

    pub(super) fn download_options(&self) -> CheckedGetOptions {
        #[cfg(test)]
        if self.test_fetch_client.is_some() {
            let mut opts = CheckedGetOptions::new(VIDEO_DOWNLOAD_TIMEOUT, self.max_download_bytes);
            opts.enforce_website_policy = false;
            return opts;
        }
        CheckedGetOptions::new(VIDEO_DOWNLOAD_TIMEOUT, self.max_download_bytes)
    }

    pub(super) async fn download_remote_video(
        &self,
        video_url: &str,
    ) -> Result<Vec<u8>, ToolError> {
        let client = self.download_client().map_err(map_video_fetch_error)?;
        let options = self.download_options();
        let (bytes, _) = checked_get_bytes(&client, video_url.trim(), options)
            .await
            .map_err(map_video_fetch_error)?;
        Ok(bytes)
    }

    pub(super) async fn materialize_source(
        &self,
        video_url: &str,
        work_dir: &Path,
    ) -> Result<PathBuf, ToolError> {
        if is_remote_video_url(video_url) {
            let bytes = self.download_remote_video(video_url).await?;
            let path = work_dir.join("input_video.bin");
            tokio::fs::write(&path, &bytes).await.map_err(|e| {
                ToolError::ExecutionFailed(format!("failed to persist downloaded video: {e}"))
            })?;
            Ok(path)
        } else {
            let path = PathBuf::from(video_url);
            if !path.exists() {
                return Err(ToolError::ExecutionFailed(format!(
                    "video path does not exist: {}",
                    path.display()
                )));
            }
            if detect_video_mime_type(&path).is_none() {
                return Err(ToolError::ExecutionFailed(format!(
                    "unsupported video format: {}",
                    path.display()
                )));
            }
            Ok(path)
        }
    }
}
