//! Unambiguous, type-tagged, length-prefixed canonical JSON hashing with strict byte budgets.

use std::collections::BTreeMap;

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Compute a collision-resistant SHA-256 fingerprint of a JSON parameter value within
/// `max_bytes` of hashed input. Uses explicit type tags and length/count framing so
/// structurally distinct values (e.g. `{"a":1,"b":2}` vs `{"a:1,b":2}`) cannot collide.
pub(super) fn canonical_params_hash(params: &Value, max_bytes: usize) -> [u8; 32] {
    let mut hasher = Sha256::new();
    let mut rem = max_bytes;
    hash_canonical_value(params, &mut hasher, &mut rem);
    hasher.finalize().into()
}

fn feed_bounded(hasher: &mut Sha256, bytes: &[u8], rem: &mut usize) {
    if *rem == 0 {
        return;
    }
    let take = bytes.len().min(*rem);
    hasher.update(&bytes[..take]);
    *rem -= take;
    if take < bytes.len() {
        hasher.update(b"\0<truncated>");
        hasher.update((bytes.len() as u64).to_le_bytes());
    }
}

fn feed_tagged_bytes(hasher: &mut Sha256, tag: u8, bytes: &[u8], rem: &mut usize) {
    if *rem == 0 {
        return;
    }
    hasher.update([tag]);
    hasher.update((bytes.len() as u64).to_le_bytes());
    feed_bounded(hasher, bytes, rem);
}

fn hash_canonical_value(value: &Value, hasher: &mut Sha256, rem: &mut usize) {
    if *rem == 0 {
        return;
    }
    match value {
        Value::Null => feed_bounded(hasher, b"N", rem),
        Value::Bool(b) => feed_bounded(hasher, if *b { b"B1" } else { b"B0" }, rem),
        Value::Number(n) => {
            let s = n.to_string();
            feed_tagged_bytes(hasher, b'D', s.as_bytes(), rem);
        }
        Value::String(s) => {
            feed_tagged_bytes(hasher, b'S', s.as_bytes(), rem);
        }
        Value::Array(arr) => {
            hasher.update(b"A");
            hasher.update((arr.len() as u64).to_le_bytes());
            for item in arr {
                if *rem == 0 {
                    break;
                }
                hash_canonical_value(item, hasher, rem);
            }
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            hasher.update(b"O");
            hasher.update((sorted.len() as u64).to_le_bytes());
            for (k, v) in sorted {
                if *rem == 0 {
                    break;
                }
                feed_tagged_bytes(hasher, b'K', k.as_bytes(), rem);
                hash_canonical_value(v, hasher, rem);
            }
        }
    }
}
