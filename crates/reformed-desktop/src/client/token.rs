//! The gateway's session token: held in a zeroising buffer, never printed.

use std::fmt;
use std::net::SocketAddr;

use zeroize::Zeroizing;

use super::Error;

/// Longest token accepted; the gateway's own are 64 characters.
const MAX_LEN: usize = 4096;

/// A gateway session token. It has no `Display` and no `Clone`, and its `Debug` shows no
/// value. The buffer is zeroised on drop; the copies the WebSocket library makes of the
/// request are not the app's to clear.
pub struct Token(Zeroizing<String>);

impl Token {
    /// Takes `value`, which must be 1 to 4096 characters of `A-Z a-z 0-9 . _ ~ -`, so that it
    /// can go into a URL as it is. The error never contains the value.
    pub fn new(value: String) -> Result<Token, Error> {
        let value = Zeroizing::new(value);
        let allowed = |c: char| c.is_ascii_alphanumeric() || "._~-".contains(c);
        if value.is_empty() || value.len() > MAX_LEN || !value.chars().all(allowed) {
            return Err(Error::BadToken);
        }
        Ok(Token(value))
    }

    /// The WebSocket URL for `addr`, in a buffer that is zeroised on drop.
    pub(super) fn url(&self, addr: SocketAddr) -> Zeroizing<String> {
        Zeroizing::new(format!("ws://{addr}/api/ws?token={}", self.0.as_str()))
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}
