// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::controller::Demand;
use super::hardware::Probe;
use super::policy::{Choice, Memory, Preference, Selection, AUX, FLOOR, MAIN};
use super::*;
use async_trait::async_trait;
use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Json;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use tower::ServiceExt;

mod discovery;
mod gateway;
mod ollama_engine;
mod policy_checks;
mod recovery;
mod transport;

const HIGH: &str = "atlas-128";
const LOW: &str = "atlas-64";
const CPU: &str = "mercury-64";

fn example(language: &str) -> String {
    let guide = include_str!("../../../../docs/turbofit.md").replace("\r\n", "\n");
    let (_, entry) = guide.split_once(&format!("```{language}\n")).unwrap();
    let (block, _) = entry.split_once("\n```").unwrap();
    block.to_owned()
}

fn fixture() -> Value {
    json!({
        "listen_port": 8091, "router_port": 8080, "recovery_samples": 2,
        "reserve_ram_mib": 1024, "reserve_vram_mib": 512,
        "models": [
            { "name": "atlas", "quality": 90, "tokens_per_second": 30.0,
              "steps": [
                {"preset": HIGH, "context": 131072, "ram_mib": 6000, "vram_mib": [8000]},
                {"preset": LOW, "context": FLOOR, "ram_mib": 4000, "vram_mib": [5000]}
              ] },
            { "name": "mercury", "quality": 45, "tokens_per_second": 50.0,
              "steps": [{"preset": CPU, "context": FLOOR, "ram_mib": 2000}] },
            { "name": "helper", "quality": 30, "tokens_per_second": 18.0, "auxiliary": true,
              "steps": [{"preset": "aux-64", "context": FLOOR, "ram_mib": 1200}] }
        ]
    })
}

fn parse(value: &Value) -> Config {
    Config::parse(&serde_json::to_vec(value).unwrap()).unwrap()
}

fn request() -> Demand {
    Demand {
        name: MAIN.into(),
        minimum: 32_768,
    }
}

struct Device {
    samples: usize,
    catalogues: usize,
    refuses_release: bool,
    load_penalty: u64,
    gpu_after_release: Option<u64>,
    high_allocation: Option<Value>,
    memory: Option<Memory>,
    active: Option<String>,
    failed: Vec<String>,
    stale: Option<String>,
    log: Vec<String>,
    requests: Vec<Value>,
    streaming: bool,
    disconnect: bool,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<Device>>);

impl Fake {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Device {
            samples: 0,
            catalogues: 0,
            refuses_release: false,
            load_penalty: 0,
            gpu_after_release: None,
            high_allocation: None,
            memory: Some(Memory {
                ram_mib: 20_000,
                vram_mib: vec![10_000],
            }),
            active: None,
            failed: Vec::new(),
            stale: None,
            log: Vec::new(),
            requests: Vec::new(),
            streaming: false,
            disconnect: false,
        })))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Device> {
        self.0.lock().unwrap()
    }

    fn capacity(&self, ram: u64, gpu: u64) {
        self.state().memory = Some(Memory {
            ram_mib: ram,
            vram_mib: vec![gpu],
        });
    }
}

#[async_trait]
impl Probe for Fake {
    async fn sample(&self) -> Option<Memory> {
        let mut state = self.state();
        state.samples += 1;
        let mut memory = state.memory.clone()?;
        let (ram, gpu) = match state.active.as_deref() {
            Some(HIGH) => (6000 + state.load_penalty, 8000),
            Some(LOW) => (4000, 5000),
            Some(CPU) => (2000, 0),
            _ => (0, 0),
        };
        memory.ram_mib = memory.ram_mib.saturating_sub(ram);
        memory.vram_mib[0] = memory.vram_mib[0].saturating_sub(gpu);
        Some(memory)
    }
}

async fn catalogue(State(fake): State<Fake>) -> Json<Value> {
    let mut state = fake.state();
    state.catalogues += 1;
    let data = [HIGH, LOW, CPU, "aux-64", "peer"].map(|id| {
        let active = state.active.as_deref() == Some(id);
        let context = if active && state.stale.as_deref() == Some(id) {
            4096
        } else if id == HIGH {
            131072
        } else {
            FLOOR
        };
        let mut model = json!({"id":id, "source":"preset", "context_length":context,
            "status":{"value": if active {"loaded"} else {"unloaded"}}});
        if active && id == HIGH {
            model["memory"] = json!({"effective":state.high_allocation});
        }
        model
    });
    Json(json!({"data":data}))
}

async fn load(State(fake): State<Fake>, Json(body): Json<Value>) -> Json<Value> {
    let id = body["model"].as_str().unwrap();
    let mut state = fake.state();
    state.log.push(format!("load {id}"));
    if state.active.is_some() || state.failed.iter().any(|name| name == id) {
        return Json(json!({"success":false}));
    }
    state.active = Some(id.to_string());
    Json(json!({"success":true}))
}

async fn unload(
    State(fake): State<Fake>,
    Query(args): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let id = body["model"].as_str().unwrap();
    let mut state = fake.state();
    assert_eq!(args["wait"], "1");
    assert_eq!(state.active.as_deref(), Some(id));
    state.log.push(format!("unload {id}"));
    if !state.refuses_release {
        state.active = None;
        if let Some(free) = state.gpu_after_release.take() {
            state.memory.as_mut().unwrap().vram_mib[0] = free;
        }
    }
    Json(json!({"success":true}))
}

async fn complete(
    State(fake): State<Fake>,
    Query(args): Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let mut state = fake.state();
    assert_eq!(args["autoload"], "false");
    assert!(headers.get(header::AUTHORIZATION).is_none());
    assert_eq!(body["model"].as_str(), state.active.as_deref());
    state.requests.push(body);
    if state.disconnect {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "private router diagnostics",
        )
            .into_response();
    }
    if state.streaming {
        return concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"ready\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        )
        .into_response();
    }
    Json(json!({
        "model": "atlas-128",
        "choices":[{"message":{"role":"assistant","content":"ready"},"finish_reason":"stop"}]
    }))
    .into_response()
}

struct Harness {
    controller: Controller,
    device: Fake,
    server: tokio::task::JoinHandle<()>,
}

async fn harness() -> Harness {
    let device = Fake::new();
    let routes = axum::Router::new()
        .route("/models", get(catalogue))
        .route("/models/load", post(load))
        .route("/models/unload", post(unload))
        .route("/v1/chat/completions", post(complete))
        .with_state(device.clone());
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(socket, routes).await.unwrap() });
    let mut config = parse(&fixture());
    config.router_port = port;
    let controller = Controller::new(
        Arc::new(config),
        Router::new(port).unwrap(),
        Arc::new(device.clone()),
    );
    Harness {
        controller,
        device,
        server,
    }
}

#[tokio::test]
async fn pressure_sheds_context_then_model_then_residency_and_heals() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    assert_eq!(controller.request(request()).await.unwrap(), HIGH);
    device.capacity(20_000, 6500);
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(LOW));
    device.capacity(20_000, 200);
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(CPU));
    device.capacity(1500, 200);
    assert!(controller.tick().await.is_err());
    assert!(device.state().active.is_none());
    assert_eq!(controller.status()["yielded"], true);
    assert!(controller.tick().await.is_err());
    assert_eq!(device.state().log.len(), 6);
    device.capacity(20_000, 10_000);
    assert!(controller.tick().await.is_err());
    assert!(device.state().active.is_none());
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(HIGH));
    // Freeing the model can restore headroom. Do not reload it on the same tick.
    device.capacity(20_000, 6500);
    device.state().gpu_after_release = Some(10_000);
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(LOW));
    controller.release().await.unwrap();
    assert!(device.state().active.is_none());
    server.abort();
}

#[tokio::test]
async fn failed_load_and_wrong_context_cannot_receive_the_prompt() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    device.state().failed.push(HIGH.into());
    device.state().stale = Some(LOW.into());
    assert_eq!(controller.request(request()).await.unwrap(), CPU);
    assert_eq!(
        device.state().log,
        [
            "load atlas-128",
            "load atlas-64",
            "unload atlas-64",
            "load mercury-64"
        ]
    );
    assert!(device.state().requests.is_empty());
    server.abort();
}

#[tokio::test]
async fn refuses_another_owners_resident_and_unknown_memory() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    device.state().active = Some("peer".into());
    assert!(controller
        .request(request())
        .await
        .unwrap_err()
        .contains("busy"));
    device.state().active = None;
    device.state().memory = None;
    assert!(controller
        .request(request())
        .await
        .unwrap_err()
        .contains("memory"));
    assert!(device.state().log.is_empty());
    device.capacity(20_000, 10_000);
    assert_eq!(controller.request(request()).await.unwrap(), HIGH);
    server.abort();
}

#[tokio::test]
async fn a_large_prompt_cannot_step_below_its_required_context() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    device.capacity(20_000, 6500);
    let demand = Demand {
        minimum: FLOOR + 1,
        ..request()
    };
    assert!(controller.request(demand).await.is_err());
    assert!(device.state().log.is_empty());
    // No model was resident. A shorter first request need not recover an evicted one.
    assert_eq!(controller.request(request()).await.unwrap(), LOW);
    assert_eq!(device.state().log, ["load atlas-64"]);
    server.abort();
}
