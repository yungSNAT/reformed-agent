//! Bounded `skills.index_desc_limit` formatting and cache invalidation (`V1-2`).

/// Default maximum characters retained per skill description in the index.
pub const DEFAULT_INDEX_DESC_LIMIT: usize = 60;
/// Lower bound for `skills.index_desc_limit`.
pub const MIN_INDEX_DESC_LIMIT: usize = 60;
/// Upper bound for `skills.index_desc_limit`.
pub const MAX_INDEX_DESC_LIMIT: usize = 1024;

/// Clamps `skills.index_desc_limit` to `[MIN_INDEX_DESC_LIMIT, MAX_INDEX_DESC_LIMIT]`.
#[must_use]
pub const fn clamp_index_desc_limit(raw: usize) -> usize {
    if raw < MIN_INDEX_DESC_LIMIT {
        MIN_INDEX_DESC_LIMIT
    } else if raw > MAX_INDEX_DESC_LIMIT {
        MAX_INDEX_DESC_LIMIT
    } else {
        raw
    }
}

/// Normalizes whitespace and truncates `description` to at most `clamp_index_desc_limit(limit)`
/// Unicode scalar values, appending `"..."` when truncated.
#[must_use]
pub fn truncate_skill_description(description: &str, limit: usize) -> String {
    let max_chars = clamp_index_desc_limit(limit);
    let normalized: String = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = normalized.chars().count();
    if count <= max_chars {
        return normalized;
    }
    let keep = max_chars.saturating_sub(3);
    let mut out: String = normalized.chars().take(keep).collect();
    out.push_str("...");
    out
}

/// Cache key binding a rendered skills index to both its source fingerprint and `desc_limit`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SkillIndexCacheKey {
    pub desc_limit: usize,
    pub source_fingerprint: String,
}

/// In-memory skills index cache that automatically invalidates whenever
/// `skills.index_desc_limit` or the source fingerprint changes.
#[derive(Debug, Default)]
pub struct SkillIndexCache {
    cached: Option<(SkillIndexCacheKey, Vec<(String, String)>)>,
}

impl SkillIndexCache {
    /// Returns cached `(name, truncated_description)` entries if both `source_fingerprint`
    /// and the clamped `desc_limit` match; otherwise rebuilds and caches the index.
    pub fn get_or_build(
        &mut self,
        source_fingerprint: &str,
        raw_desc_limit: usize,
        entries: &[(&str, &str)],
    ) -> &[(String, String)] {
        let key = SkillIndexCacheKey {
            desc_limit: clamp_index_desc_limit(raw_desc_limit),
            source_fingerprint: source_fingerprint.to_string(),
        };
        let hit = self.cached.as_ref().is_some_and(|(k, _)| *k == key);
        if !hit {
            let built: Vec<(String, String)> = entries
                .iter()
                .map(|(name, desc)| {
                    (
                        (*name).to_string(),
                        truncate_skill_description(desc, key.desc_limit),
                    )
                })
                .collect();
            self.cached = Some((key, built));
        }
        &self.cached.as_ref().expect("populated").1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_limit_truncates_utf8_and_invalidates_cache_on_limit_change() {
        assert_eq!(clamp_index_desc_limit(0), 60);
        assert_eq!(clamp_index_desc_limit(60), 60);
        assert_eq!(clamp_index_desc_limit(200), 200);
        assert_eq!(clamp_index_desc_limit(9999), 1024);

        let short = truncate_skill_description("  hello\n  world  ", 60);
        assert_eq!(short, "hello world");

        let long_desc = "α".repeat(90);
        let trunc = truncate_skill_description(&long_desc, 60);
        assert_eq!(trunc.chars().count(), 60);
        assert!(trunc.ends_with("..."));

        let mut cache = SkillIndexCache::default();
        let src = [("alpha", long_desc.as_str())];
        let first = cache.get_or_build("fp-1", 60, &src).to_vec();
        assert_eq!(first[0].1.chars().count(), 60);
        // Cache hit with identical fingerprint and clamped limit.
        assert_eq!(cache.get_or_build("fp-1", 10, &src), first.as_slice());
        // Changing index_desc_limit invalidates cached entry immediately.
        let wider = cache.get_or_build("fp-1", 80, &src);
        assert_eq!(wider[0].1.chars().count(), 80);
    }
}
