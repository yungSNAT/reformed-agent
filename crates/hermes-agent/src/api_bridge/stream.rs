//! Assemble Responses events once for both incremental and collected replies.
//! Argument fragments are provisional until the server finishes the response.
use super::{AgentError, CodexProvider, LlmResponse, SseEvents, Value};
use serde_json::json;
use std::collections::{HashMap, HashSet};

pub(super) enum Update {
    Text(String),
    Finished(Box<LlmResponse>),
}

struct Call {
    index: Option<u64>,
    item: Value,
    aliases: HashSet<String>,
    confirmed: bool,
}

impl Call {
    fn remember(&mut self, id: &Value) {
        if let Some(id) = identifier(id) {
            if self.item["id"] != id && !self.aliases.contains(id) {
                self.aliases.insert(id.to_owned());
            }
        }
    }
}

fn identifier(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

pub(super) struct ResponseStream {
    events: SseEvents,
    calls: Vec<Call>,
    delivered: HashMap<(u64, u64, bool), String>,
    message_indices: HashMap<String, u64>,
    next_index: u64,
    saw_arguments: bool,
}

impl ResponseStream {
    pub(super) fn new(events: SseEvents) -> Self {
        Self {
            events,
            calls: Vec::new(),
            delivered: HashMap::new(),
            message_indices: HashMap::new(),
            next_index: 0,
            saw_arguments: false,
        }
    }

    fn position(&self, id: &Value, index: Option<u64>) -> Option<usize> {
        identifier(id)
            .and_then(|id| {
                self.calls
                    .iter()
                    .position(|c| c.item["id"] == id || c.aliases.contains(id))
            })
            .or_else(|| index.and_then(|i| self.calls.iter().position(|c| c.index == Some(i))))
    }

    fn arguments(&mut self, event: &Value, done: bool) {
        self.saw_arguments = true;
        let index = event["output_index"].as_u64();
        let call_id = identifier(&event["call_id"]);
        let pos = call_id
            .and_then(|id| self.calls.iter().position(|c| c.item["call_id"] == id))
            .or_else(|| {
                self.position(&event["item_id"], index).filter(|&i| {
                    call_id.is_none() || identifier(&self.calls[i].item["call_id"]).is_none()
                })
            });
        let call = match pos {
            Some(i) => &mut self.calls[i],
            // Some compatible backends put the whole declaration on the first delta.
            None if call_id.is_some() && identifier(&event["name"]).is_some() => {
                self.calls.push(Call {
                    index,
                    aliases: HashSet::new(),
                    item: json!({"type":"function_call", "id":event["item_id"],
                        "call_id":event["call_id"], "name":event["name"], "arguments":""}),
                    confirmed: false,
                });
                self.calls.last_mut().unwrap()
            }
            None => return,
        };
        if call.confirmed {
            return;
        }
        call.remember(&event["item_id"]);
        if let Some(id) = call_id {
            call.item["call_id"] = Value::String(id.to_owned());
        }
        if done {
            if let Some(args) = event["arguments"].as_str() {
                call.item["arguments"] = Value::String(args.to_owned());
            }
        } else if let Some(delta) = event["delta"].as_str() {
            if let Value::String(args) = &mut call.item["arguments"] {
                args.push_str(delta);
            } else {
                call.item["arguments"] = Value::String(delta.to_owned());
            }
        }
    }

    fn record(&mut self, mut item: Value, index: Option<u64>, confirmed: bool) {
        let id = identifier(&item["call_id"]);
        // A stable call ID wins over an item ID or position. A provider may
        // rotate item IDs and announce several aliases for a single call.
        let by_id = id.and_then(|id| self.calls.iter().position(|c| c.item["call_id"] == id));
        let pos = by_id.or_else(|| {
            self.position(&item["id"], index)
                .filter(|&i| id.is_none() || identifier(&self.calls[i].item["call_id"]).is_none())
        });
        if let Some(i) = pos {
            let call = &mut self.calls[i];
            if !confirmed {
                call.remember(&item["id"]);
                if let Some(id) = id {
                    call.item["call_id"] = Value::String(id.to_owned());
                }
                return;
            }
            if id.is_none() {
                item["call_id"] = call.item["call_id"].take();
            }
            // A sparse terminal item can omit previously settled fields.
            for field in ["arguments", "name"] {
                if item.get(field).is_none() && call.item.get(field).is_some() {
                    item[field] = call.item[field].take();
                }
            }
            let old = std::mem::replace(&mut call.item, item);
            call.remember(&old["id"]);
            call.index = index.or(call.index);
            call.confirmed = true;
        } else {
            self.calls.push(Call {
                index,
                item,
                aliases: HashSet::new(),
                confirmed,
            });
        }
    }

    // A terminal subset may renumber earlier messages.
    fn message_index(&mut self, id: &Value, index: u64) -> u64 {
        let Some(id) = identifier(id) else {
            return index;
        };
        if let Some(original) = self.message_indices.get(id) {
            return *original;
        }
        self.message_indices.insert(id.to_owned(), index);
        index
    }

    // A final message may fill a gap or contain a refusal with no deltas.
    // Only emit the part of each block the caller has not already seen.
    fn message_tail(&mut self, item: &Value, index: u64) -> String {
        let index = self.message_index(&item["id"], index);
        let mut tail = String::new();
        if let Some(blocks) = item["content"].as_array() {
            for (part, block) in blocks.iter().enumerate() {
                let refusal = block["refusal"].is_string();
                let Some(text) = block[if refusal { "refusal" } else { "text" }].as_str() else {
                    continue;
                };
                let sent = self
                    .delivered
                    .entry((index, part as u64, refusal))
                    .or_default();
                if let Some(extra) = text.strip_prefix(sent.as_str()) {
                    tail.push_str(extra);
                    sent.push_str(extra);
                }
            }
        }
        tail
    }

    fn finish(&mut self, mut response: Value, incomplete: bool) -> Result<Update, AgentError> {
        if !response.is_object()
            || !(response["output"].is_null() || response["output"].is_array())
            || response
                .get("status")
                .is_some_and(|v| v != "completed" && v != "incomplete")
        {
            return Err(AgentError::LlmApi("Invalid Responses completion".into()));
        }
        let mut text = String::new();
        if let Value::Array(items) = response["output"].take() {
            for (i, item) in items.into_iter().enumerate() {
                match item["type"].as_str() {
                    Some("function_call") => self.record(item, None, true),
                    Some("message") => text.push_str(&self.message_tail(&item, i as u64)),
                    _ => {}
                }
            }
        }
        if incomplete {
            self.calls.clear();
        } else if self.calls.iter().all(|c| c.index.is_some()) {
            self.calls.sort_by_key(|c| c.index);
        }
        let mut items = Vec::with_capacity(self.calls.len());
        for call in self.calls.drain(..) {
            let mut item = call.item;
            if identifier(&item["name"]).is_none() || identifier(&item["call_id"]).is_none() {
                return Err(AgentError::LlmApi(
                    "Incomplete Responses tool identity".into(),
                ));
            }
            if item.get("arguments").is_some_and(|v| !v.is_string()) {
                return Err(AgentError::LlmApi(
                    "Invalid Responses tool arguments".into(),
                ));
            }
            if identifier(&item["arguments"]).is_none() {
                item["arguments"] = json!("{}");
            }
            items.push(item);
        }
        response["output"] = Value::Array(items);
        response["status"] = json!(if incomplete {
            "incomplete"
        } else {
            "completed"
        });
        let mut reply = CodexProvider::parse_response(&response)?;
        if !text.is_empty() {
            reply.message.content = Some(text);
        }
        Ok(Update::Finished(Box::new(reply)))
    }

    pub(super) async fn next(&mut self) -> Result<Update, AgentError> {
        while let Some(block) = self.events.next().await {
            let Some((kind, mut event)) = CodexProvider::parse_sse_event_block(&block?) else {
                continue;
            };
            let index = event["output_index"].as_u64();
            let mut position = index.unwrap_or(self.next_index);
            if event["item"]["type"] == "message" {
                position = self.message_index(&event["item"]["id"], position);
            }
            if kind == "response.output_item.done" {
                self.next_index = self.next_index.max(position.saturating_add(1));
            }
            match kind.as_str() {
                "response.output_text.delta" | "response.refusal.delta" => {
                    if let Value::String(text) = event["delta"].take() {
                        let key = (
                            self.message_index(&event["item_id"], position),
                            event["content_index"].as_u64().unwrap_or(0),
                            kind == "response.refusal.delta",
                        );
                        self.delivered.entry(key).or_default().push_str(&text);
                        return Ok(Update::Text(text));
                    }
                }
                "response.output_item.added" if event["item"]["type"] == "function_call" => {
                    self.record(event["item"].take(), index, false);
                }
                "response.function_call_arguments.delta" => self.arguments(&event, false),
                "response.function_call_arguments.done" => self.arguments(&event, true),
                "response.output_item.done" if event["item"]["type"] == "function_call" => {
                    self.record(event["item"].take(), index, true);
                }
                "response.output_item.done" if event["item"]["type"] == "message" => {
                    let tail = self.message_tail(&event["item"], position);
                    if !tail.is_empty() {
                        return Ok(Update::Text(tail));
                    }
                }
                "response.completed" | "response.done" | "response.incomplete" => {
                    let incomplete = kind == "response.incomplete"
                        || event["response"]["status"] == "incomplete";
                    if event["response"]["status"] == "failed" {
                        return Err(AgentError::LlmApi(format!("response failed: {event}")));
                    }
                    return self.finish(event["response"].take(), incomplete);
                }
                "response.failed" | "response.error" | "error" => {
                    return Err(AgentError::LlmApi(format!("response failed: {event}")));
                }
                _ => {}
            }
        }
        if !self.delivered.is_empty() && self.calls.is_empty() && !self.saw_arguments {
            return self.finish(json!({}), false);
        }
        Err(AgentError::LlmApi(
            "Responses stream ended before completion".into(),
        ))
    }
}
