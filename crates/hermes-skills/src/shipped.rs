// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Which `SKILL.md` files this build ships. The hashes are compiled in, so
//! nothing in a user's profile, such as the sync manifest, can add one.

use sha2::{Digest, Sha256};

include!(concat!(env!("OUT_DIR"), "/shipped_skills.rs"));

/// Whether `raw`, a whole `SKILL.md`, is one this build ships, unchanged. Only
/// line ends may differ, as a Windows checkout can hold CRLF.
pub(crate) fn is_shipped(raw: &str) -> bool {
    let hash: [u8; 32] = Sha256::digest(raw.replace("\r\n", "\n")).into();
    SHIPPED.binary_search(&hash).is_ok()
}
