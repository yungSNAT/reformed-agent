//! Moves reasoning that a model writes inside its reply, as `<think>...</think>`,
//! out of the visible text and into the reasoning channel.

use hermes_core::{StreamChunk, StreamDelta};
use serde_json::{json, Value};

/// Upstream's tag names, in lower case because the text is lowered before matching.
const OPENING_TAGS: &[&str] = &[
    "<think>",
    "<thinking>",
    "<reasoning>",
    "<thought>",
    "<reasoning_scratchpad>",
    "<思考>",
    "<反思>",
    "<推理>",
    "<推敲>",
    "<mm:think>",
];
const CLOSING_TAGS: &[&str] = &[
    "</think>",
    "</thinking>",
    "</reasoning>",
    "</thought>",
    "</reasoning_scratchpad>",
    "</思考>",
    "</反思>",
    "</推理>",
    "</推敲>",
    "</mm:think>",
];

/// Services whose message schema has no `reasoning_content` field.
const NO_REASONING_HOSTS: [&str; 5] = [
    "mistral.ai",
    "groq.com",
    "cerebras.ai",
    "sambanova.ai",
    "hunyuan.cloud.tencent.com",
];

/// Start and end of each tag in `lower`. The end is `None` when the text stops
/// part way through what may be a tag.
fn find_tags<'a>(
    lower: &'a str,
    tags: &'static [&'static str],
) -> impl Iterator<Item = (usize, Option<usize>)> + 'a {
    lower.match_indices('<').filter_map(move |(start, _)| {
        let rest = &lower[start..];
        tags.iter().find_map(|&tag| {
            if rest.starts_with(tag) {
                Some((start, Some(start + tag.len())))
            } else {
                tag.starts_with(rest).then_some((start, None))
            }
        })
    })
}

/// Splits one reply, whole or streamed, into visible and hidden text.
///
/// Only blocks before the first visible text are hidden. A later tag may belong to the answer,
/// such as a code sample or a file written by a tool call in the text.
#[derive(Default)]
pub(super) struct ThinkScrubber {
    in_block: bool,
    /// A block has been hidden, so blank text before the answer is dropped.
    hid: bool,
    /// Text that may be the start of a tag.
    held: String,
    /// Blank text waiting for the first visible text.
    lead: String,
    /// Non-blank visible text has been returned.
    shown: bool,
    /// Non-blank hidden text has been returned.
    thought: bool,
    /// The server sends its own reasoning field, so hidden text is not repeated.
    native: bool,
}

impl ThinkScrubber {
    /// Returns the visible and the hidden text that `delta` completes.
    fn feed(&mut self, delta: &str) -> (String, String) {
        let work = std::mem::take(&mut self.held) + delta;
        // ASCII lowering keeps every byte offset, so offsets also fit `work`.
        let lower = work.to_ascii_lowercase();
        let (mut visible, mut hidden) = (String::new(), String::new());
        let mut at = 0;
        loop {
            let found = if self.in_block {
                find_tags(&lower[at..], CLOSING_TAGS).next()
            } else if self.shown {
                None
            } else {
                find_tags(&lower[at..], OPENING_TAGS)
                    .next()
                    .filter(|(start, _)| work[at..at + start].trim().is_empty())
            };
            let start = found.map_or(work.len(), |(start, _)| at + start);
            let text = &work[at..start];
            if self.in_block {
                hidden.push_str(self.hide(text));
            } else {
                visible.push_str(&self.show(text));
            }
            let Some((_, Some(end))) = found else {
                self.held = work[start..].to_string();
                return (visible, hidden);
            };
            self.in_block = !self.in_block;
            self.hid = true;
            at += end;
        }
    }

    /// Returns the text still held once the reply has ended.
    fn flush(&mut self) -> String {
        let held = std::mem::take(&mut self.held);
        if self.in_block {
            return String::new();
        }
        let mut rest = self.show(&held);
        let lead = std::mem::take(&mut self.lead);
        if !self.hid {
            rest.push_str(&lead);
        }
        rest
    }

    fn show(&mut self, text: &str) -> String {
        let mut text = std::mem::take(&mut self.lead) + text;
        if !self.shown {
            if text.trim().is_empty() {
                self.lead = text;
                return String::new();
            }
            if self.hid {
                text = text.trim_start().to_string();
            }
            self.shown = true;
        }
        text
    }

    fn hide<'a>(&mut self, text: &'a str) -> &'a str {
        let text = if self.thought {
            text
        } else {
            text.trim_start()
        };
        self.thought |= !text.is_empty();
        text
    }

    /// Moves reasoning in a streamed chunk from its content to `extra.thinking`.
    pub(super) fn scrub(&mut self, mut chunk: StreamChunk) -> StreamChunk {
        if let Some(delta) = chunk.delta.as_mut() {
            let native = delta
                .extra
                .as_ref()
                .is_some_and(|extra| extra.get("thinking").is_some());
            // The first source to send reasoning wins, as the other repeats it.
            self.native |= native && !self.thought;
            let (visible, hidden) = self.feed(delta.content.as_deref().unwrap_or_default());
            delta.content = (!visible.is_empty()).then_some(visible);
            if !self.native {
                delta.extra = (!hidden.is_empty()).then(|| json!({ "thinking": hidden }));
            }
        }
        // Some servers send an empty reason on every chunk before the last.
        if chunk
            .finish_reason
            .as_deref()
            .is_some_and(|r| !r.is_empty())
        {
            let tail = self.flush();
            if !tail.is_empty() {
                let delta = chunk.delta.get_or_insert(StreamDelta {
                    content: None,
                    tool_calls: None,
                    extra: None,
                });
                delta.content.get_or_insert_default().push_str(&tail);
            }
        }
        chunk
    }

    /// The held text as a chunk, for a stream that ends without a finish reason.
    pub(super) fn tail_chunk(&mut self) -> Option<StreamChunk> {
        let tail = self.flush();
        (!tail.is_empty()).then_some(StreamChunk {
            delta: Some(StreamDelta {
                content: Some(tail),
                tool_calls: None,
                extra: None,
            }),
            finish_reason: None,
            usage: None,
        })
    }
}

/// Splits a whole reply into its visible text and its hidden reasoning.
pub(super) fn split_reasoning(content: &str) -> (String, String) {
    let mut scrubber = ThinkScrubber::default();
    let (mut visible, hidden) = scrubber.feed(content);
    visible.push_str(&scrubber.flush());
    (visible, hidden)
}

fn rejects_reasoning(base_url: &str) -> bool {
    let Ok(url) = url::Url::parse(base_url.trim()) else {
        return false;
    };
    url.host_str().is_some_and(|host| {
        NO_REASONING_HOSTS.iter().any(|&domain| {
            host.strip_suffix(domain)
                .is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
        })
    })
}

fn is_blank_assistant(message: &Value) -> bool {
    let blank_content = match message.get("content") {
        None | Some(Value::Null) => true,
        Some(content) => content.as_str().is_some_and(|text| text.trim().is_empty()),
    };
    let has_calls = message
        .get("tool_calls")
        .and_then(Value::as_array)
        .is_some_and(|calls| !calls.is_empty());
    message["role"] == "assistant" && blank_content && !has_calls
}

/// Joins the user messages on both sides of a removed reply, as upstream does, so that roles
/// still alternate.
fn merge_user_texts(messages: &mut Vec<Value>, index: usize) {
    let user_text = |at: usize| {
        let message = messages.get(at).filter(|m| m["role"] == "user")?;
        message["content"].as_str()
    };
    let Some(before) = index.checked_sub(1) else {
        return;
    };
    if let (Some(first), Some(second)) = (user_text(before), user_text(index)) {
        messages[before]["content"] = format!("{first}\n\n{second}").into();
        messages.remove(index);
    }
}

/// Removes replies that hold only reasoning from an outgoing request where the
/// server would refuse them. Some servers refuse a request that ends with 2
/// assistant messages, and others refuse the reasoning field itself.
pub(super) fn drop_refused_reasoning(base_url: &str, messages: &mut Value) {
    let Some(messages) = messages.as_array_mut() else {
        return;
    };
    let strict = rejects_reasoning(base_url);
    let mut index = 0;
    while index < messages.len() {
        let message = &messages[index];
        let has_reasoning = message
            .get("reasoning_content")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty());
        let is_assistant = |at: usize| messages.get(at).is_some_and(|m| m["role"] == "assistant");
        let beside_assistant = is_assistant(index + 1) || (index > 0 && is_assistant(index - 1));
        if is_blank_assistant(message) && (strict || (has_reasoning && beside_assistant)) {
            messages.remove(index);
            merge_user_texts(messages, index);
        } else {
            index += 1;
        }
    }
    if strict {
        for message in messages.iter_mut().filter_map(Value::as_object_mut) {
            message.remove("reasoning_content");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `text` whole and one character at a time, and checks that both agree.
    fn split(text: &str) -> (String, String) {
        let whole = split_reasoning(text);
        let mut scrubber = ThinkScrubber::default();
        let (mut visible, mut hidden) = (String::new(), String::new());
        for character in text.chars() {
            let (shown, thought) = scrubber.feed(character.encode_utf8(&mut [0; 4]));
            visible.push_str(&shown);
            hidden.push_str(&thought);
        }
        visible.push_str(&scrubber.flush());
        assert_eq!(scrubber.flush(), "", "a second flush of {text:?}");
        assert_eq!((visible, hidden), whole, "chunking changed {text:?}");
        whole
    }

    fn assert_split(text: &str, visible: &str, hidden: &str) {
        assert_eq!(
            split(text),
            (visible.to_string(), hidden.to_string()),
            "{text:?}"
        );
    }

    #[test]
    fn every_tag_name_is_hidden_in_any_case_and_chunking() {
        assert_eq!(OPENING_TAGS.len(), CLOSING_TAGS.len());
        for (open, close) in OPENING_TAGS.iter().zip(CLOSING_TAGS) {
            assert_split(
                &format!("{open}计划 a < b{close}\n\n完成"),
                "完成",
                "计划 a < b",
            );
            let upper = format!("{open}plan{close}Done").to_ascii_uppercase();
            assert_split(&upper, "DONE", "PLAN");
        }
        assert_split("<ThInK>plan</tHiNk>Done", "Done", "plan");
    }

    #[test]
    fn unclosed_and_repeated_blocks_are_hidden() {
        assert_split("<think>plan\n<tool_call>", "", "plan\n<tool_call>");
        assert_split("<think>a</think>\n<think>b</think>Done", "Done", "ab");
    }

    #[test]
    fn blank_text_around_a_hidden_block_is_not_shown() {
        assert_split("\n<think>plan</think>\n\n", "", "plan");
        assert_split("<think>\n\n</think>\n\nDone", "Done", "");
    }

    #[test]
    fn text_that_is_not_reasoning_is_unchanged() {
        for text in [
            "",
            " \n\n\u{3000}",
            "\n  indented\n",
            "Write <think>x</think> here",
            "```xml\n<think>x</think>\n```\nDone",
            "Sample:\n<think>\nnever closed",
            "<tool_call name=\"write_file\">\n<argument name=\"content\">\n<think>x</think>\ny</argument>\n</tool_call>",
            "reasoning</think>answer",
            "</think>",
            "a < b",
            "<",
            "\n<thin",
            "Done\n</thi",
            "<思",
            "<b>思考</b> <推",
            "思考：完成。\n第二行",
            "<think >x</think>",
            // The Kelvin sign lowers to `k` in Unicode, but not in ASCII.
            "<thin\u{212a}>x",
        ] {
            assert_split(text, text, "");
        }
    }

    #[test]
    fn a_server_reasoning_field_is_never_repeated() {
        let chunk = |content: Option<&str>, thinking: Option<&str>| StreamChunk {
            delta: Some(StreamDelta {
                content: content.map(str::to_string),
                tool_calls: None,
                extra: thinking.map(|text| json!({ "thinking": text })),
            }),
            finish_reason: None,
            usage: None,
        };
        for chunks in [
            [
                chunk(None, Some("plan")),
                chunk(Some("<think>plan</think>"), None),
            ],
            [
                chunk(Some("<think>plan</think>"), None),
                chunk(None, Some("plan")),
            ],
        ] {
            let mut scrubber = ThinkScrubber::default();
            let thinking: Vec<_> = chunks
                .into_iter()
                .filter_map(|chunk| scrubber.scrub(chunk).delta?.extra)
                .collect();
            assert_eq!(thinking, [json!({ "thinking": "plan" })]);
        }
    }
}
