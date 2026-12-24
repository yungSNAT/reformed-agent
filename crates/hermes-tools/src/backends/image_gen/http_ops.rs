//! Shared hardened HTTP helpers for image generation backends.

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use hermes_core::ToolError;
use reqwest::{Client, Response, StatusCode};
use serde_json::Value;

use crate::backends::browser::http_guard::{
    self, BoundedHttpBody, IMAGE_DOWNLOAD_TIMEOUT, MAX_ERROR_BODY_BYTES, MAX_REMOTE_IMAGE_BYTES,
};

use super::{
    build_fal_edit_payload, build_fal_text_payload, extension_for_mime, fal_model_spec,
    krea_error_message, mime_to_content_type, mime_type_for_path, url_extension,
    write_openrouter_compat_image_bytes, FalPreparedRequest, ImageGenerateRequest, KreaModelSpec,
    LoadedImageSource,
};

pub(super) const FAL_IMAGE_TIMEOUT_SECS: u64 = 120;

#[derive(Debug)]
pub(super) struct DownloadedImage {
    pub(super) bytes: Vec<u8>,
    pub(super) content_type: Option<String>,
    pub(super) filename: String,
}

pub(super) fn build_image_api_client(base_url: &str, timeout_secs: u64) -> Result<Client, String> {
    http_guard::build_api_client(base_url, Duration::from_secs(timeout_secs))
}

pub(super) fn require_image_prompt(request: &ImageGenerateRequest) -> Result<&str, ToolError> {
    let prompt = request.prompt.trim();
    if prompt.is_empty() {
        return Err(ToolError::InvalidParams(
            "Prompt is required and must be a non-empty string.".into(),
        ));
    }
    Ok(prompt)
}

pub(super) fn require_token<'a>(
    token: Option<&'a str>,
    missing_message: &str,
) -> Result<&'a str, ToolError> {
    token
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ToolError::ExecutionFailed(missing_message.into()))
}

pub(super) fn validate_image_api_url(url: &str, err_prefix: &str) -> Result<String, ToolError> {
    http_guard::validate_endpoint_url(url, false)
        .map(|validated| validated.url.into())
        .map_err(|err| ToolError::ExecutionFailed(format!("{err_prefix}: {err}")))
}

pub(super) fn map_request_error(
    err: reqwest::Error,
    timeout_msg: String,
    connect_prefix: Option<&str>,
    fallback_prefix: &str,
) -> ToolError {
    if err.is_timeout() {
        return ToolError::ExecutionFailed(timeout_msg);
    }
    let is_connect = err.is_connect();
    let safe_err = err.without_url();
    if let Some(prefix) = connect_prefix.filter(|_| is_connect) {
        return ToolError::ExecutionFailed(format!("{prefix}: {safe_err}"));
    }
    ToolError::ExecutionFailed(format!("{fallback_prefix}: {safe_err}"))
}

async fn read_provider_body_or_error(
    response: Response,
    max_ok_bytes: usize,
    read_prefix: &str,
) -> Result<Result<Vec<u8>, (StatusCode, String)>, ToolError> {
    match http_guard::read_bounded_status_body(
        response,
        max_ok_bytes,
        MAX_ERROR_BODY_BYTES,
        read_prefix,
    )
    .await
    {
        Err(err) => Err(ToolError::ExecutionFailed(err)),
        Ok(BoundedHttpBody::HttpError { status, body }) => Ok(Err((status, body))),
        Ok(BoundedHttpBody::Success(bytes)) => Ok(Ok(bytes)),
    }
}

pub(super) async fn read_provider_json_or_error(
    response: Response,
    max_ok_bytes: usize,
    read_prefix: &str,
    parse_prefix: &str,
) -> Result<Result<Value, (StatusCode, String)>, ToolError> {
    let bytes = match read_provider_body_or_error(response, max_ok_bytes, read_prefix).await? {
        Ok(bytes) => bytes,
        Err(http_err) => return Ok(Err(http_err)),
    };
    let parsed = serde_json::from_slice(&bytes)
        .map_err(|err| ToolError::ExecutionFailed(format!("{parse_prefix}: {err}")))?;
    Ok(Ok(parsed))
}

pub(super) async fn read_provider_text_or_error(
    response: Response,
    max_ok_bytes: usize,
    read_prefix: &str,
) -> Result<Result<String, (StatusCode, String)>, ToolError> {
    let bytes = match read_provider_body_or_error(response, max_ok_bytes, read_prefix).await? {
        Ok(bytes) => bytes,
        Err(http_err) => return Ok(Err(http_err)),
    };
    let text = String::from_utf8(bytes).map_err(|err| {
        ToolError::ExecutionFailed(format!("{read_prefix}: invalid UTF-8 ({err})"))
    })?;
    Ok(Ok(text))
}

pub(super) async fn download_bounded_image(
    image_url: &str,
    max_bytes: usize,
    download_err_prefix: &str,
    read_err_prefix: &str,
) -> Result<DownloadedImage, ToolError> {
    let validated = http_guard::validate_endpoint_url(image_url, true)
        .map_err(|err| ToolError::ExecutionFailed(format!("{download_err_prefix}: {err}")))?;
    if !validated.loopback.is_loopback && http_guard::url_has_non_public_ip(&validated.url) {
        return Err(ToolError::ExecutionFailed(format!(
            "{download_err_prefix}: non-public IP literal is not allowed"
        )));
    }
    let filename = image_filename_or_default(Path::new(validated.url.path()));
    let client = http_guard::build_image_download_client(&validated, IMAGE_DOWNLOAD_TIMEOUT)
        .map_err(ToolError::ExecutionFailed)?;
    let resp = client.get(validated.url).send().await.map_err(|err| {
        ToolError::ExecutionFailed(format!("{download_err_prefix}: {}", err.without_url()))
    })?;
    let status = resp.status();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    if !status.is_success() {
        return Err(ToolError::ExecutionFailed(format!(
            "{download_err_prefix}: HTTP {status}"
        )));
    }

    let bytes = http_guard::read_bounded_bytes(resp, max_bytes, read_err_prefix)
        .await
        .map_err(ToolError::ExecutionFailed)?;
    Ok(DownloadedImage {
        bytes,
        content_type,
        filename,
    })
}

pub(super) async fn save_remote_image(
    image_url: &str,
    output_dir: &Path,
    provider: &str,
) -> Result<PathBuf, ToolError> {
    let downloaded = download_bounded_image(
        image_url,
        MAX_REMOTE_IMAGE_BYTES,
        "Could not download generated image",
        "Could not read generated image",
    )
    .await?;
    let ext = url_extension(image_url)
        .unwrap_or_else(|| extension_for_mime(downloaded.content_type.as_deref()).to_string());
    write_openrouter_compat_image_bytes(output_dir, provider, ext.as_str(), &downloaded.bytes)
}

fn image_filename_or_default(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("image.png")
        .to_string()
}

async fn load_remote_image_source(source: &str) -> Result<LoadedImageSource, ToolError> {
    let downloaded = download_bounded_image(
        source,
        MAX_REMOTE_IMAGE_BYTES,
        "Could not download source image",
        "Could not read source image",
    )
    .await?;
    let mime = extension_for_mime(downloaded.content_type.as_deref());
    Ok(LoadedImageSource {
        bytes: downloaded.bytes,
        filename: downloaded.filename,
        mime: mime_to_content_type(mime),
    })
}

fn load_data_uri_image_source(source: &str) -> Result<LoadedImageSource, ToolError> {
    let (header, encoded) = source.split_once(',').ok_or_else(|| {
        ToolError::InvalidParams("image data URI did not contain base64 data".into())
    })?;
    let mime = header
        .get(5..)
        .and_then(|value| value.split_once(';').map(|(mime, _)| mime))
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("image/png");
    let bytes = STANDARD.decode(encoded.trim()).map_err(|err| {
        ToolError::InvalidParams(format!("image data URI was not valid base64: {err}"))
    })?;
    let ext = extension_for_mime(Some(mime));
    Ok(LoadedImageSource {
        bytes,
        filename: format!("image.{ext}"),
        mime: mime_to_content_type(ext),
    })
}

async fn load_local_image_source(source: &str) -> Result<LoadedImageSource, ToolError> {
    let path = Path::new(source);
    let bytes = tokio::fs::read(path).await.map_err(|err| {
        ToolError::ExecutionFailed(format!(
            "Could not read source image {}: {err}",
            path.display()
        ))
    })?;
    let filename = image_filename_or_default(path);
    Ok(LoadedImageSource {
        bytes,
        filename,
        mime: mime_type_for_path(path),
    })
}

pub(super) async fn load_image_source_bytes(source: &str) -> Result<LoadedImageSource, ToolError> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err(ToolError::InvalidParams(
            "image source must be a non-empty URL, data URI, or local path".into(),
        ));
    }
    if has_ascii_prefix_ci(trimmed, "http://") || has_ascii_prefix_ci(trimmed, "https://") {
        return load_remote_image_source(trimmed).await;
    }
    if has_ascii_prefix_ci(trimmed, "data:") {
        return load_data_uri_image_source(trimmed);
    }
    load_local_image_source(trimmed).await
}

fn has_ascii_prefix_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

pub(super) fn prepare_fal_request(
    model_path: &str,
    request: &ImageGenerateRequest,
) -> Result<FalPreparedRequest, ToolError> {
    require_image_prompt(request)?;
    let source_images = request.source_image_urls();
    if source_images.is_empty() {
        return Ok(FalPreparedRequest {
            endpoint: model_path.to_string(),
            body: build_fal_text_payload(model_path, request),
            modality: "text",
            source_image_count: 0,
        });
    }
    let spec = fal_model_spec(model_path).ok_or_else(|| {
        ToolError::InvalidParams(format!(
            "FAL model '{model_path}' is not declared as image-to-image capable. Omit image_url/reference_image_urls, or switch to an edit-capable model."
        ))
    })?;
    let edit_endpoint = spec.edit_endpoint.ok_or_else(|| {
        ToolError::InvalidParams(format!(
            "Model '{}' ({}) is not capable of image-to-image / editing. Omit image_url/reference_image_urls, or switch to an edit-capable FAL model.",
            spec.display, spec.id
        ))
    })?;
    let clamped_sources: Vec<String> = source_images
        .into_iter()
        .take(spec.max_reference_images)
        .collect();
    Ok(FalPreparedRequest {
        endpoint: edit_endpoint.to_string(),
        body: build_fal_edit_payload(spec, request, &clamped_sources),
        modality: "image",
        source_image_count: clamped_sources.len(),
    })
}

pub(super) fn format_krea_submit_error(
    is_managed: bool,
    model: KreaModelSpec,
    status: StatusCode,
    text: &str,
) -> ToolError {
    let message = krea_error_message(text);
    if is_managed && status.is_client_error() {
        let hint = if status.as_u16() == 429 {
            "Krea's shared-key concurrency cap was hit; retry shortly.".to_string()
        } else {
            format!(
                "Model '{}' may not be enabled/priced on the Nous Portal's Krea gateway. Set KREA_API_KEY to use Krea directly, or select a different Krea model.",
                model.id
            )
        };
        return ToolError::ExecutionFailed(format!(
            "Nous Subscription Krea gateway rejected '{}' (HTTP {status}): {message}. {hint}",
            model.id
        ));
    }
    ToolError::ExecutionFailed(format!(
        "Krea image generation failed ({status}): {message}"
    ))
}

pub(super) fn check_krea_terminal_status(job_id: &str, job: &Value) -> Result<(), ToolError> {
    let last_status = job
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match last_status {
        "failed" => {
            let error = job
                .get("result")
                .and_then(|result| result.get("error"))
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            Err(ToolError::ExecutionFailed(format!(
                "Krea job {job_id} failed: {error}"
            )))
        }
        "cancelled" => Err(ToolError::ExecutionFailed(format!(
            "Krea job {job_id} was cancelled"
        ))),
        _ => Ok(()),
    }
}
