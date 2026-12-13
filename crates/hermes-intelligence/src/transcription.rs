//! Normalise speech provider text after decoding the transport response.

use regex::Regex;
use std::sync::LazyLock;

/// Some gateways return a JSON transcript inside the outer response's text.
/// Leave other dictated JSON intact and bound the work on repeated wrapping.
pub fn extract_transcript_text(mut text: String) -> String {
    #[derive(serde::Deserialize)]
    struct Envelope {
        text: String,
    }
    for _ in 0..8 {
        if !text.trim_start().starts_with('{') {
            break;
        }
        let Ok(inner) = serde_json::from_str::<Envelope>(&text) else {
            break;
        };
        text = inner.text;
    }
    static ASR_HEADER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^language\s+[\w.-]+(?:\s*<audio_language>[^<]*</audio_language>)?\s*<asr_text>",
        )
        .expect("valid speech recogniser header")
    });
    let trimmed = text.trim();
    let transcript = ASR_HEADER
        .find(trimmed)
        .map_or(trimmed, |header| trimmed[header.end()..].trim_start());
    if transcript.len() == text.len() {
        text
    } else {
        transcript.to_owned()
    }
}

/// A completed model output may contain silence. An absent or malformed output is a failure.
pub fn gemini_transcript_text(body: &serde_json::Value) -> Option<String> {
    if body["status"] != "completed" || !body["error"].is_null() {
        return None;
    }
    let mut text = String::new();
    let mut saw_text = false;
    for step in body["steps"].as_array()? {
        if step["type"] != "model_output" {
            continue;
        }
        for part in step["content"].as_array()? {
            if part["type"] == "text" {
                text.push_str(part["text"].as_str()?);
                saw_text = true;
            }
        }
    }
    saw_text.then(|| text.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcription_unwraps_no_more_than_eight_layers() {
        let wrap = |value: &str| serde_json::json!({"text": value}).to_string();
        let one = wrap("survey notes");
        let nine = (0..8).fold(one.clone(), |value, _| wrap(&value));
        assert_eq!(extract_transcript_text(nine), one);
    }
}
