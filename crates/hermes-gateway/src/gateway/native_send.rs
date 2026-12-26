// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! What to do once an adapter has tried to send an image or a file natively.

use super::*;

impl Gateway {
    /// Send `fallback` as text if `sent` failed, unless `attachment` may have arrived.
    ///
    /// An unconfirmed send is logged but is not an error, because callers answer an error by
    /// sending the whole message again, which would repeat its text.
    pub(super) async fn finish_native_send(
        adapter: &Arc<dyn PlatformAdapter>,
        chat_id: &str,
        sent: Result<(), GatewayError>,
        attachment: &str,
        fallback: &str,
        options: &SendMessageOptions,
        delivered: &mut bool,
    ) -> Result<(), GatewayError> {
        let Err(error) = sent else {
            *delivered = true;
            return Ok(());
        };
        let platform = adapter.platform_name();
        if may_have_arrived(&error) {
            warn!(platform, chat_id, attachment, %error, "native send unconfirmed; no fallback");
            *delivered = true;
            return Ok(());
        }
        warn!(platform, chat_id, attachment, %error, "native send failed; falling back to text");
        Self::send_fallback(adapter, chat_id, fallback, options, delivered).await
    }

    /// Send plain text in place of an attachment.
    ///
    /// `delivered` says whether an earlier part of the message has arrived. If so, or if this text
    /// itself may have arrived, a failure is only logged, because an error would make callers send
    /// what arrived again.
    pub(super) async fn send_fallback(
        adapter: &Arc<dyn PlatformAdapter>,
        chat_id: &str,
        fallback: &str,
        options: &SendMessageOptions,
        delivered: &mut bool,
    ) -> Result<(), GatewayError> {
        let sent = Self::send_adapter_text_with_options(
            adapter,
            chat_id,
            fallback,
            Some(ParseMode::Plain),
            options.clone(),
        )
        .await;
        let platform = adapter.platform_name();
        match sent {
            Err(error) if *delivered || may_have_arrived(&error) => {
                warn!(platform, chat_id, %error, "text fallback failed; sending the rest");
            }
            sent => sent?,
        }
        *delivered = true;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/native_send.rs"]
mod tests;
