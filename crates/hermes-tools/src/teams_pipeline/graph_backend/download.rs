// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::super::{TeamsPipelineError, TeamsPipelineResult};
use reqwest::header::CONTENT_TYPE;
use std::path::{Path, PathBuf};
use tempfile::TempPath;
use tokio::io::AsyncWriteExt;

/// Metadata returned when streaming a Microsoft Graph resource to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphDownloadResult {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub content_type: Option<String>,
}

pub(super) struct StagedDownload {
    pub(super) temp_path: TempPath,
    pub(super) size_bytes: u64,
    pub(super) content_type: Option<String>,
}

pub(super) enum StreamWriteError {
    Read(reqwest::Error),
    Io(std::io::Error),
}

impl From<std::io::Error> for StreamWriteError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

pub(super) fn download_parent_dir(destination: &Path) -> &Path {
    destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub(super) async fn stream_response_to_temp_file(
    mut response: reqwest::Response,
    parent_dir: &Path,
) -> Result<StagedDownload, StreamWriteError> {
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let named = tempfile::Builder::new()
        .prefix(".teams-graph-")
        .suffix(".part")
        .tempfile_in(parent_dir)?;
    let (std_file, temp_path) = named.into_parts();
    let mut file = tokio::fs::File::from_std(std_file);
    let size_bytes = write_response_chunks(&mut file, &mut response).await?;
    drop(file);
    Ok(StagedDownload {
        temp_path,
        size_bytes,
        content_type,
    })
}

async fn write_response_chunks(
    file: &mut tokio::fs::File,
    response: &mut reqwest::Response,
) -> Result<u64, StreamWriteError> {
    let mut written: u64 = 0;
    while let Some(chunk) = response.chunk().await.map_err(StreamWriteError::Read)? {
        file.write_all(&chunk).await?;
        written = written.saturating_add(chunk.len() as u64);
    }
    file.flush().await?;
    file.sync_data().await?;
    Ok(written)
}

pub(super) fn promote_temp_file(
    temp_path: TempPath,
    destination: &Path,
) -> TeamsPipelineResult<()> {
    temp_path
        .persist(destination)
        .map_err(|err| TeamsPipelineError::from(err.error))
}
