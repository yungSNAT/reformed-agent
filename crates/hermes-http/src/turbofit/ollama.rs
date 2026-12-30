// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A dedicated, cloud-disabled Ollama instance with explicitly sized local aliases.

use crate::policy::{valid_name, Step};
use crate::router::{Catalogue, Entry, Router, Status};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Deserialize)]
struct Inventory {
    models: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    name: String,
    digest: String,
    context_length: Option<u32>,
    #[serde(default)]
    remote_host: String,
    #[serde(default)]
    remote_model: String,
}

impl Model {
    fn alias(&self) -> Option<&str> {
        let id = self.name.strip_suffix(":latest")?;
        (self.remote_host.is_empty()
            && self.remote_model.is_empty()
            && !self.digest.is_empty()
            && valid_name(id))
        .then_some(id)
    }
}

impl Router {
    pub(super) async fn ollama_catalogue(&self) -> Result<Catalogue, &'static str> {
        let status: Value = self.get("/api/status").await?;
        if status["cloud"]["disabled"] != true {
            return Err("Ollama must confirm local-only mode");
        }
        let installed: Inventory = self.get("/api/tags").await?;
        let mut running: Inventory = self.get("/api/ps").await?;
        let mut data = Vec::new();
        for model in installed.models {
            let Some(id) = model.alias() else { continue };
            let active = running
                .models
                .iter()
                .position(|m| m.alias() == Some(id) && m.digest == model.digest)
                .map(|index| running.models.swap_remove(index));
            data.push(Entry {
                id: id.to_owned(),
                context_length: active.as_ref().and_then(|m| m.context_length),
                source: "preset".into(),
                status: Status {
                    value: if active.is_some() {
                        "loaded"
                    } else {
                        "unloaded"
                    }
                    .into(),
                    failed: false,
                },
                architecture: Value::Null,
                memory: Value::Null,
            });
        }
        if !running.models.is_empty() {
            return Err("Ollama is running an unknown model revision");
        }
        Ok(Catalogue { data })
    }

    pub(super) async fn load_ollama(&self, step: &Step) -> Result<(), &'static str> {
        let model = format!("{}:local", step.preset);
        let info: Value = self.post("/api/show", &json!({"model":model})).await?;
        if info.get("remote_host").is_some()
            || info.get("remote_model").is_some()
            || info["serving_context_length"].as_u64() != Some(u64::from(step.context))
        {
            return Err("Ollama must confirm a fixed local context");
        }
        self.residency(&model, -1, "load").await
    }

    pub(super) async fn unload_ollama(&self, preset: &str) -> Result<(), &'static str> {
        self.residency(&format!("{preset}:local"), 0, "unload")
            .await?;
        let wait = async {
            loop {
                let active: Inventory = self.get("/api/ps").await?;
                if active.models.is_empty() {
                    return Ok(());
                }
                if active
                    .models
                    .iter()
                    .any(|model| model.alias() != Some(preset))
                {
                    return Err("Ollama changed whilst unloading");
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .map_err(|_| "Ollama did not release the preset")?
    }

    async fn residency(
        &self,
        model: &str,
        keep_alive: i64,
        reason: &str,
    ) -> Result<(), &'static str> {
        let request = json!({"model":model, "keep_alive":keep_alive, "stream":false});
        let ack: Value = self.post("/api/generate", &request).await?;
        if ack["done"] != true || ack["done_reason"] != reason {
            return Err("Ollama did not confirm the model change");
        }
        Ok(())
    }
}
