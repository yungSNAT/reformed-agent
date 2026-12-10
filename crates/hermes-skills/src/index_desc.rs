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

/// Resolves `skills.index_desc_limit` from optional config, clamping to `[60, 1024]`.
#[must_use]
pub const fn effective_index_desc_limit(configured: Option<usize>) -> usize {
    match configured {
        Some(raw) => clamp_index_desc_limit(raw),
        None => DEFAULT_INDEX_DESC_LIMIT,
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
    builds: usize,
}

impl SkillIndexCache {
    /// Number of times the index has been built (for verifying cache reuse).
    #[must_use]
    pub const fn build_count(&self) -> usize {
        self.builds
    }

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
            self.builds += 1;
            self.cached = Some((key, built));
        }
        &self.cached.as_ref().expect("populated").1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_limit_truncates_utf8_and_invalidates_cache_on_limit_or_source_change() {
        assert_eq!(effective_index_desc_limit(None), 60);
        assert_eq!(effective_index_desc_limit(Some(0)), 60);
        assert_eq!(effective_index_desc_limit(Some(60)), 60);
        assert_eq!(effective_index_desc_limit(Some(200)), 200);
        assert_eq!(effective_index_desc_limit(Some(1024)), 1024);
        assert_eq!(effective_index_desc_limit(Some(9999)), 1024);

        let short = truncate_skill_description("  hello\n  world  ", 60);
        assert_eq!(short, "hello world");

        // Exact boundaries at 60 and 1024 chars are not truncated; +1 char truncates with "...".
        let exact_60 = "α".repeat(60);
        assert_eq!(truncate_skill_description(&exact_60, 60), exact_60);
        let over_60 = "α".repeat(61);
        let t60 = truncate_skill_description(&over_60, 60);
        assert_eq!(t60.chars().count(), 60);
        assert!(t60.ends_with("..."));

        let exact_1024 = "b".repeat(1024);
        assert_eq!(truncate_skill_description(&exact_1024, 1024), exact_1024);
        let over_1024 = "b".repeat(1025);
        let t1024 = truncate_skill_description(&over_1024, 2000);
        assert_eq!(t1024.chars().count(), 1024);
        assert!(t1024.ends_with("..."));

        let mut cache = SkillIndexCache::default();
        let src = [("alpha", over_60.as_str())];
        let first = cache.get_or_build("fp-1", 60, &src).to_vec();
        assert_eq!(cache.build_count(), 1);
        assert_eq!(first[0].1.chars().count(), 60);

        // Cache hit with identical fingerprint and equivalent clamped limit does NOT rebuild.
        assert_eq!(cache.get_or_build("fp-1", 10, &src), first.as_slice());
        assert_eq!(cache.build_count(), 1);

        // Changing index_desc_limit invalidates cached entry immediately.
        let wider_len = cache.get_or_build("fp-1", 80, &src)[0].1.chars().count();
        assert_eq!(wider_len, 61);
        assert_eq!(cache.build_count(), 2);

        // Changing source fingerprint invalidates cached entry immediately.
        let _ = cache.get_or_build("fp-2", 80, &src);
        assert_eq!(cache.build_count(), 3);
    }
}
