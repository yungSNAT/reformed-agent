// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

async fn handle_stop_run(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    runtime: &ApiServerRuntime,
    run_id: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::AsyncWriteExt;

    let stop_record = runtime.run_store.write().await.update(run_id, |record| {
        if record.is_active() {
            record.status = "stopping".to_string();
            record.push_event("run.stopping", None);
        }
    });

    if let Some(record) = stop_record.filter(|record| record.status == "stopping") {
        if let Some(waiter) = runtime
            .run_cancels
            .read()
            .await
            .pending
            .get(run_id)
            .cloned()
        {
            waiter.notify_waiters();
        }
        let body = serde_json::json!({
            "id": run_id,
            "run_id": run_id,
            "object": "hermes.run",
            "status": record.status,
        });
        let resp = json_http_response(HTTP_OK, &body)?;
        writer.write_all(resp.as_bytes()).await?;
    } else if let Some(waiter) = runtime
        .run_cancels
        .read()
        .await
        .pending
        .get(run_id)
        .cloned()
    {
        waiter.notify_waiters();
        let body = serde_json::json!({
            "id": run_id,
            "run_id": run_id,
            "object": "hermes.run",
            "status": "stopping"
        });
        let resp = json_http_response(HTTP_OK, &body)?;
        writer.write_all(resp.as_bytes()).await?;
    } else {
        write_json(
            writer,
            HTTP_NOT_FOUND,
            &api_error("Run not found", "not_found", 404),
        )
        .await?;
    }

    Ok(())
}

async fn handle_post_runs(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    runtime: &ApiServerRuntime,
    body_bytes: &[u8],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let body_str = String::from_utf8_lossy(body_bytes);
    let parsed: Result<RunRequest, _> = serde_json::from_str(&body_str);
    match parsed {
        Ok(req) => {
            let run_id = make_run_id();
            let mut input_messages = response_input_messages(req.input);
            if !input_messages_have_non_empty_user_content(&input_messages) {
                write_json(
                    writer,
                    HTTP_BAD_REQUEST,
                    &api_error(
                        "Request must include non-empty input",
                        "invalid_request_error",
                        400,
                    ),
                )
                .await?;
                return Ok(());
            }

            let mut messages = req.conversation_history.unwrap_or_default();
            messages.append(&mut input_messages);
            let prompt = build_prompt_from_messages(&messages).unwrap_or_default();

            let Some(ids) = validate_or_bad_request(
                writer,
                req.session_id.as_deref(),
                req.user.as_deref(),
                None,
                None,
            )
            .await?
            else {
                return Ok(());
            };
            let session_id = ids.session_id.unwrap_or_else(|| run_id.clone());
            let user_id = ids.user_id;
            let record = RunRecord::new(
                run_id.clone(),
                session_id.clone(),
                user_id.clone(),
                req.model.clone(),
                req.provider.clone(),
                req.personality.clone(),
            );
            runtime.run_store.write().await.insert(record);

            let inbound = ApiInboundRequest {
                request_id: run_id.clone(),
                session_id: session_id.clone(),
                user_id,
                model: req.model.clone(),
                provider: req.provider.clone(),
                personality: req.personality.clone(),
                prompt,
            };

            tokio::spawn(run_background_request(
                runtime.mailbox.clone(),
                runtime.run_cancels.clone(),
                runtime.run_store.clone(),
                runtime.inbound_tx.clone(),
                inbound,
                session_id.clone(),
            ));

            let body = serde_json::json!({
                "id": run_id,
                "run_id": run_id,
                "object": "hermes.run",
                "status": "started",
                "session_id": session_id,
            });
            write_json(writer, HTTP_ACCEPTED, &body).await?;
        }
        Err(e) => {
            write_json(
                writer,
                HTTP_BAD_REQUEST,
                &api_error(
                    format!("Invalid request: {e}"),
                    "invalid_request_error",
                    400,
                ),
            )
            .await?;
        }
    }

    Ok(())
}

async fn handle_run_approval(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    runtime: &ApiServerRuntime,
    run_id: &str,
    body_bytes: &[u8],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if runtime.run_store.read().await.get(run_id).is_none() {
        write_json(
            writer,
            HTTP_NOT_FOUND,
            &api_error("Run not found", "not_found", 404),
        )
        .await?;
        return Ok(());
    }
    let body_str = String::from_utf8_lossy(body_bytes);
    let parsed: Result<RunApprovalRequest, _> = serde_json::from_str(&body_str);
    match parsed {
        Ok(req) => {
            let _choice = req.choice;
            let _all = req.all;
            write_json(
                writer,
                HTTP_CONFLICT,
                &api_error("Run has no pending approval", "approval_not_pending", 409),
            )
            .await?;
        }
        Err(e) => {
            write_json(
                writer,
                HTTP_BAD_REQUEST,
                &api_error(
                    format!("Invalid request: {e}"),
                    "invalid_request_error",
                    400,
                ),
            )
            .await?;
        }
    }

    Ok(())
}

const SSE_CONTENT_CHUNK_BYTES: usize = 1024;
const SSE_FLUSH_THRESHOLD_BYTES: usize = 128 * 1024;

fn push_sse_data<T: Serialize>(out: &mut Vec<u8>, value: &T) -> serde_json::Result<()> {
    out.extend_from_slice(b"data: ");
    serde_json::to_writer(&mut *out, value)?;
    out.extend_from_slice(b"\n\n");
    Ok(())
}

fn build_sse_content_prefix(
    request_id: &str,
    model: &str,
    created: i64,
) -> serde_json::Result<Vec<u8>> {
    use std::io::Write as _;

    let mut prefix = Vec::with_capacity(128 + request_id.len() + model.len());
    prefix.extend_from_slice(br#"data: {"id":"#);
    serde_json::to_writer(&mut prefix, request_id)?;
    prefix.extend_from_slice(br#","object":"chat.completion.chunk","created":"#);
    let _ = write!(prefix, "{created}");
    prefix.extend_from_slice(br#","model":"#);
    serde_json::to_writer(&mut prefix, model)?;
    prefix.extend_from_slice(br#","choices":[{"index":0,"delta":{"content":"#);
    Ok(prefix)
}

async fn write_chat_completion_sse(
    writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    request_id: &str,
    model: &str,
    reply: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::AsyncWriteExt;

    let header = sse_http_header();
    let chunk_count = reply.len().div_ceil(SSE_CONTENT_CHUNK_BYTES);
    let cap = (header.len() + reply.len() + chunk_count * 220 + 512)
        .min(SSE_FLUSH_THRESHOLD_BYTES + 4096);
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(header.as_bytes());

    let role_chunk = ApiServerAdapter::make_stream_chunk(request_id, model, None, false);
    push_sse_data(&mut out, &role_chunk)?;

    if !reply.is_empty() {
        let prefix = build_sse_content_prefix(request_id, model, role_chunk.created)?;
        let mut rest = reply;
        while !rest.is_empty() {
            let (text, tail) = rest.split_at(rest.floor_char_boundary(SSE_CONTENT_CHUNK_BYTES));
            rest = tail;
            out.extend_from_slice(&prefix);
            serde_json::to_writer(&mut out, text)?;
            out.extend_from_slice(b"},\"finish_reason\":null}]}\n\n");
            if out.len() >= SSE_FLUSH_THRESHOLD_BYTES {
                writer.write_all(&out).await?;
                out.clear();
            }
        }
    }

    let done_chunk = ApiServerAdapter::make_stream_chunk(request_id, model, None, true);
    push_sse_data(&mut out, &done_chunk)?;
    out.extend_from_slice(b"data: [DONE]\n\n");
    writer.write_all(&out).await?;
    Ok(())
}

async fn handle_post_chat_completions(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    runtime: &ApiServerRuntime,
    body_bytes: &[u8],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::AsyncWriteExt;

    let body_str = String::from_utf8_lossy(body_bytes);

    let parsed: Result<ChatCompletionRequest, _> = serde_json::from_str(&body_str);
    match parsed {
        Ok(req) => {
            let request_id = ApiServerAdapter::make_completion_id();
            let model = req.model.as_deref().unwrap_or("hermes").to_string();
            let prompt = build_prompt_from_messages(&req.messages).unwrap_or_default();
            if prompt.trim().is_empty() {
                write_json(
                    writer,
                    HTTP_BAD_REQUEST,
                    &api_error(
                        "Request must include at least one user message",
                        "invalid_request_error",
                        400,
                    ),
                )
                .await?;
                return Ok(());
            }

            let Some(ids) = validate_or_bad_request(
                writer,
                req.session_id.as_deref(),
                req.user.as_deref(),
                None,
                None,
            )
            .await?
            else {
                return Ok(());
            };
            let session_id = ids.session_id.unwrap_or_else(|| request_id.clone());
            let mailbox_key = session_id.clone();
            let user_id = ids.user_id;
            let inbound = ApiInboundRequest {
                request_id: request_id.clone(),
                session_id,
                user_id,
                model: req.model.clone(),
                provider: req.provider.clone(),
                personality: req.personality.clone(),
                prompt,
            };

            let reply = match run_api_request(
                runtime.mailbox.clone(),
                runtime.run_cancels.clone(),
                runtime.inbound_tx.clone(),
                inbound,
                mailbox_key,
            )
            .await
            {
                Ok(reply) => reply,
                Err((status, body)) => {
                    let resp = json_http_response(status, &body)?;
                    writer.write_all(resp.as_bytes()).await?;
                    return Ok(());
                }
            };

            if req.stream {
                write_chat_completion_sse(writer, &request_id, &model, &reply).await?;
            } else {
                let response =
                    ApiServerAdapter::make_non_streaming_response(&request_id, &model, &reply);
                let resp = http_response(
                    HTTP_OK,
                    "application/json",
                    &serde_json::to_string(&response)?,
                );
                writer.write_all(resp.as_bytes()).await?;
            }
        }
        Err(e) => {
            write_json(
                writer,
                HTTP_BAD_REQUEST,
                &api_error(
                    format!("Invalid request: {e}"),
                    "invalid_request_error",
                    400,
                ),
            )
            .await?;
        }
    }

    Ok(())
}

async fn handle_post_responses(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    runtime: &ApiServerRuntime,
    body_bytes: &[u8],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::AsyncWriteExt;

    let body_str = String::from_utf8_lossy(body_bytes);
    let parsed: Result<ResponsesRequest, _> = serde_json::from_str(&body_str);
    match parsed {
        Ok(req) => {
            let request_id = format!(
                "resp_{}",
                &uuid::Uuid::new_v4().to_string().replace('-', "")[..24]
            );
            let model = req.model.as_deref().unwrap_or("hermes").to_string();
            let mut messages = response_input_messages(req.input);
            let Some(ids) = validate_or_bad_request(
                writer,
                req.session_id.as_deref(),
                req.user.as_deref(),
                req.conversation.as_deref(),
                req.previous_response_id.as_deref(),
            )
            .await?
            else {
                return Ok(());
            };
            let valid_prev_id = ids.previous_response_id;
            let valid_conversation = ids.conversation;
            let valid_session_id = ids.session_id;
            let user_id = ids.user_id;

            let previous_response_id = if let Some(id) = valid_prev_id {
                let exists = runtime.response_store.write().await.get(&id).is_some();
                if !exists {
                    write_json(
                        writer,
                        HTTP_NOT_FOUND,
                        &api_error("Previous response not found", "not_found", 404),
                    )
                    .await?;
                    return Ok(());
                }
                Some(id)
            } else if let Some(conversation) = valid_conversation.as_deref() {
                runtime
                    .response_store
                    .write()
                    .await
                    .get_conversation(conversation)
            } else {
                None
            };

            if let Some(previous_id) = previous_response_id.as_deref() {
                if let Some(previous) = runtime.response_store.write().await.get(previous_id) {
                    let mut history = previous.conversation_history;
                    history.append(&mut messages);
                    messages = history;
                }
            }

            let prompt = build_prompt_from_messages(&messages).unwrap_or_default();
            if prompt.trim().is_empty() {
                write_json(
                    writer,
                    HTTP_BAD_REQUEST,
                    &api_error(
                        "Request must include non-empty input",
                        "invalid_request_error",
                        400,
                    ),
                )
                .await?;
                return Ok(());
            }

            let session_id = valid_session_id
                .or_else(|| valid_conversation.clone())
                .unwrap_or_else(|| request_id.clone());
            let inbound = ApiInboundRequest {
                request_id: request_id.clone(),
                session_id: session_id.clone(),
                user_id,
                model: req.model.clone(),
                provider: req.provider.clone(),
                personality: req.personality.clone(),
                prompt,
            };

            let reply = match run_api_request(
                runtime.mailbox.clone(),
                runtime.run_cancels.clone(),
                runtime.inbound_tx.clone(),
                inbound,
                session_id,
            )
            .await
            {
                Ok(reply) => reply,
                Err((status, body)) => {
                    let resp = json_http_response(status, &body)?;
                    writer.write_all(resp.as_bytes()).await?;
                    return Ok(());
                }
            };

            let response = make_responses_api_body(
                &request_id,
                &model,
                &reply,
                previous_response_id.as_deref(),
            );

            if req.store {
                let mut conversation_history = messages;
                conversation_history.push(ChatMessage {
                    role: "assistant".to_string(),
                    content: reply.clone(),
                });
                let mut guard = runtime.response_store.write().await;
                guard.put(
                    request_id.clone(),
                    StoredApiResponse {
                        response: response.clone(),
                        conversation_history,
                    },
                );
                if let Some(conversation) = valid_conversation {
                    guard.set_conversation(conversation, request_id.clone());
                }
            }

            if req.stream {
                use std::fmt::Write as _;

                let mut out = sse_http_header();
                let _ = write!(out, "data: {response}\n\ndata: [DONE]\n\n");
                writer.write_all(out.as_bytes()).await?;
            } else {
                let resp = json_http_response(HTTP_OK, &response)?;
                writer.write_all(resp.as_bytes()).await?;
            }
        }
        Err(e) => {
            write_json(
                writer,
                HTTP_BAD_REQUEST,
                &api_error(
                    format!("Invalid request: {e}"),
                    "invalid_request_error",
                    400,
                ),
            )
            .await?;
        }
    }

    Ok(())
}
