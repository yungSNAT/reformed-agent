//! Bounded streaming JSON-RPC line framing for the ACP stdio server.

use std::io;
use tokio::io::AsyncBufRead;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncRead;
use tokio::io::BufReader;

/// Maximum JSON-RPC line length accepted by the ACP stdio server (16 MiB).
pub(crate) const MAX_ACP_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Outcome of reading a single newline-delimited JSON-RPC frame.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FrameReadOutcome {
    Line(String),
    Oversized { dropped_bytes: usize },
    Eof,
}

/// Cancellation-safe streaming reader for bounded newline-delimited frames.
pub(crate) struct BoundedFrameReader<R> {
    reader: BufReader<R>,
    max_bytes: usize,
    state: LineAccumulator,
}

impl<R: AsyncRead + Unpin> BoundedFrameReader<R> {
    pub(crate) fn new(reader: R, max_bytes: usize) -> Self {
        Self {
            reader: BufReader::new(reader),
            max_bytes,
            state: LineAccumulator::default(),
        }
    }

    pub(crate) async fn next_frame(&mut self) -> io::Result<FrameReadOutcome> {
        self.state.read_from(&mut self.reader, self.max_bytes).await
    }
}

/// Read one newline-delimited line from a buffered async reader with a strict byte cap.
///
/// Once a line exceeds `max_bytes`, accumulated bytes are released and the rest of
/// the line is drained through `\n` (or EOF) without further heap allocation.
#[cfg(test)]
pub(crate) async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> io::Result<FrameReadOutcome> {
    LineAccumulator::default()
        .read_from(reader, max_bytes)
        .await
}

#[derive(Default)]
struct LineAccumulator {
    buf: Vec<u8>,
    oversized_bytes: Option<usize>,
}

impl LineAccumulator {
    async fn read_from<R: AsyncBufRead + Unpin>(
        &mut self,
        reader: &mut R,
        max_bytes: usize,
    ) -> io::Result<FrameReadOutcome> {
        loop {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                return self.finish_eof();
            }
            let (consume_len, result) = self.ingest_chunk(available, max_bytes);
            reader.consume(consume_len);
            if let Some(outcome) = result? {
                return Ok(outcome);
            }
        }
    }

    fn finish_eof(&mut self) -> io::Result<FrameReadOutcome> {
        if let Some(dropped_bytes) = self.oversized_bytes.take() {
            return Ok(FrameReadOutcome::Oversized { dropped_bytes });
        }
        if self.buf.is_empty() {
            return Ok(FrameReadOutcome::Eof);
        }
        decode_line(std::mem::take(&mut self.buf), false)
    }

    fn ingest_chunk(
        &mut self,
        available: &[u8],
        max_bytes: usize,
    ) -> (usize, io::Result<Option<FrameReadOutcome>>) {
        let (segment, consume_len, found_newline) = match available.iter().position(|&b| b == b'\n')
        {
            Some(pos) => (&available[..pos], pos + 1, true),
            None => (available, available.len(), false),
        };
        if let Some(dropped) = self.oversized_bytes {
            let total = dropped.saturating_add(segment.len());
            if found_newline {
                self.oversized_bytes = None;
                return (
                    consume_len,
                    Ok(Some(FrameReadOutcome::Oversized {
                        dropped_bytes: total,
                    })),
                );
            }
            self.oversized_bytes = Some(total);
            return (consume_len, Ok(None));
        }
        (
            consume_len,
            self.append_or_overflow(segment, found_newline, max_bytes),
        )
    }

    fn append_or_overflow(
        &mut self,
        segment: &[u8],
        found_newline: bool,
        max_bytes: usize,
    ) -> io::Result<Option<FrameReadOutcome>> {
        let total_len = self.buf.len().saturating_add(segment.len());
        if total_len > max_bytes {
            self.buf = Vec::new();
            if found_newline {
                return Ok(Some(FrameReadOutcome::Oversized {
                    dropped_bytes: total_len,
                }));
            }
            self.oversized_bytes = Some(total_len);
            return Ok(None);
        }
        push_bounded(&mut self.buf, segment, max_bytes);
        if found_newline {
            return decode_line(std::mem::take(&mut self.buf), true).map(Some);
        }
        Ok(None)
    }
}

fn push_bounded(buf: &mut Vec<u8>, segment: &[u8], max_bytes: usize) {
    let needed = buf.len() + segment.len();
    if buf.capacity() < needed {
        let doubled = buf.capacity().saturating_mul(2);
        let target = needed.max(doubled).min(max_bytes);
        buf.reserve_exact(target - buf.len());
    }
    buf.extend_from_slice(segment);
}

fn decode_line(mut bytes: Vec<u8>, strip_cr: bool) -> io::Result<FrameReadOutcome> {
    if strip_cr && bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8(bytes)
        .map(FrameReadOutcome::Line)
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "ACP input stream did not contain valid UTF-8",
            )
        })
}
