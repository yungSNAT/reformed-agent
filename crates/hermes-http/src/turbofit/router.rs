// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Talk only to a dedicated local engine. Never forward caller headers or follow redirects.

use super::policy::{Config, Engine, Step};
use reqwest::{Client, Response};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone)]
pub struct Router {
    client: Client,
    origin: String,
    engine: Engine,
}

#[derive(Deserialize)]
pub struct Catalogue {
    pub data: Vec<Entry>,
}

#[derive(Deserialize)]
pub struct Entry {
    pub id: String,
    pub context_length: Option<u32>,
    pub status: Status,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub memory: Value,
    #[serde(default)]
    pub architecture: Value,
}

#[derive(Deserialize)]
pub struct Status {
    pub value: String,
    #[serde(default)]
    pub failed: bool,
}

#[derive(Deserialize)]
struct Acknowledgement {
    success: bool,
}

impl Entry {
    fn text_preset(&self) -> bool {
        self.source == "preset" && (self.architecture.is_null() || self.text_only())
    }

    pub fn unloaded(&self) -> bool {
        self.text_preset() && self.status.value == "unloaded" && !self.status.failed
    }

    pub fn ready(&self, context: u32) -> bool {
        self.text_preset()
            && self.status.value == "loaded"
            && !self.status.failed
            && self.context_length == Some(context)
    }
}

impl Catalogue {
    pub fn entry(&self, preset: &str) -> Option<&Entry> {
        self.data.iter().find(|entry| entry.id == preset)
    }

    pub fn available(&self, step: &Step) -> bool {
        self.entry(&step.preset).is_some_and(|e| {
            e.unloaded()
                && e.context_length.is_none_or(|size| size == step.context)
                && e.within_budget(step)
        })
    }

    // A load can evict another model even with an empty slot on paper.
    pub fn occupied_by_other(&self, ours: Option<&str>) -> bool {
        self.data.iter().any(|entry| {
            Some(entry.id.as_str()) != ours
                && !matches!(
                    entry.status.value.as_str(),
                    "unloaded" | "incomplete" | "downloaded"
                )
        })
    }
}

impl Router {
    pub fn new(port: u16) -> Result<Self, reqwest::Error> {
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .read_timeout(Duration::from_secs(120))
            .build()?;
        Ok(Self {
            client,
            origin: format!("http://127.0.0.1:{port}"),
            engine: Engine::LlamaCpp,
        })
    }

    pub fn configured(config: &Config) -> Result<Self, reqwest::Error> {
        Ok(Self {
            engine: config.engine,
            ..Self::new(config.router_port)?
        })
    }

    pub(super) async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, &'static str> {
        let response = self
            .client
            .get(format!("{}{path}", self.origin))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|_| "router unavailable")?;
        bounded_json(response).await
    }

    pub(super) async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<T, &'static str> {
        let response = self
            .client
            .post(format!("{}{path}", self.origin))
            .json(body)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|_| "router did not confirm the model change")?;
        bounded_json(response).await
    }

    pub async fn catalogue(&self) -> Result<Catalogue, &'static str> {
        let catalogue = match self.engine {
            Engine::LlamaCpp => self.get("/models").await?,
            Engine::Ollama => self.ollama_catalogue().await?,
        };
        let mut ids = std::collections::HashSet::new();
        if catalogue.data.iter().any(|entry| !ids.insert(&entry.id)) {
            return Err("ambiguous router catalogue");
        }
        Ok(catalogue)
    }

    async fn change(&self, action: &str, preset: &str) -> Result<(), &'static str> {
        let ack: Acknowledgement = self
            .post(&format!("/models/{action}"), &json!({"model": preset}))
            .await?;
        if !ack.success {
            return Err("router declined the model change");
        }
        Ok(())
    }

    pub async fn load(&self, step: &Step) -> Result<(), &'static str> {
        match self.engine {
            Engine::LlamaCpp => self.change("load", &step.preset).await,
            Engine::Ollama => self.load_ollama(step).await,
        }
    }

    pub async fn unload(&self, preset: &str) -> Result<(), &'static str> {
        let before = self.catalogue().await?;
        match before
            .entry(preset)
            .filter(|e| e.source == "preset")
            .map(|e| e.status.value.as_str())
        {
            Some("unloaded") => return Ok(()),
            Some("loading" | "loaded" | "sleeping") => {}
            _ => return Err("cannot verify preset ownership"),
        }
        if self.engine == Engine::Ollama {
            return self.unload_ollama(preset).await;
        }
        self.change("unload?wait=1", preset).await?;
        if self
            .catalogue()
            .await?
            .entry(preset)
            .is_some_and(|e| e.status.value == "unloaded")
        {
            Ok(())
        } else {
            Err("router did not release the preset")
        }
    }

    pub async fn ready(&self, step: &Step) -> Result<(), &'static str> {
        let poll = async {
            loop {
                let catalogue = self.catalogue().await?;
                let entry = catalogue
                    .entry(&step.preset)
                    .ok_or("router preset disappeared")?;
                match entry.status.value.as_str() {
                    "loaded" if entry.ready(step.context) => {
                        return entry
                            .within_budget(step)
                            .then_some(())
                            .ok_or("the engine allocation does not match the measured budget");
                    }
                    "loading" if !entry.status.failed => {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    _ => return Err("router did not provide the measured context"),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(120), poll)
            .await
            .map_err(|_| "router startup timed out")?
    }

    pub async fn chat(&self, body: &mut Value) -> Result<Response, &'static str> {
        let path = match self.engine {
            Engine::LlamaCpp => "/v1/chat/completions?autoload=false",
            Engine::Ollama => {
                let model = body["model"].as_str().ok_or("missing model")?;
                body["model"] = json!(format!("{model}:local"));
                "/v1/chat/completions"
            }
        };
        let url = format!("{}{path}", self.origin);
        self.client
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(|_| "local completion interrupted")
    }
}

async fn bounded_json<T: DeserializeOwned>(mut response: Response) -> Result<T, &'static str> {
    const MAX: usize = 2 * 1024 * 1024;
    if !response.status().is_success() {
        return Err("router refused the request");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "incomplete router reply")?
    {
        if chunk.len() > MAX - body.len() {
            return Err("oversized router reply");
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| "invalid router reply")
}
