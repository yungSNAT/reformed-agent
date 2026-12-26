// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

use crate::platforms::send_limit::platform_wait;
use crate::relay::http_guard::{
    read_bounded_json, read_bounded_text, PLATFORM_JSON_MAX_BYTES, SMALL_HTTP_BODY_MAX_BYTES,
};

impl TelegramAdapter {
    /// POST JSON to a Telegram API endpoint and deserialize the response.
    ///
    /// Detects HTTP 429 (rate limited) responses, extracts `retry_after`
    /// from the response body, sleeps, then retries up to
    /// `RATE_LIMIT_MAX_RETRIES` times.
    pub(in super::super) fn telegram_response_error<T>(
        method: &str,
        response: &TelegramResponse<T>,
    ) -> GatewayError {
        if let Some(retry_after_secs) = response
            .parameters
            .as_ref()
            .and_then(|parameters| parameters.retry_after)
        {
            return GatewayError::RateLimited {
                retry_after_secs: Some(retry_after_secs),
            };
        }

        GatewayError::SendFailed(
            response
                .description
                .clone()
                .unwrap_or_else(|| format!("{method} failed")),
        )
    }

    pub(in super::super) fn retry_after_from_telegram_body(text: &str) -> Option<u64> {
        serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .and_then(|value| value.get("parameters")?.get("retry_after")?.as_u64())
    }

    pub(in super::super) async fn post_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        body: &serde_json::Value,
    ) -> Result<TelegramResponse<T>, GatewayError> {
        self.post_json_with_request_timeout(url, body, None).await
    }

    async fn send_json_request(
        &self,
        url: &str,
        body: &serde_json::Value,
        request_timeout: Option<Duration>,
    ) -> Result<reqwest::Response, GatewayError> {
        let mut request = self.client.post(url).json(body);
        if let Some(timeout) = request_timeout {
            request = request.timeout(timeout);
        }
        request.send().await.map_err(|e| {
            // Only a connect-phase failure is safe to retry; after that
            // Telegram may have acted on the request.
            let connect = e.is_connect();
            let text = format!("Telegram API request failed: {}", e.without_url());
            if connect {
                GatewayError::ConnectionFailed(text)
            } else {
                GatewayError::SendFailed(text)
            }
        })
    }

    async fn read_rate_limit_retry_after(resp: reqwest::Response) -> u64 {
        let text = read_bounded_text(resp, SMALL_HTTP_BODY_MAX_BYTES)
            .await
            .unwrap_or_default();
        Self::retry_after_from_telegram_body(&text).unwrap_or(5)
    }

    async fn read_error_body(resp: reqwest::Response) -> String {
        match read_bounded_text(resp, SMALL_HTTP_BODY_MAX_BYTES).await {
            Ok(text) | Err(text) => text,
        }
    }

    pub(in super::super) async fn post_json_with_request_timeout<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        body: &serde_json::Value,
        request_timeout: Option<Duration>,
    ) -> Result<TelegramResponse<T>, GatewayError> {
        let mut retries = 0u32;

        loop {
            let resp = self.send_json_request(url, body, request_timeout).await?;
            let status = resp.status();

            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                let retry_after = Self::read_rate_limit_retry_after(resp).await;
                retries += 1;
                if retries > RATE_LIMIT_MAX_RETRIES {
                    return Err(GatewayError::RateLimited {
                        retry_after_secs: Some(retry_after),
                    });
                }

                warn!(retry_after, retries, "Telegram API rate limited");
                platform_wait(tokio::time::sleep(Duration::from_secs(retry_after))).await;
                continue;
            }

            if !status.is_success() {
                let text = Self::read_error_body(resp).await;
                return Err(GatewayError::SendFailed(format!(
                    "Telegram API returned HTTP {status}: {text}"
                )));
            }

            return read_bounded_json(resp, PLATFORM_JSON_MAX_BYTES)
                .await
                .map_err(|err| {
                    // The POST was accepted. A decode failure is unsafe to retry.
                    GatewayError::SendFailed(format!(
                        "Failed to parse Telegram API response: {err}"
                    ))
                });
        }
    }

    /// Resolve a `ParseMode` to the Telegram API string.
    pub(in super::super) fn resolve_parse_mode(
        &self,
        parse_mode: Option<ParseMode>,
    ) -> Option<&'static str> {
        match parse_mode {
            Some(ParseMode::Markdown) => Some("MarkdownV2"),
            Some(ParseMode::Html) => Some("HTML"),
            Some(ParseMode::Plain) | None => {
                if self.config.parse_markdown {
                    Some("MarkdownV2")
                } else if self.config.parse_html {
                    Some("HTML")
                } else {
                    None
                }
            }
        }
    }

    /// Determine the appropriate send method for a file based on extension.
    pub(in super::super) fn media_method_for_extension(ext: &str) -> (&'static str, &'static str) {
        match ext {
            "jpg" | "jpeg" | "png" | "webp" => ("sendPhoto", "photo"),
            "gif" => ("sendAnimation", "animation"),
            "mp4" | "mov" | "avi" | "mkv" | "webm" => ("sendVideo", "video"),
            "mp3" | "aac" | "m4a" => ("sendAudio", "audio"),
            "ogg" | "oga" => ("sendVoice", "voice"),
            "webm_sticker" | "tgs" => ("sendSticker", "sticker"),
            _ => ("sendDocument", "document"),
        }
    }
}

#[cfg(test)]
mod bounds_tests;
