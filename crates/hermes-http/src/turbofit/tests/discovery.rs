// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::router::Catalogue;
use std::ffi::OsStr;

fn measured(context: u32) -> Value {
    let data = json!({"n_ctx":context, "devices":[
        {"kind":"host","name":"Host","model":1_048_576,"context":1,"compute":1},
        {"kind":"device","name":"CUDA1","model":2_097_152,"context":1_048_576,"compute":1},
        {"kind":"device","name":"CUDA0","model":0,"context":0,"compute":0}
    ]});
    json!({
        "id": format!("atlas-{context}"),
        "source": "preset",
        "architecture":{"input_modalities":["text"],"output_modalities":["text"]},
        "context_length":context,
        "status":{"value":"unloaded"},
        "memory":{"status":"measured","min":data,"max":data}
    })
}

fn catalogue_with(rows: &[Value]) -> Catalogue {
    serde_json::from_value(json!({"data":rows})).unwrap()
}

#[test]
fn imports_only_pinned_contexts_and_charges_each_device_in_whole_mib() {
    let mut reserved = measured(FLOOR);
    reserved["id"] = json!("auto-65536");
    let rows = [
        measured(FLOOR),
        measured(2 * FLOOR),
        measured(FLOOR - 1),
        reserved,
    ];
    let catalogue = catalogue_with(&rows);
    let (config, skipped) = setup::discover(8080, &catalogue).unwrap();
    assert_eq!(skipped, 2);
    assert_eq!(config.gpu_count(), 2);
    assert_eq!(config.models.len(), 1);
    let model = &config.models[0];
    assert_eq!(model.name, "atlas");
    assert_eq!(model.steps.len(), 2);
    assert_eq!(model.steps[0].context, 131072);
    assert_eq!(model.steps[1].context, FLOOR);
    assert_eq!(model.steps[1].ram_mib, 2);
    assert_eq!(model.steps[1].vram_mib, [0, 4]);
    assert_eq!(model.quality, None);
    assert_eq!(model.tokens_per_second, None);
    for preference in [
        Preference::Intelligence,
        Preference::Speed,
        Preference::Balanced,
    ] {
        assert!(config.check_ranking(preference).is_err());
    }
    let mut free = Memory {
        ram_mib: 2050,
        vram_mib: vec![0, 1028],
    };
    assert_eq!(
        setup::recommendation(&config, &free, &catalogue)["main"],
        "atlas-131072"
    );
    free.vram_mib[1] -= 1;
    assert!(setup::recommendation(&config, &free, &catalogue)["main"].is_null());
}

#[test]
fn skips_incomplete_unknown_ambiguous_or_unmeasured_entries() {
    for (field, value) in [
        ("/source", json!("cache")),
        ("/context_length", Value::Null),
        ("/id", json!("invalid name")),
        ("/id", json!("auto-65536")),
        ("/status/value", json!("incomplete")),
        ("/architecture", Value::Null),
        ("/architecture/input_modalities", json!(["text", "image"])),
        ("/architecture/output_modalities", json!(["decisions"])),
        ("/architecture/output_modalities", Value::Null),
        ("/memory/status", json!("measuring")),
        ("/memory/max/n_ctx", json!(131072)),
        ("/memory/min/n_ctx", json!(4096)),
        ("/memory/min/devices/1/compute", json!(0)),
        ("/memory/min/devices/1/name", json!("CUDA16")),
        ("/memory/min/devices/1/name", json!("unknown")),
        ("/memory/min/devices/0/kind", json!("unknown")),
        ("/memory/min/devices/0/model", json!(u64::MAX)),
    ] {
        let mut bad = measured(FLOOR);
        *bad.pointer_mut(field).unwrap() = value;
        assert!(
            setup::discover(8080, &catalogue_with(&[bad])).is_err(),
            "{field}"
        );
    }
    let mut running = measured(FLOOR);
    running["status"]["value"] = json!("loaded");
    assert!(setup::discover(8080, &catalogue_with(&[running]))
        .unwrap_err()
        .contains("idle"));
}

#[test]
fn the_loaded_footprint_takes_precedence_over_predictions() {
    let original = catalogue_with(&[measured(FLOOR)]);
    let (cfg, _) = setup::discover(8080, &original).unwrap();
    let step = &cfg.models[0].steps[0];
    let mut row = measured(FLOOR);
    row["status"]["value"] = json!("loaded");
    row["memory"]["effective"] = row["memory"]["min"].clone();
    let fits = |v: &Value| catalogue_with(std::slice::from_ref(v)).data[0].within_budget(step);
    assert!(fits(&row));
    for (field, value) in [
        ("/n_ctx", json!(FLOOR + 1)),
        ("/devices", json!([])),
        ("/devices/0/model", json!(2 * 1_048_576)),
        ("/devices/1/model", json!(3 * 1_048_576)),
        ("/devices/1/name", json!("CUDA2")),
        ("/devices/0/kind", json!("unknown")),
    ] {
        let mut bad = row.clone();
        *bad["memory"]["effective"].pointer_mut(field).unwrap() = value;
        assert!(!fits(&bad), "{field}");
    }
    row["memory"]["min"]["n_ctx"] = json!(4096);
    assert!(fits(&row));
    row["memory"]["effective"] = Value::Null;
    assert!(!fits(&row));
}

#[test]
fn a_new_measurement_can_veto_a_stale_profile_before_loading() {
    let original = catalogue_with(&[measured(FLOOR)]);
    let (cfg, _) = setup::discover(8080, &original).unwrap();
    let step = &cfg.models[0].steps[0];
    assert!(original.available(step));
    for (index, field, value) in [
        (0, "model", json!(2 * 1_048_576)),
        (1, "model", json!(3 * 1_048_576)),
        (1, "name", json!("CUDA2")),
        (1, "name", json!("Vulkan0")),
    ] {
        let mut row = measured(FLOOR);
        for bound in ["min", "max"] {
            row["memory"][bound]["devices"][index][field] = value.clone();
        }
        assert!(!catalogue_with(&[row]).available(step));
    }
}

#[tokio::test]
async fn automatic_and_manual_configuration_agree_without_loading_weights() {
    let routes = axum::Router::new().route(
        "/models",
        get(|| async { Json(json!({"data":[measured(FLOOR),measured(2048)]})) }),
    );
    let (port, server) = super::transport::listen(routes).await;
    let argument = port.to_string();
    let device = Fake::new();
    let config = settings("setup", OsStr::new(&argument)).await.unwrap();
    let value = inspect("setup", &config, &device).await.unwrap();
    assert_eq!(value["router_port"], port);
    assert_eq!(value["models"][0]["steps"][0]["preset"], "atlas-65536");
    assert!(value["models"][0].get("quality").is_none());
    let scratch = tempfile::tempdir().unwrap();
    let file = scratch.path().join("profiles.json");
    std::fs::write(&file, serde_json::to_vec(&value).unwrap()).unwrap();
    let manual = settings("serve", file.as_os_str()).await.unwrap();
    let auto = settings("auto", OsStr::new(&argument)).await.unwrap();
    assert_eq!(
        serde_json::to_value(&manual).unwrap(),
        serde_json::to_value(&auto).unwrap()
    );
    assert_eq!(
        inspect("check", &manual, &device).await.unwrap()["models"],
        1
    );
    assert_eq!(device.state().samples, 0);
    assert!(settings("open", file.as_os_str()).await.is_err());
    for bad in ["", "0", "8091", "65536", "https://example.invalid"] {
        let error = settings("auto", OsStr::new(bad)).await.unwrap_err();
        assert_eq!(error.to_string(), USAGE);
    }
    server.abort();
}

#[tokio::test]
async fn preview_separates_main_and_aux_and_never_changes_the_router() {
    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    let config = &controller.config;
    let probe = inspect("probe", config, &device).await.unwrap();
    assert_eq!(probe["available_mib"]["ram_mib"], 20_000);
    assert_eq!(device.state().catalogues, 0);
    let plan = inspect("plan", config, &device).await.unwrap();
    assert_eq!(plan["main"], HIGH);
    assert_eq!(plan["auxiliary"], "aux-64");
    assert_eq!(plan["provider"], "turbofit:auto");
    assert_eq!(
        plan["config"]["llm_providers"]["turbofit"],
        json!({"model":"auto","base_url":"http://127.0.0.1:8091/v1"})
    );
    assert_eq!(plan["config"]["safety"]["cloud_escalation"], "never");
    device.capacity(2224, 0);
    let reduced = inspect("plan", config, &device).await.unwrap();
    assert!(reduced["main"].is_null());
    assert_eq!(reduced["auxiliary"], "aux-64");
    device.state().active = Some("peer".into());
    assert!(inspect("plan", config, &device).await.is_err());
    device.state().memory = None;
    assert!(inspect("probe", config, &device).await.is_err());
    assert!(device.state().log.is_empty());
    server.abort();
}
