// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A scripted local model that holds the end of its answer until the test releases it, and counts
//! what it was asked.

use std::fs;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Write;
use std::net::TcpListener;
use std::net::TcpStream;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::sync::mpsc::channel;
use std::thread;

use serde_json::Value;
use serde_json::json;

pub const PROMPT: &str = "Cedar lantern 8129";
/// What the model streams before it waits.
pub const PREFIX: &str = "Fictional lighthouse";
pub const ANSWER: &str = "Fictional lighthouse complete";
const MARKER: &str = "marker-8129";
const EFFECT_FILE: &str = "effect.txt";

/// What a turn asked of the model and did to the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    /// Requests that began a turn.
    pub first_requests: usize,
    /// Requests that carried the tool's result back.
    pub continuations: usize,
    /// How often the tool ran.
    pub effects: usize,
}

pub struct Model {
    script: Arc<Script>,
    release: Sender<()>,
}

struct Script {
    home: PathBuf,
    /// Whether the model calls a tool before it answers.
    tool: bool,
    first_requests: AtomicUsize,
    continuations: AtomicUsize,
    images: Mutex<Vec<usize>>,
    held: Mutex<Receiver<()>>,
}

impl Model {
    /// Serves the model on loopback and makes it the default in `home`'s settings.
    pub fn serve(home: &Path, tool: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the model");
        let addr = listener.local_addr().expect("model address");
        let settings = format!(
            "model:\n  default: mock-model\n  provider: mock\nproviders:\n  mock:\n    \
             api: http://{addr}/v1\n    name: Mock\n    api_mode: chat_completions\n    \
             key_env: DESKTOP_CLIENT_TEST_KEY\n    models:\n      mock-model: {{}}\n"
        );
        fs::write(home.join("config.yaml"), settings).expect("write the settings");
        let (release, held) = channel();
        let script = Arc::new(Script {
            home: home.to_owned(),
            tool,
            first_requests: AtomicUsize::new(0),
            continuations: AtomicUsize::new(0),
            images: Mutex::default(),
            held: Mutex::new(held),
        });
        let served = Arc::clone(&script);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let script = Arc::clone(&served);
                // The engine can end whilst its answer is held, so a broken connection is expected.
                thread::spawn(move || script.answer(&stream).ok());
            }
        });
        Self { script, release }
    }

    /// Lets the model finish one held answer.
    pub fn release(&self) {
        self.release.send(()).expect("the model is served");
    }

    /// How many images each request held, leaving out requests without any.
    pub fn images(&self) -> Vec<usize> {
        self.script.images.lock().expect("images").clone()
    }

    pub fn counts(&self) -> Counts {
        let effects = fs::read(self.script.home.join(EFFECT_FILE)).unwrap_or_default();
        Counts {
            first_requests: self.script.first_requests.load(Ordering::SeqCst),
            continuations: self.script.continuations.load(Ordering::SeqCst),
            effects: String::from_utf8_lossy(&effects).matches(MARKER).count(),
        }
    }
}

impl Script {
    fn answer(&self, mut stream: &TcpStream) -> io::Result<()> {
        let Some(request) = read_completion(stream)? else {
            return stream.write_all(b"HTTP/1.1 404 Not Found\r\nconnection: close\r\n\r\n");
        };
        stream.write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
        )?;
        let images = request["messages"]
            .to_string()
            .matches("data:image/png;base64,")
            .count();
        if images > 0 {
            self.images.lock().expect("images").push(images);
        }
        let has_result = request["messages"]
            .as_array()
            .is_some_and(|messages| messages.iter().any(|m| m["tool_call_id"] == "call_marker"));
        let count = if has_result {
            &self.continuations
        } else {
            &self.first_requests
        };
        count.fetch_add(1, Ordering::SeqCst);
        if self.tool && !has_result {
            let call = self.tool_call();
            return stream.write_all((chunk(&call, None) + &finish("tool_calls")).as_bytes());
        }
        stream.write_all(chunk(&json!({ "content": PREFIX }), None).as_bytes())?;
        // The test ended without a release when this fails.
        let _ = self.held.lock().expect("held answer").recv();
        let rest = json!({ "content": ANSWER[PREFIX.len()..] });
        stream.write_all((chunk(&rest, None) + &finish("stop")).as_bytes())
    }

    fn tool_call(&self) -> Value {
        let command = format!("echo {MARKER} >> {EFFECT_FILE}");
        let arguments = json!({ "command": command, "workdir": self.home }).to_string();
        json!({ "tool_calls": [{
            "index": 0, "id": "call_marker", "type": "function",
            "function": { "name": "terminal", "arguments": arguments }
        }] })
    }
}

/// The body of a completion request, or `None` for a request to any other path.
fn read_completion(stream: &TcpStream) -> io::Result<Option<Value>> {
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? <= 2 {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().map_err(io::Error::other)?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    if !request.starts_with("POST /v1/chat/completions ") {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&body)?))
}

fn chunk(delta: &Value, reason: Option<&str>) -> String {
    let wire = json!({
        "id": "c", "model": "mock-model", "object": "chat.completion.chunk",
        "choices": [{ "index": 0, "delta": delta, "finish_reason": reason }]
    });
    format!("data: {wire}\n\n")
}

fn finish(reason: &str) -> String {
    chunk(&json!({}), Some(reason)) + "data: [DONE]\n\n"
}
