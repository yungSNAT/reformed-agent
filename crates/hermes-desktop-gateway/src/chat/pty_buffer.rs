//! Bounded per-PTY output ring buffer, ownership identity and typed errors for PR M4.

use std::collections::VecDeque;
use std::fmt;

/// Maximum buffered output retained per active PTY (256 KiB).
pub const PTY_RING_MAX_BYTES: usize = 256 * 1024;

/// Maximum combined ring-buffer allocation across all active PTYs in one gateway (8 MiB).
pub const GATEWAY_PTY_MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Maximum single write payload accepted from a client (64 KiB).
pub const PTY_MAX_WRITE_BYTES: usize = 64 * 1024;

/// Canonical ownership tuple binding a PTY to one profile, workspace and session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PtyOwner {
    pub profile_id: String,
    pub workspace_id: String,
    pub session_id: String,
}

/// Output chunk returned by [`PtyRingBuffer::read_since`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyReadChunk {
    pub bytes: Vec<u8>,
    pub next_seq: u64,
    pub truncated: bool,
}

/// Bounded byte ring buffer with monotonic sequence tracking and explicit truncation detection.
#[derive(Debug, Clone)]
pub struct PtyRingBuffer {
    buf: VecDeque<u8>,
    max_bytes: usize,
    base_seq: u64,
    next_seq: u64,
}

impl PtyRingBuffer {
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        let cap = max_bytes.max(1);
        Self {
            buf: VecDeque::new(),
            max_bytes: cap,
            base_seq: 0,
            next_seq: 0,
        }
    }

    /// Appends `chunk`, evicting the oldest bytes if the ring exceeds `max_bytes`.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn push(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        if chunk.len() >= self.max_bytes {
            let skip = chunk.len() - self.max_bytes;
            self.buf.clear();
            self.buf.extend(&chunk[skip..]);
            self.next_seq = self.next_seq.saturating_add(chunk.len() as u64);
            self.base_seq = self.next_seq.saturating_sub(self.buf.len() as u64);
            return;
        }
        let overflow = self
            .buf
            .len()
            .saturating_add(chunk.len())
            .saturating_sub(self.max_bytes);
        if overflow > 0 {
            self.buf.drain(..overflow);
            self.base_seq = self.base_seq.saturating_add(overflow as u64);
        }
        self.buf.extend(chunk);
        self.next_seq = self.next_seq.saturating_add(chunk.len() as u64);
    }

    /// Reads all buffered bytes from `since_seq` onwards. Sets `truncated = true` if bytes at
    /// `since_seq` were already evicted by backpressure.
    #[must_use]
    pub fn read_since(&self, since_seq: u64) -> PtyReadChunk {
        if since_seq >= self.next_seq {
            return PtyReadChunk {
                bytes: Vec::new(),
                next_seq: self.next_seq,
                truncated: false,
            };
        }
        let truncated = since_seq < self.base_seq;
        let offset = if truncated {
            0
        } else {
            (since_seq - self.base_seq) as usize
        };
        let bytes: Vec<u8> = self.buf.iter().skip(offset).copied().collect();
        PtyReadChunk {
            bytes,
            next_seq: self.next_seq,
            truncated,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    #[cfg(test)]
    #[must_use]
    pub fn capacity_budget(&self) -> usize {
        self.max_bytes
    }
}

/// Typed fail-closed errors for gateway-owned PTY lifecycle operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyError {
    #[cfg_attr(unix, allow(dead_code))]
    Unsupported(String),
    NotFound(String),
    OwnerMismatch,
    StaleAttachment {
        expected: u64,
        actual: u64,
    },
    BudgetExceeded(String),
    InvalidParams(String),
    #[cfg_attr(not(unix), allow(dead_code))]
    Io(String),
}

impl fmt::Display for PtyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(msg) => write!(f, "pty_unsupported: {msg}"),
            Self::NotFound(id) => write!(f, "pty_not_found: {id}"),
            Self::OwnerMismatch => write!(f, "pty_owner_mismatch: caller does not own this PTY"),
            Self::StaleAttachment { expected, actual } => write!(
                f,
                "stale_attachment: expected generation {expected}, current generation {actual}"
            ),
            Self::BudgetExceeded(msg) => write!(f, "pty_budget_exceeded: {msg}"),
            Self::InvalidParams(msg) => write!(f, "pty_invalid_params: {msg}"),
            Self::Io(msg) => write!(f, "pty_io: {msg}"),
        }
    }
}

impl std::error::Error for PtyError {}
