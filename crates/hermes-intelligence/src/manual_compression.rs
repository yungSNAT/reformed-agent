//! Manual compression options shared by the CLI, gateway and ACP.

#[derive(Debug, Default, PartialEq, Eq)]
pub struct CompressRequest {
    pub preview: bool,
    pub aggressive: bool,
    pub keep_last: Option<usize>,
    pub focus_topic: Option<String>,
}

pub fn parse_compress_args(raw: &str) -> CompressRequest {
    let mut request = CompressRequest::default();
    let mut words = Vec::new();
    for word in raw.split_whitespace() {
        let flag = word
            .strip_prefix("--")
            .or_else(|| word.strip_prefix('\u{2014}'));
        match flag.map(str::to_ascii_lowercase).as_deref() {
            Some("preview" | "dry-run" | "dryrun") => request.preview = true,
            Some("aggressive") => request.aggressive = true,
            _ => words.push(word),
        }
    }
    let Some(first) = words.first() else {
        return request;
    };
    let head = first.to_ascii_lowercase();
    let count = match head.as_str() {
        "here" | "--keep" | "-k" => words.get(1).copied(),
        "up" if words.get(1).is_some_and(|w| w.eq_ignore_ascii_case("to"))
            && words.get(2).is_some_and(|w| w.eq_ignore_ascii_case("here")) =>
        {
            words.get(3).copied()
        }
        _ if head.starts_with("--keep=") => head.strip_prefix("--keep="),
        _ => {
            request.focus_topic = Some(words.join(" "));
            return request;
        }
    };
    request.keep_last = Some(match count.unwrap_or_default().parse::<i64>() {
        Ok(value) => value.clamp(1, 100) as usize,
        Err(err) => match err.kind() {
            std::num::IntErrorKind::PosOverflow => 100,
            std::num::IntErrorKind::NegOverflow => 1,
            _ => 2,
        },
    });
    request
}

impl CompressRequest {
    /// Keep whole exchanges. If every turn fits in the requested tail, leave it intact.
    pub fn tail_start(
        &self,
        users: impl DoubleEndedIterator<Item = bool> + ExactSizeIterator,
    ) -> Option<usize> {
        let count = self.keep_last?;
        let mut starts = users
            .enumerate()
            .rev()
            .filter_map(|(i, user)| user.then_some(i));
        let start = starts.nth(count.saturating_sub(1)).unwrap_or(0);
        // Do not replace the preamble if all user exchanges fit.
        Some(if starts.next().is_some() { start } else { 0 })
    }

    /// Call before any session or configuration write. Never echo the transcript.
    pub fn read_only_reply(&self, removed: usize, total: usize) -> Option<String> {
        let warning = if self.aggressive {
            "--aggressive is not supported. "
        } else {
            ""
        };
        if !self.preview {
            return self
                .aggressive
                .then(|| format!("{warning}No changes made."));
        }
        let mut reply = format!(
            "{warning}Preview. No changes made. Would compress {removed} of {total} messages."
        );
        if let Some(count) = self.keep_last {
            let unit = if count == 1 { "exchange" } else { "exchanges" };
            reply.push_str(&format!(" Keep the last {count} {unit} intact."));
        }
        Some(reply)
    }
}
