// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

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
/// The closing form of each of [`OPENING_TAGS`], in the same order.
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

/// Start of each tag in `lower`, and its index in `tags`. The index is `None` when the text
/// stops part way through what may be a tag.
fn find_tags<'a>(
    lower: &'a str,
    tags: &'static [&'static str],
) -> impl Iterator<Item = (usize, Option<usize>)> + 'a {
    lower.match_indices('<').filter_map(move |(start, _)| {
        let rest = &lower[start..];
        tags.iter().enumerate().find_map(|(index, &tag)| {
            if rest.starts_with(tag) {
                Some((start, Some(index)))
            } else {
                tag.starts_with(rest).then_some((start, None))
            }
        })
    })
}

/// Whether `text` starts with `prefix` once all whitespace is removed from both.
fn starts_with_ignoring_whitespace(text: &str, prefix: &str) -> bool {
    let mut text = text.chars().filter(|c| !c.is_whitespace());
    prefix
        .chars()
        .filter(|c| !c.is_whitespace())
        .all(|c| text.next() == Some(c))
}

/// Splits one reply, whole or streamed, into visible and hidden text.
///
/// Only blocks before the first visible text are hidden. A later tag may belong to the answer,
/// such as a code sample or a file written by a tool call in the text.
#[derive(Default)]
pub(super) struct ThinkScrubber {
    /// Index in `OPENING_TAGS` of the tag that opened the current block, which only its own
    /// closing form ends, as reasoning may quote another tag pair.
    open: Option<usize>,
    /// The current block as it arrived, from its opening tag.
    block: String,
    /// A block has been hidden, so blank text before the answer is dropped.
    hid: bool,
    /// The answer is the rest of a cut reply, so only blank lines are dropped: the spaces that
    /// start its first line belong to the join.
    joins: bool,
    /// Text that may be the start of a tag.
    held: String,
    /// Blank text waiting for the first visible text.
    lead: String,
    /// Non-blank visible text has been returned.
    shown: bool,
    /// All the hidden text that has been returned.
    hidden_text: String,
    /// The server sends its own reasoning field, so hidden text is not repeated.
    native: bool,
    /// All the text of the server's own reasoning field.
    native_text: String,
}

impl ThinkScrubber {
    /// `joins`: the reply is the rest of a cut one.
    pub(super) fn new(joins: bool) -> Self {
        Self {
            joins,
            ..Self::default()
        }
    }

    /// Returns the visible and the hidden text that `delta` completes.
    ///
    /// Only the closing tag of the same name ends a block. Upstream's stream accepts any
    /// closing tag, but reasoning can quote other tags.
    fn feed(&mut self, delta: &str) -> (String, String) {
        let work = std::mem::take(&mut self.held) + delta;
        // ASCII lowering keeps every byte offset, so offsets also fit `work`.
        let lower = work.to_ascii_lowercase();
        let (mut visible, mut hidden) = (String::new(), String::new());
        let mut at = 0;
        loop {
            let tags = self
                .open
                .map_or(OPENING_TAGS, |tag| &CLOSING_TAGS[tag..=tag]);
            let found = match self.open {
                Some(_) => find_tags(&lower[at..], tags).next(),
                None if self.shown => None,
                None => find_tags(&lower[at..], tags)
                    .next()
                    .filter(|(start, _)| work[at..at + start].trim().is_empty()),
            };
            let start = found.map_or(work.len(), |(start, _)| at + start);
            let text = &work[at..start];
            if self.open.is_some() {
                self.block.push_str(text);
                hidden.push_str(self.hide(text));
            } else {
                visible.push_str(&self.show(text));
            }
            let Some((_, Some(tag))) = found else {
                self.held = work[start..].to_string();
                return (visible, hidden);
            };
            at = start + tags[tag].len();
            self.block.clear();
            self.open = if self.open.is_some() {
                None
            } else {
                self.block.push_str(&work[start..at]);
                Some(tag)
            };
            self.hid = true;
        }
    }

    /// Returns the text still held once the reply has ended.
    ///
    /// A block that never closed is an answer that starts with a tag name if the server sent
    /// different reasoning in its own field, so it is returned with its opening tag. One that
    /// holds a tool call stays hidden, because a call in visible text runs.
    fn flush(&mut self) -> String {
        let held = std::mem::take(&mut self.held);
        if let Some(tag) = self.open {
            let block = std::mem::take(&mut self.block);
            let body = block.get(OPENING_TAGS[tag].len()..).unwrap_or_default();
            // A reply cut short repeats only the start of the server's reasoning, which may be
            // spread over this block and earlier ones.
            if body.trim().is_empty()
                || self.native_text.trim().is_empty()
                || starts_with_ignoring_whitespace(&self.native_text, &self.hidden_text)
            {
                return String::new();
            }
            let text = block + &held;
            if hermes_core::parse_tool_calls(&text).is_ok_and(|calls| !calls.is_empty()) {
                return String::new();
            }
            return text;
        }
        let mut rest = self.show(&held);
        let lead = std::mem::take(&mut self.lead);
        if !self.hid {
            rest.push_str(&lead);
        }
        rest
    }

    fn show(&mut self, text: &str) -> String {
        if self.shown {
            return text.to_string();
        }
        self.lead.push_str(text);
        if text.trim().is_empty() {
            return String::new();
        }
        self.shown = true;
        let text = std::mem::take(&mut self.lead);
        if !self.hid {
            return text;
        }
        let answer = text.trim_start();
        if !self.joins {
            return answer.to_string();
        }
        let blank = &text[..text.len() - answer.len()];
        // A line break the cut lost looks the same as one that ends the block, so it goes too.
        let start = blank.rfind(['\r', '\n']).map_or(0, |at| at + 1);
        text[start..].to_string()
    }

    fn hide<'a>(&mut self, text: &'a str) -> &'a str {
        let text = if self.hidden_text.is_empty() {
            text.trim_start()
        } else {
            text
        };
        self.hidden_text.push_str(text);
        text
    }

    /// Moves reasoning in a streamed chunk from its content to `extra.thinking`.
    pub(super) fn scrub(&mut self, mut chunk: StreamChunk) -> StreamChunk {
        if let Some(delta) = chunk.delta.as_mut() {
            let native = delta
                .extra
                .as_ref()
                .and_then(|extra| extra.get("thinking")?.as_str());
            if let Some(text) = native {
                // The first source to send reasoning wins, as the other repeats it.
                self.native |= self.hidden_text.is_empty();
                if self.native {
                    self.native_text.push_str(text);
                }
            }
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

/// Splits a whole reply into its visible text and its hidden reasoning. `native` is the text
/// of the server's own reasoning field, if any. `joins` is as in [`ThinkScrubber`].
pub(super) fn split_reasoning(content: &str, native: &str, joins: bool) -> (String, String) {
    let mut scrubber = ThinkScrubber {
        native_text: native.to_string(),
        joins,
        ..Default::default()
    };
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

fn content_parts(content: &Value) -> Option<Vec<Value>> {
    match content {
        Value::String(text) => Some(vec![json!({ "type": "text", "text": text })]),
        Value::Array(parts) => Some(parts.clone()),
        _ => None,
    }
}

/// Joins the user messages on both sides of a removed reply, as upstream does, so that roles
/// still alternate.
fn merge_user_messages(messages: &mut Vec<Value>, index: usize) {
    let user_content = |at: usize| {
        let message = messages.get(at).filter(|m| m["role"] == "user")?;
        message.get("content")
    };
    let Some(before) = index.checked_sub(1) else {
        return;
    };
    let (Some(first), Some(second)) = (user_content(before), user_content(index)) else {
        return;
    };
    let joined: Value = if let (Some(first), Some(second)) = (first.as_str(), second.as_str()) {
        format!("{first}\n\n{second}").into()
    } else if let (Some(first), Some(second)) = (content_parts(first), content_parts(second)) {
        Value::Array([first, second].concat())
    } else {
        return;
    };
    messages[before]["content"] = joined;
    messages.remove(index);
}

/// Removes replies that hold only reasoning from an outgoing request, as upstream does for
/// every server. Some refuse a request that ends with an assistant message. Also removes the
/// reasoning field, and any blank reply, for servers that refuse the field.
pub(super) fn drop_refused_reasoning(base_url: &str, messages: &mut Vec<Value>) {
    let strict = rejects_reasoning(base_url);
    // From the end, so a removal does not move the messages still to be checked.
    for index in (0..messages.len()).rev() {
        let message = &messages[index];
        let has_reasoning = message
            .get("reasoning_content")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty());
        if is_blank_assistant(message) && (strict || has_reasoning) {
            messages.remove(index);
            merge_user_messages(messages, index);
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

    fn assert_chunks(native: &str, chunks: &[&str], expected: &(String, String)) {
        let mut scrubber = ThinkScrubber {
            native_text: native.to_string(),
            ..Default::default()
        };
        let (mut visible, mut hidden) = (String::new(), String::new());
        for chunk in chunks {
            let (shown, thought) = scrubber.feed(chunk);
            visible.push_str(&shown);
            hidden.push_str(&thought);
        }
        visible.push_str(&scrubber.flush());
        assert_eq!(scrubber.flush(), "", "a second flush of {chunks:?}");
        assert_eq!(&(visible, hidden), expected, "{chunks:?}");
    }

    /// Checks `text` whole, cut in 2 at every character boundary and one character at a time.
    fn assert_split_beside(native: &str, text: &str, visible: &str, hidden: &str) {
        let expected = (visible.to_string(), hidden.to_string());
        assert_eq!(split_reasoning(text, native, false), expected, "{text:?}");
        let cuts: Vec<_> = (0..=text.len())
            .filter(|&at| text.is_char_boundary(at))
            .collect();
        for &at in &cuts {
            assert_chunks(native, &[&text[..at], &text[at..]], &expected);
        }
        let characters: Vec<_> = cuts.windows(2).map(|cut| &text[cut[0]..cut[1]]).collect();
        assert_chunks(native, &characters, &expected);
    }

    fn assert_split(text: &str, visible: &str, hidden: &str) {
        assert_split_beside("", text, visible, hidden);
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
    fn only_the_tag_that_opened_a_block_closes_it() {
        assert_split(
            "<think>a <thinking>b</thinking> c</think>Done",
            "Done",
            "a <thinking>b</thinking> c",
        );
        assert_split(
            "<thinking>a</think> b</thinking>Done",
            "Done",
            "a</think> b",
        );
    }

    #[test]
    fn an_unclosed_block_is_the_answer_when_the_server_sent_other_reasoning() {
        let answer = "<Thinking> opens a block </thin";
        assert_split_beside("plan", answer, answer, "opens a block ");
        assert_split_beside(
            "plan",
            "<think>plan</think>\n<thought> is a tag",
            "<thought> is a tag",
            "plan is a tag",
        );
        // Reasoning often drafts the answer, so a match after its start is not a repeat.
        let drafted = "<think> opens a block";
        assert_split_beside("It opens a block", drafted, drafted, "opens a block");
        assert_split_beside(
            "plan A plan B",
            "<think>plan A</think><think>plan B",
            "",
            "plan Aplan B",
        );
        // Guards: text that repeats the server's reasoning stays hidden, as does a closed block.
        assert_split_beside(" plan first\n", "<think>\nplan</thi", "", "plan");
        assert_split_beside("plan", "<think>other</think>Done", "Done", "other");
        assert_split_beside("plan", "<think>other</think><think>\n", "", "other\n");
        let call = r#"try <tool_call name="echo"><argument name="text">a</argument></tool_call>"#;
        assert_split_beside("plan", &format!("<think>{call}"), "", call);
    }

    #[test]
    fn blank_text_around_a_hidden_block_is_not_shown() {
        assert_split("\n<think>plan</think>\n\n", "", "plan");
        assert_split("<think>\n\n</think>\n\nDone", "Done", "");
    }

    #[test]
    fn the_rest_of_a_cut_reply_keeps_the_spaces_that_start_it() {
        for (text, visible) in [
            ("<think>plan</think> under", " under"),
            ("\n<think>plan</think>\r\n \n    return x", "    return x"),
            ("<think>plan</think>\n\nunder", "under"),
            ("<think>plan</think>ted", "ted"),
            ("\n under", "\n under"),
        ] {
            assert_eq!(split_reasoning(text, "", true).0, visible, "{text:?}");
        }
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
    fn user_messages_with_parts_are_joined_around_a_removed_reply() {
        let text = |text: &str| json!({ "type": "text", "text": text });
        let image = json!({ "type": "image_url", "image_url": { "url": "data:," } });
        let mut messages = vec![
            json!({ "role": "user", "content": "first" }),
            json!({ "role": "assistant", "content": "", "reasoning_content": "plan" }),
            json!({ "role": "user", "content": [text("second"), image] }),
        ];
        drop_refused_reasoning("http://127.0.0.1:8080/v1", &mut messages);
        assert_eq!(
            messages,
            [json!({ "role": "user", "content": [text("first"), text("second"), image] })]
        );
    }

    #[test]
    fn a_user_message_with_no_content_is_not_joined() {
        let mut messages = vec![
            json!({ "role": "user", "content": null }),
            json!({ "role": "assistant", "content": "", "reasoning_content": "plan" }),
            json!({ "role": "user", "content": "second" }),
        ];
        drop_refused_reasoning("http://127.0.0.1:8080/v1", &mut messages);
        assert_eq!(
            messages,
            [
                json!({ "role": "user", "content": null }),
                json!({ "role": "user", "content": "second" }),
            ]
        );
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
