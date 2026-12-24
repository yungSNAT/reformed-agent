//! JSON response formatting helpers for image generation backends.

use std::path::Path;

use serde_json::{json, Value};

use super::{
    krea_tool_aspect_from_krea, openai_tool_aspect_from_size, xai_tool_aspect_from_xai,
    FalPreparedRequest, KreaModelSpec, OpenAICodexImageGenConfig, OpenAiImageGenConfig,
    OpenRouterCompatImageGenConfig, XaiImageGenConfig, XaiStoragePlan, DEFAULT_KREA_RESOLUTION,
    OPENAI_IMAGE_API_MODEL, OPENAI_MAX_REFERENCE_IMAGES, XAI_STORAGE_FILE_OUTPUT_KEYS,
};

pub(super) fn format_fal_output(
    data: &Value,
    prepared: &FalPreparedRequest,
    transport_label: &str,
    model_path: &str,
) -> String {
    let images: Vec<Value> = data
        .get("images")
        .and_then(|i| i.as_array())
        .map(|arr| {
            arr.iter()
                .map(|img| {
                    json!({
                        "url": img.get("url").and_then(|u| u.as_str()).unwrap_or(""),
                        "width": img.get("width").and_then(|w| w.as_u64()).unwrap_or(0),
                        "height": img.get("height").and_then(|h| h.as_u64()).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let image = images
        .first()
        .and_then(|img| img.get("url"))
        .and_then(Value::as_str)
        .map(Value::from)
        .unwrap_or(Value::Null);
    json!({
        "success": true,
        "image": image,
        "images": images,
        "modality": prepared.modality,
        "transport": transport_label,
        "model": model_path,
        "endpoint": prepared.endpoint,
        "source_images": prepared.source_image_count,
    })
    .to_string()
}

pub(super) fn format_codex_output(
    config: &OpenAICodexImageGenConfig,
    prompt: &str,
    image_size: &str,
    image_path: &Path,
    source_count: usize,
) -> String {
    let image = image_path.to_string_lossy().to_string();
    let modality = if source_count == 0 { "text" } else { "image" };
    json!({
        "success": true,
        "image": image,
        "images": [{
            "url": image,
            "path": image_path.to_string_lossy(),
            "width": 0,
            "height": 0,
        }],
        "provider": "openai-codex",
        "transport": "codex",
        "model": config.tier_id,
        "prompt": prompt,
        "size": image_size,
        "quality": config.quality,
        "modality": modality,
        "source_images": source_count,
    })
    .to_string()
}

pub(super) fn format_openai_output(
    config: &OpenAiImageGenConfig,
    prompt: &str,
    size: &str,
    first: &Value,
    image_path: &Path,
    source_count: usize,
) -> String {
    let image = image_path.to_string_lossy().to_string();
    let modality = if source_count > 0 { "image" } else { "text" };
    let mut response = json!({
        "success": true,
        "image": image,
        "images": [{
            "url": image,
            "path": image_path.to_string_lossy(),
            "width": 0,
            "height": 0,
        }],
        "provider": "openai",
        "transport": "direct",
        "model": config.tier_id,
        "api_model": OPENAI_IMAGE_API_MODEL,
        "prompt": prompt,
        "aspect_ratio": openai_tool_aspect_from_size(size),
        "size": size,
        "quality": config.quality,
        "modality": modality,
        "source_images": source_count.min(OPENAI_MAX_REFERENCE_IMAGES),
    });
    if let Some(revised_prompt) = first
        .get("revised_prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        response["revised_prompt"] = Value::String(revised_prompt.to_string());
    }
    response.to_string()
}

pub(super) struct OpenRouterOutput<'a> {
    pub(super) prompt: &'a str,
    pub(super) aspect: &'a str,
    pub(super) first: &'a str,
    pub(super) image_path: &'a Path,
    pub(super) has_inputs: bool,
    pub(super) source_count: usize,
}

pub(super) fn format_openrouter_output(
    config: &OpenRouterCompatImageGenConfig,
    out: OpenRouterOutput<'_>,
) -> String {
    let image = out.image_path.to_string_lossy().to_string();
    let modality = if out.has_inputs { "image" } else { "text" };
    json!({
        "success": true,
        "image": image,
        "images": [{
            "url": image,
            "source_url": out.first,
            "path": out.image_path.to_string_lossy(),
            "width": 0,
            "height": 0,
        }],
        "provider": config.provider.provider_id(),
        "transport": "openrouter-compatible",
        "model": config.model,
        "prompt": out.prompt,
        "aspect_ratio": out.aspect,
        "modality": modality,
        "source_images": out.source_count,
    })
    .to_string()
}

pub(super) struct XaiOutput<'a> {
    pub(super) prompt: &'a str,
    pub(super) aspect: &'a str,
    pub(super) model: &'a str,
    pub(super) storage: Option<&'a XaiStoragePlan>,
    pub(super) is_edit: bool,
    pub(super) source_count: usize,
    pub(super) data: &'a Value,
    pub(super) first: &'a Value,
    pub(super) image_ref: String,
}

pub(super) fn format_xai_output(config: &XaiImageGenConfig, out: XaiOutput<'_>) -> String {
    let modality = if out.is_edit { "image" } else { "text" };
    let transport = if config.source == "env" {
        "direct"
    } else {
        "auth-store"
    };
    let resolution = if out.is_edit {
        Value::Null
    } else {
        Value::String(config.resolution.clone())
    };
    let mut response = json!({
        "success": true,
        "image": out.image_ref,
        "images": [{"url": out.image_ref, "width": 0, "height": 0}],
        "provider": "xai",
        "transport": transport,
        "model": out.model,
        "prompt": out.prompt,
        "aspect_ratio": xai_tool_aspect_from_xai(out.aspect),
        "xai_aspect_ratio": out.aspect,
        "resolution": resolution,
        "modality": modality,
        "source_images": out.source_count,
        "storage_enabled": out.storage.is_some(),
    });
    if let Some(usage) = out.data.get("usage") {
        response["usage"] = usage.clone();
    }
    if let Some(plan) = out.storage {
        response["storage_notice"] = json!(plan.notice_text());
    }
    attach_xai_file_output(&mut response, out.first);
    response.to_string()
}

fn attach_xai_file_output(response: &mut Value, first: &Value) {
    let Some(file_output) = first.get("file_output") else {
        return;
    };
    response["file_output"] = file_output.clone();
    if let Some(public_url) = file_output.get("public_url") {
        response["public_url"] = public_url.clone();
    }
    for key in XAI_STORAGE_FILE_OUTPUT_KEYS {
        if let Some(value) = file_output.get(key) {
            response[key] = value.clone();
        }
    }
}

pub(super) struct KreaOutput<'a> {
    pub(super) model: KreaModelSpec,
    pub(super) transport_label: &'a str,
    pub(super) creativity: &'a str,
    pub(super) prompt: &'a str,
    pub(super) krea_aspect: &'a str,
    pub(super) source_count: usize,
    pub(super) job_id: &'a str,
    pub(super) result_image_url: &'a str,
    pub(super) image_ref: String,
}

pub(super) fn format_krea_output(out: KreaOutput<'_>) -> String {
    let modality = if out.source_count == 0 {
        "text"
    } else {
        "image"
    };
    json!({
        "success": true,
        "image": out.image_ref,
        "images": [{
            "url": out.image_ref,
            "source_url": out.result_image_url,
            "width": 0,
            "height": 0,
        }],
        "provider": "krea",
        "transport": out.transport_label,
        "model": out.model.id,
        "model_display": out.model.display,
        "prompt": out.prompt,
        "aspect_ratio": krea_tool_aspect_from_krea(out.krea_aspect),
        "krea_aspect_ratio": out.krea_aspect,
        "resolution": DEFAULT_KREA_RESOLUTION,
        "creativity": out.creativity,
        "modality": modality,
        "source_images": out.source_count,
        "job_id": out.job_id,
    })
    .to_string()
}
