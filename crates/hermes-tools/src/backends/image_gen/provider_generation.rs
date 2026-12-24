#[async_trait]
impl ImageGenBackend for FalImageGenBackend {
    async fn generate(&self, request: ImageGenerateRequest) -> Result<String, ToolError> {
        let prepared = self.prepare_request(&request)?;
        let raw_url = self.transport.submit_url(&prepared.endpoint);
        let url = http_ops::validate_image_api_url(&raw_url, "fal.ai API request failed")?;
        let (auth_name, auth_value) = self.transport.auth_header();

        let resp = self
            .http_client()?
            .post(url)
            .header(auth_name, auth_value)
            .header("Content-Type", "application/json")
            .json(&prepared.body)
            .send()
            .await
            .map_err(|e| {
                ToolError::ExecutionFailed(format!(
                    "fal.ai API request failed: {}",
                    e.without_url()
                ))
            })?;

        let data = match http_ops::read_provider_json_or_error(
            resp,
            crate::backends::browser::http_guard::MAX_JSON_RESPONSE_BYTES,
            "Failed to read fal.ai response",
            "Failed to parse fal.ai response",
        )
        .await?
        {
            Ok(data) => data,
            Err((status, text)) => {
                return Err(ToolError::ExecutionFailed(format!(
                    "fal.ai API error ({status}): {text}"
                )));
            }
        };
        Ok(response_format::format_fal_output(
            &data,
            &prepared,
            self.transport.label(),
            &self.model_path,
        ))
    }

    fn capabilities(&self) -> ImageGenCapabilities {
        let spec = fal_model_spec(&self.model_path);
        ImageGenCapabilities {
            provider: Some("FAL.ai".to_string()),
            model: Some(
                spec.map(|spec| spec.display)
                    .unwrap_or_else(|| self.model_path.as_str())
                    .to_string(),
            ),
            modalities: if spec.and_then(|spec| spec.edit_endpoint).is_some() {
                vec!["text".to_string(), "image".to_string()]
            } else {
                vec!["text".to_string()]
            },
            max_reference_images: spec
                .filter(|spec| spec.edit_endpoint.is_some())
                .map(|spec| spec.max_reference_images)
                .unwrap_or(0),
        }
    }
}

#[async_trait]
impl ImageGenBackend for OpenAICodexImageGenBackend {
    async fn generate(&self, request: ImageGenerateRequest) -> Result<String, ToolError> {
        let prompt = http_ops::require_image_prompt(&request)?;
        let source_images = codex_image_reference_parts(&request)?;
        let token = http_ops::require_token(
            self.config.access_token.as_deref(),
            "OpenAI Codex image generation requires Codex OAuth credentials. Run `hermes auth codex` or set HERMES_OPENAI_CODEX_API_KEY.",
        )?;
        let image_size = codex_image_size_from_tool_size(request.size.as_deref());
        let body = codex_image_responses_payload(
            prompt,
            image_size,
            self.config.quality.as_str(),
            self.config.chat_model.as_str(),
            source_images.as_slice(),
        );
        let text = self.post_codex_sse(token, &body).await?;
        let image_b64 = collect_codex_image_b64_from_sse(&text)?.ok_or_else(|| {
            ToolError::ExecutionFailed(
                "Codex response contained no image_generation_call result".into(),
            )
        })?;
        let image_path =
            save_codex_image_b64(&image_b64, &self.config.output_dir, &self.config.tier_id)?;
        Ok(response_format::format_codex_output(
            &self.config,
            prompt,
            image_size,
            &image_path,
            source_images.len(),
        ))
    }

    fn capabilities(&self) -> ImageGenCapabilities {
        ImageGenCapabilities {
            provider: Some("openai-codex".to_string()),
            model: Some(self.config.tier_id.clone()),
            modalities: vec!["text".to_string(), "image".to_string()],
            max_reference_images: CODEX_MAX_SOURCE_IMAGES,
        }
    }
}

impl OpenAICodexImageGenBackend {
    async fn post_codex_sse(&self, token: &str, body: &Value) -> Result<String, ToolError> {
        let url = http_ops::validate_image_api_url(
            &self.responses_url(),
            "Codex image generation request failed",
        )?;
        let mut req = crate::backends::browser::http_guard::require_client(&self.client)?
            .post(url)
            .header("Accept", "text/event-stream")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .json(body);
        for (name, value) in codex_cloudflare_headers(Some(token)) {
            req = req.header(name, value);
        }
        let resp = req.send().await.map_err(|e| {
            ToolError::ExecutionFailed(format!(
                "Codex image generation request failed: {}",
                e.without_url()
            ))
        })?;
        match http_ops::read_provider_text_or_error(
            resp,
            crate::backends::browser::http_guard::MAX_IMAGE_API_RESPONSE_BYTES,
            "Failed to read Codex image response",
        )
        .await?
        {
            Ok(text) => Ok(text),
            Err((status, text)) => Err(ToolError::ExecutionFailed(format!(
                "Codex Responses API returned HTTP {status}: {}",
                text.chars().take(500).collect::<String>()
            ))),
        }
    }
}

#[async_trait]
impl ImageGenBackend for OpenAiImageGenBackend {
    async fn generate(&self, request: ImageGenerateRequest) -> Result<String, ToolError> {
        let prompt = http_ops::require_image_prompt(&request)?;
        let token = http_ops::require_token(
            self.config.api_key.as_deref(),
            "OpenAI image generation requires credentials. Set OPENAI_API_KEY or configure image_gen.openai.api_key.",
        )?;
        let size = openai_image_size_from_tool_size(request.size.as_deref());
        let source_images = request.source_image_urls();
        let response = self
            .send_openai_image_request(token, prompt, size, &source_images)
            .await?;
        let data = match http_ops::read_provider_json_or_error(
            response,
            crate::backends::browser::http_guard::MAX_IMAGE_API_RESPONSE_BYTES,
            "Failed to read OpenAI image response",
            "OpenAI returned invalid JSON",
        )
        .await?
        {
            Ok(data) => data,
            Err((status, text)) => {
                return Err(ToolError::ExecutionFailed(format!(
                    "OpenAI image generation failed ({status}): {}",
                    openrouter_compat_error_message(&text)
                )));
            }
        };
        let first = data
            .get("data")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .ok_or_else(|| ToolError::ExecutionFailed("OpenAI returned no image data".into()))?;
        let image_path = save_provider_image_from_response(
            crate::backends::browser::http_guard::require_client(&self.client)?,
            first,
            &self.config.output_dir,
            "openai",
        )
        .await?;
        Ok(response_format::format_openai_output(
            &self.config,
            prompt,
            size,
            first,
            &image_path,
            source_images.len(),
        ))
    }

    fn capabilities(&self) -> ImageGenCapabilities {
        ImageGenCapabilities {
            provider: Some("openai".to_string()),
            model: Some(self.config.tier_id.clone()),
            modalities: vec!["text".to_string(), "image".to_string()],
            max_reference_images: OPENAI_MAX_REFERENCE_IMAGES,
        }
    }
}

impl OpenAiImageGenBackend {
    async fn send_openai_image_request(
        &self,
        token: &str,
        prompt: &str,
        size: &str,
        source_images: &[String],
    ) -> Result<reqwest::Response, ToolError> {
        if !source_images.is_empty() {
            return self
                .send_openai_edit_request(token, prompt, size, source_images)
                .await;
        }
        let url = http_ops::validate_image_api_url(
            &self.generations_url(),
            "OpenAI image generation failed",
        )?;
        let body = openai_image_generation_payload(prompt, size, self.config.quality.as_str());
        crate::backends::browser::http_guard::require_client(&self.client)?
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                http_ops::map_request_error(
                    e,
                    "OpenAI image generation timed out".into(),
                    None,
                    "OpenAI image generation failed",
                )
            })
    }

    async fn send_openai_edit_request(
        &self,
        token: &str,
        prompt: &str,
        size: &str,
        source_images: &[String],
    ) -> Result<reqwest::Response, ToolError> {
        let url = http_ops::validate_image_api_url(&self.edits_url(), "OpenAI image edit failed")?;
        let form = openai_image_edit_form(
            crate::backends::browser::http_guard::require_client(&self.client)?,
            source_images,
            prompt,
            size,
            self.config.quality.as_str(),
        )
        .await?;
        crate::backends::browser::http_guard::require_client(&self.client)?
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .multipart(form)
            .send()
            .await
            .map_err(|e| {
                http_ops::map_request_error(
                    e,
                    "OpenAI image edit timed out".into(),
                    None,
                    "OpenAI image edit failed",
                )
            })
    }
}

#[async_trait]
impl ImageGenBackend for OpenRouterCompatImageGenBackend {
    async fn generate(&self, request: ImageGenerateRequest) -> Result<String, ToolError> {
        let prompt = http_ops::require_image_prompt(&request)?;
        let display = self.config.provider.display_name();
        let token = http_ops::require_token(
            self.config.api_key.as_deref(),
            &format!(
                "{display} image generation requires credentials. Set {} or configure image_gen.{}.api_key.",
                self.config.provider.api_key_env_vars().join("/"),
                self.config.provider.config_key()
            ),
        )?;
        let aspect = openrouter_compat_aspect_from_tool_size(request.size.as_deref());
        let references: Vec<_> = openrouter_compat_reference_image_parts(&request)?
            .into_iter()
            .take(OPENROUTER_COMPAT_MAX_REFERENCE_IMAGES)
            .collect();
        let body = openrouter_compat_chat_payload(
            self.config.model.as_str(),
            prompt,
            aspect,
            references.as_slice(),
        );
        let data = self.post_openrouter_request(token, display, &body).await?;
        let images = extract_openrouter_compat_images(&data);
        let first = images.first().ok_or_else(|| {
            ToolError::ExecutionFailed(format!(
                "{display} returned no image. Ensure the model '{}' supports image output.",
                self.config.model
            ))
        })?;
        let image_path = save_openrouter_compat_generated_image(
            crate::backends::browser::http_guard::require_client(&self.client)?,
            first,
            &self.config.output_dir,
            self.config.provider.provider_id(),
        )
        .await?;
        Ok(response_format::format_openrouter_output(
            &self.config,
            response_format::OpenRouterOutput {
                prompt,
                aspect,
                first,
                image_path: &image_path,
                has_inputs: request.has_image_inputs(),
                source_count: references.len(),
            },
        ))
    }

    fn capabilities(&self) -> ImageGenCapabilities {
        ImageGenCapabilities {
            provider: Some(self.config.provider.provider_id().to_string()),
            model: Some(self.config.model.clone()),
            modalities: vec!["text".to_string(), "image".to_string()],
            max_reference_images: OPENROUTER_COMPAT_MAX_REFERENCE_IMAGES,
        }
    }
}

impl OpenRouterCompatImageGenBackend {
    async fn post_openrouter_request(
        &self,
        token: &str,
        display: &str,
        body: &Value,
    ) -> Result<Value, ToolError> {
        let req_prefix = format!("{display} image generation request failed");
        let url = http_ops::validate_image_api_url(&self.chat_completions_url(), &req_prefix)?;
        let conn_prefix = format!("{display} image generation connection error");
        let resp = crate::backends::browser::http_guard::require_client(&self.client)?
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("HTTP-Referer", OPENROUTER_COMPAT_HTTP_REFERER)
            .header("X-Title", OPENROUTER_COMPAT_X_TITLE)
            .json(body)
            .send()
            .await
            .map_err(|e| {
                http_ops::map_request_error(
                    e,
                    format!(
                        "{display} image generation timed out ({OPENROUTER_COMPAT_TIMEOUT_SECS}s)"
                    ),
                    Some(&conn_prefix),
                    &req_prefix,
                )
            })?;
        let read_prefix = format!("Failed to read {display} image response");
        let parse_prefix = format!("{display} returned invalid JSON");
        match http_ops::read_provider_json_or_error(
            resp,
            crate::backends::browser::http_guard::MAX_IMAGE_API_RESPONSE_BYTES,
            &read_prefix,
            &parse_prefix,
        )
        .await?
        {
            Ok(data) => Ok(data),
            Err((status, text)) => Err(ToolError::ExecutionFailed(format!(
                "{display} image generation failed ({status}): {}",
                openrouter_compat_error_message(&text)
            ))),
        }
    }
}

struct PreparedXaiRequest<'a> {
    url: String,
    body: Value,
    model: String,
    storage: Option<&'a XaiStoragePlan>,
    is_edit: bool,
    source_count: usize,
}

#[async_trait]
impl ImageGenBackend for XaiImageGenBackend {
    async fn generate(&self, request: ImageGenerateRequest) -> Result<String, ToolError> {
        let prompt = http_ops::require_image_prompt(&request)?;
        let token = http_ops::require_token(
            self.config.api_key.as_deref(),
            "No xAI credentials found. Sign in via `reformed auth add xai-oauth` or set XAI_API_KEY.",
        )?;
        let aspect = xai_aspect_from_tool_size(request.size.as_deref());
        let prepared = self.prepare_xai_request(prompt, aspect, &request)?;
        if let Some(plan) = prepared.storage {
            tracing::warn!("{}", plan.notice_text());
        }
        let data = self
            .post_xai_request(&prepared.url, token, &prepared.body)
            .await?;
        let first = data
            .get("data")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .ok_or_else(|| ToolError::ExecutionFailed("xAI returned no image data".into()))?;
        let image_ref = self.resolve_xai_image_ref(first).await?;
        Ok(response_format::format_xai_output(
            &self.config,
            response_format::XaiOutput {
                prompt,
                aspect,
                model: &prepared.model,
                storage: prepared.storage,
                is_edit: prepared.is_edit,
                source_count: prepared.source_count,
                data: &data,
                first,
                image_ref,
            },
        ))
    }

    fn capabilities(&self) -> ImageGenCapabilities {
        ImageGenCapabilities {
            provider: Some("xai".to_string()),
            model: Some(self.config.model.clone()),
            modalities: vec!["text".to_string(), "image".to_string()],
            max_reference_images: XAI_MAX_SOURCE_IMAGES - 1,
        }
    }
}

impl XaiImageGenBackend {
    fn prepare_xai_request(
        &self,
        prompt: &str,
        aspect: &str,
        request: &ImageGenerateRequest,
    ) -> Result<PreparedXaiRequest<'_>, ToolError> {
        let mut sources = request.source_image_urls();
        if sources.len() > XAI_MAX_SOURCE_IMAGES {
            return Err(ToolError::InvalidParams(format!(
                "xAI image editing supports at most {XAI_MAX_SOURCE_IMAGES} source images"
            )));
        }
        let is_edit = !sources.is_empty();
        let (url, mut body, model) = if is_edit {
            let fields = xai_image_fields(&mut sources)?;
            (
                self.edits_url(),
                xai_image_edit_payload(prompt, fields.as_slice()),
                DEFAULT_XAI_IMAGE_EDIT_MODEL.to_string(),
            )
        } else {
            (
                self.generations_url(),
                xai_image_generation_payload(
                    self.config.model.as_str(),
                    prompt,
                    aspect,
                    self.config.resolution.as_str(),
                ),
                self.config.model.clone(),
            )
        };
        let storage = self.config.storage.plan()?;
        if let Some(plan) = storage {
            body["storage_options"] = plan.request_options();
        }
        Ok(PreparedXaiRequest {
            url,
            body,
            model,
            storage,
            is_edit,
            source_count: sources.len(),
        })
    }

    async fn post_xai_request(
        &self,
        raw_url: &str,
        token: &str,
        body: &Value,
    ) -> Result<Value, ToolError> {
        let url = http_ops::validate_image_api_url(raw_url, "xAI image generation failed")?;
        let response = crate::backends::browser::http_guard::require_client(&self.client)?
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("User-Agent", "hermes-agent/image_gen")
            .json(body)
            .send()
            .await
            .map_err(|e| {
                http_ops::map_request_error(
                    e,
                    format!("xAI image generation timed out ({XAI_IMAGE_TIMEOUT_SECS}s)"),
                    Some("xAI connection error"),
                    "xAI image generation failed",
                )
            })?;
        match http_ops::read_provider_json_or_error(
            response,
            crate::backends::browser::http_guard::MAX_IMAGE_API_RESPONSE_BYTES,
            "Failed to read xAI image response",
            "xAI returned invalid JSON",
        )
        .await?
        {
            Ok(data) => Ok(data),
            Err((status, text)) => Err(ToolError::ExecutionFailed(format!(
                "xAI image generation failed ({status}): {}",
                openrouter_compat_error_message(&text)
            ))),
        }
    }

    async fn resolve_xai_image_ref(&self, first: &Value) -> Result<String, ToolError> {
        if let Some(public_url) = first
            .get("file_output")
            .and_then(|value| value.get("public_url"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Ok(public_url.to_string());
        }
        Ok(save_provider_image_from_response(
            crate::backends::browser::http_guard::require_client(&self.client)?,
            first,
            &self.config.output_dir,
            "xai",
        )
        .await?
        .to_string_lossy()
        .to_string())
    }
}

#[async_trait]
impl ImageGenBackend for KreaImageGenBackend {
    async fn generate(&self, request: ImageGenerateRequest) -> Result<String, ToolError> {
        let prompt = http_ops::require_image_prompt(&request)?;
        let token = http_ops::require_token(
            self.config.transport.auth_token(),
            "Krea image generation requires credentials. Set KREA_API_KEY or enable the Nous-managed Krea gateway.",
        )?;
        let model = krea_model_spec(&self.config.model).unwrap_or(KREA_MODELS[0]);
        let krea_aspect = krea_aspect_from_tool_size(request.size.as_deref());
        let references = krea_style_reference_objects(&request);
        let job_id = self
            .submit_krea_job(token, model, prompt, krea_aspect, &references)
            .await?;
        let job = self.poll_krea_job(&job_id).await?;
        http_ops::check_krea_terminal_status(&job_id, &job)?;
        let result_image_url = extract_krea_result_image_url(&job).ok_or_else(|| {
            ToolError::ExecutionFailed("Krea result contained no image URL".into())
        })?;
        let image_ref = self.cache_krea_image(&result_image_url).await;
        Ok(response_format::format_krea_output(
            response_format::KreaOutput {
                model,
                transport_label: self.config.transport.label(),
                creativity: &self.config.creativity,
                prompt,
                krea_aspect,
                source_count: references.len(),
                job_id: &job_id,
                result_image_url: &result_image_url,
                image_ref,
            },
        ))
    }

    fn capabilities(&self) -> ImageGenCapabilities {
        let model = krea_model_spec(&self.config.model).unwrap_or(KREA_MODELS[0]);
        ImageGenCapabilities {
            provider: Some("krea".to_string()),
            model: Some(model.id.to_string()),
            modalities: vec!["text".to_string(), "image".to_string()],
            max_reference_images: KREA_MAX_REFERENCE_IMAGES,
        }
    }
}

enum KreaPollStep {
    Done(Value),
    Pending(Option<String>),
}

impl KreaImageGenBackend {
    async fn submit_krea_job(
        &self,
        token: &str,
        model: KreaModelSpec,
        prompt: &str,
        krea_aspect: &str,
        references: &[Value],
    ) -> Result<String, ToolError> {
        let url = http_ops::validate_image_api_url(
            &self.config.transport.submit_url(model),
            "Krea image generation request failed",
        )?;
        let body = krea_submit_payload(prompt, krea_aspect, &self.config.creativity, references);
        let mut submit = crate::backends::browser::http_guard::require_client(&self.client)?
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("User-Agent", "Hermes-Agent/1.0 (krea-image-gen)")
            .json(&body);
        if self.config.transport.is_managed() {
            submit = submit.header("x-idempotency-key", uuid::Uuid::new_v4().to_string());
        }
        let response = submit.send().await.map_err(|e| {
            http_ops::map_request_error(
                e,
                format!("Krea submit timed out ({KREA_SUBMIT_TIMEOUT_SECS}s)"),
                Some("Krea connection error"),
                "Krea image generation request failed",
            )
        })?;
        parse_krea_submit_response(response, self.config.transport.is_managed(), model).await
    }

    async fn cache_krea_image(&self, result_image_url: &str) -> String {
        match save_generated_image_url(result_image_url, &self.config.output_dir, "krea").await {
            Ok(path) => path.to_string_lossy().to_string(),
            Err(err) => {
                tracing::warn!("Krea image could not be cached ({err})");
                result_image_url.to_string()
            }
        }
    }

    async fn poll_krea_job(&self, job_id: &str) -> Result<Value, ToolError> {
        let (token, job_url) = self.prepare_krea_poll(job_id)?;
        let deadline = Instant::now() + self.config.poll_timeout;
        let mut interval = self.config.poll_initial_interval;
        let mut last_status: Option<String> = None;

        loop {
            if !interval.is_zero() {
                tokio::time::sleep(interval).await;
            }
            interval = scale_duration(interval, KREA_POLL_BACKOFF, self.config.poll_max_interval);
            match self
                .poll_krea_once(&job_url, job_id, token, deadline)
                .await?
            {
                KreaPollStep::Done(job) => return Ok(job),
                KreaPollStep::Pending(status) => {
                    last_status = status.or(last_status);
                    ensure_krea_poll_deadline(
                        job_id,
                        self.config.poll_timeout,
                        deadline,
                        last_status.as_deref(),
                    )?;
                }
            }
        }
    }

    fn prepare_krea_poll(&self, job_id: &str) -> Result<(&str, String), ToolError> {
        let token = http_ops::require_token(
            self.config.transport.auth_token(),
            "Krea image generation requires credentials during poll.",
        )?;
        let job_url = http_ops::validate_image_api_url(
            &self.config.transport.job_url(job_id),
            &format!("Krea poll failed for job {job_id}"),
        )?;
        Ok((token, job_url))
    }

    async fn poll_krea_once(
        &self,
        job_url: &str,
        job_id: &str,
        token: &str,
        deadline: Instant,
    ) -> Result<KreaPollStep, ToolError> {
        let Some(response) = self
            .send_krea_poll_request(job_url, job_id, token, deadline)
            .await?
        else {
            return Ok(KreaPollStep::Pending(None));
        };
        match crate::backends::browser::http_guard::read_bounded_status_body(
            response,
            crate::backends::browser::http_guard::MAX_JSON_RESPONSE_BYTES,
            crate::backends::browser::http_guard::MAX_ERROR_BODY_BYTES,
            "Failed to read Krea poll response",
        )
        .await
        .map_err(ToolError::ExecutionFailed)?
        {
            crate::backends::browser::http_guard::BoundedHttpBody::Success(bytes) => {
                parse_krea_poll_step(job_id, &bytes, deadline)
            }
            crate::backends::browser::http_guard::BoundedHttpBody::HttpError { status, body } => {
                handle_krea_poll_http_error(job_id, status, &body, deadline)
            }
        }
    }

    async fn send_krea_poll_request(
        &self,
        job_url: &str,
        job_id: &str,
        token: &str,
        deadline: Instant,
    ) -> Result<Option<reqwest::Response>, ToolError> {
        match crate::backends::browser::http_guard::require_client(&self.client)?
            .get(job_url)
            .header("Authorization", format!("Bearer {token}"))
            .header("User-Agent", "Hermes-Agent/1.0 (krea-image-gen)")
            .send()
            .await
        {
            Ok(response) => Ok(Some(response)),
            Err(err) if Instant::now() < deadline && (err.is_timeout() || err.is_connect()) => {
                Ok(None)
            }
            Err(err) => Err(ToolError::ExecutionFailed(format!(
                "Krea poll timed out for job {job_id}: {}",
                err.without_url()
            ))),
        }
    }
}

async fn parse_krea_submit_response(
    response: reqwest::Response,
    is_managed: bool,
    model: KreaModelSpec,
) -> Result<String, ToolError> {
    let data = match http_ops::read_provider_json_or_error(
        response,
        crate::backends::browser::http_guard::MAX_JSON_RESPONSE_BYTES,
        "Failed to read Krea submit response",
        "Krea returned invalid JSON on submit",
    )
    .await?
    {
        Ok(data) => data,
        Err((status, text)) => {
            return Err(http_ops::format_krea_submit_error(
                is_managed, model, status, &text,
            ));
        }
    };
    data.get("job_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| ToolError::ExecutionFailed("Krea submit response missing job_id".into()))
}

fn ensure_krea_poll_deadline(
    job_id: &str,
    poll_timeout: Duration,
    deadline: Instant,
    last_status: Option<&str>,
) -> Result<(), ToolError> {
    if Instant::now() >= deadline {
        let status = last_status.unwrap_or("unknown");
        return Err(ToolError::ExecutionFailed(format!(
            "Krea job {job_id} did not complete within {}s (last status: {status})",
            poll_timeout.as_secs(),
        )));
    }
    Ok(())
}

fn handle_krea_poll_http_error(
    job_id: &str,
    status: reqwest::StatusCode,
    body: &str,
    deadline: Instant,
) -> Result<KreaPollStep, ToolError> {
    if KREA_RETRYABLE_POLL_STATUSES.contains(&status.as_u16()) && Instant::now() < deadline {
        return Ok(KreaPollStep::Pending(None));
    }
    Err(ToolError::ExecutionFailed(format!(
        "Krea poll failed ({status}) for job {job_id}: {}",
        krea_error_message(body)
    )))
}

fn parse_krea_poll_step(
    job_id: &str,
    bytes: &[u8],
    deadline: Instant,
) -> Result<KreaPollStep, ToolError> {
    let job: Value = match serde_json::from_slice(bytes) {
        Ok(job) => job,
        Err(err) if Instant::now() < deadline => {
            tracing::warn!("Krea poll returned invalid JSON for job {job_id}: {err}");
            return Ok(KreaPollStep::Pending(None));
        }
        Err(err) => {
            return Err(ToolError::ExecutionFailed(format!(
                "Krea poll returned invalid JSON: {err}"
            )));
        }
    };
    let status = job
        .get("status")
        .and_then(Value::as_str)
        .map(str::to_string);
    if status
        .as_deref()
        .is_some_and(|s| matches!(s, "completed" | "failed" | "cancelled"))
        || job
            .get("completed_at")
            .is_some_and(|value| !value.is_null())
    {
        return Ok(KreaPollStep::Done(job));
    }
    Ok(KreaPollStep::Pending(status))
}

#[async_trait]
impl ImageGenBackend for ImageGenRuntimeBackend {
    async fn generate(&self, request: ImageGenerateRequest) -> Result<String, ToolError> {
        match self {
            Self::Fal(backend) => backend.generate(request).await,
            Self::OpenAi(backend) => backend.generate(request).await,
            Self::OpenAICodex(backend) => backend.generate(request).await,
            Self::OpenRouterCompat(backend) => backend.generate(request).await,
            Self::Xai(backend) => backend.generate(request).await,
            Self::Krea(backend) => backend.generate(request).await,
        }
    }

    fn capabilities(&self) -> ImageGenCapabilities {
        match self {
            Self::Fal(backend) => backend.capabilities(),
            Self::OpenAi(backend) => backend.capabilities(),
            Self::OpenAICodex(backend) => backend.capabilities(),
            Self::OpenRouterCompat(backend) => backend.capabilities(),
            Self::Xai(backend) => backend.capabilities(),
            Self::Krea(backend) => backend.capabilities(),
        }
    }
}
