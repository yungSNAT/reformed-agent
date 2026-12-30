// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[test]
fn documented_cpu_configuration_runs_without_card_telemetry() {
    let config = Config::parse(example("json").as_bytes()).unwrap();
    assert_eq!(config.gpu_count(), 0);
    let free = Memory {
        ram_mib: 11_048,
        vram_mib: Vec::new(),
    };
    let candidates = config.candidates(MAIN, &Selection::default(), FLOOR);
    assert_eq!(candidates.len(), 2);
    let chosen = candidates
        .into_iter()
        .find(|&c| config.fits(c, &free, None))
        .unwrap();
    assert_eq!(config.step(chosen).preset, "writer-65536");
    assert!(!config.accepts(AUX));
}

#[test]
fn ranks_by_measured_results_then_descending_context() {
    let config = parse(&fixture());
    let ranked = |preference, pinned: Option<String>, name, minimum| {
        config
            .candidates(name, &Selection { preference, pinned }, minimum)
            .into_iter()
            .map(|c| config.step(c).preset.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ranked(Preference::Chain, None, MAIN, 0), [HIGH, LOW, CPU]);
    assert_eq!(
        ranked(Preference::Intelligence, None, MAIN, 0),
        [HIGH, LOW, CPU]
    );
    assert_eq!(ranked(Preference::Speed, None, MAIN, 0), [CPU, HIGH, LOW]);
    assert_eq!(
        ranked(Preference::Balanced, None, MAIN, 0),
        [HIGH, LOW, CPU]
    );
    assert_eq!(ranked(Preference::Chain, None, MAIN, FLOOR + 1), [HIGH]);
    assert_eq!(
        ranked(Preference::Speed, Some("atlas".to_string()), MAIN, FLOOR),
        [HIGH, LOW]
    );
    assert_eq!(
        ranked(Preference::Chain, Some("atlas".to_string()), AUX, 0),
        ["aux-64"]
    );
    assert!(ranked(Preference::Chain, None, "missing", 0).is_empty());
}

#[test]
fn split_cards_do_not_share_a_reserve_or_spare_capacity() {
    let mut value = fixture();
    value["models"][0]["steps"][0]["vram_mib"] = json!([6000, 2000]);
    let config = parse(&value);
    assert_eq!(config.gpu_count(), 2);
    let high = Choice { model: 0, step: 0 };
    let cpu = Choice { model: 1, step: 0 };
    let mut free = Memory {
        ram_mib: 7024,
        vram_mib: vec![6512, 2512],
    };
    assert!(config.fits(high, &free, None));
    free.ram_mib -= 1;
    assert!(!config.fits(high, &free, None));
    free.ram_mib += 1;
    free.vram_mib = vec![8000, 2511];
    assert!(!config.fits(high, &free, None));
    free.vram_mib.clear();
    assert!(!config.fits(high, &free, None));
    assert!(config.fits(cpu, &free, None));
    let headroom = Memory {
        ram_mib: 1024,
        vram_mib: vec![512, 512],
    };
    assert!(config.fits(high, &headroom, Some(high)));
    assert!(!config.fits(high, &headroom, Some(cpu)));
}

#[test]
fn rejects_unmeasured_invalid_and_ambiguous_profiles() {
    for (pointer, bad) in [
        ("/models/0/steps/0/context", json!(65535)),
        ("/models/0/steps/1/context", json!(131072)),
        ("/models/0/steps/0/ram_mib", json!(0)),
        ("/models/0/steps/0/vram_mib", json!(vec![1; 17])),
        ("/models/0/steps/1/preset", json!(HIGH)),
        ("/models/0/steps/0/preset", json!("https://example.invalid")),
        ("/models/1/name", json!("atlas")),
        ("/models/1/name", json!(MAIN)),
        ("/models/1/name", json!(AUX)),
        ("/models/1/name", json!("")),
        ("/models/1/steps", json!([])),
        ("/models/1/tokens_per_second", json!(0)),
        ("/models/0/quality", json!(0)),
        ("/models/0/quality", json!(10001)),
        ("/listen_port", json!(8080)),
        ("/listen_port", json!(0)),
        ("/router_port", json!(0)),
        ("/reserve_ram_mib", json!(0)),
        ("/reserve_vram_mib", json!(0)),
        ("/recovery_samples", json!(1)),
        ("/recovery_samples", json!(61)),
        ("/models", json!([])),
    ] {
        let mut value = fixture();
        *value.pointer_mut(pointer).unwrap() = bad;
        assert!(
            Config::parse(&serde_json::to_vec(&value).unwrap()).is_err(),
            "{pointer}"
        );
    }
    let mut value = fixture();
    value["allow_remote"] = json!(true);
    assert!(Config::parse(&serde_json::to_vec(&value).unwrap()).is_err());
    assert!(Config::parse(b"{").is_err());
}

#[test]
fn honours_the_complete_supported_width_without_pooling_cards() {
    let mut value = fixture();
    let mut model = value["models"][1].clone();
    model["quality"] = json!(10_000);
    model["tokens_per_second"] = json!(1_000_000);
    model["steps"][0]["vram_mib"] = json!(vec![0; 16]);
    let mut models = Vec::new();
    for index in 0..=64 {
        model["name"] = json!(format!("m.{index}_q4"));
        model["steps"][0]["preset"] = json!(format!("local-{index}"));
        models.push(model.clone());
    }
    value["models"] = json!(models);
    assert!(Config::parse(&serde_json::to_vec(&value).unwrap()).is_err());
    value["models"].as_array_mut().unwrap().pop();
    let config = parse(&value);
    assert_eq!(config.models.len(), 64);
    assert!(config.accepts("m.63_q4"));
    assert_eq!(config.gpu_count(), 16);
    assert!(config.fits(
        Choice { model: 0, step: 0 },
        &Memory {
            ram_mib: 3024,
            vram_mib: vec![]
        },
        None
    ));
    value["models"][0]["tokens_per_second"] = json!(1_000_001);
    assert!(Config::parse(&serde_json::to_vec(&value).unwrap()).is_err());
}

#[test]
fn balanced_ranking_uses_the_product_and_preserves_the_chain_on_ties() {
    let mut value = fixture();
    value["models"][0]["quality"] = json!(100);
    value["models"][0]["tokens_per_second"] = json!(2);
    value["models"][1]["quality"] = json!(30);
    value["models"][1]["tokens_per_second"] = json!(20);
    let mixed = Selection {
        preference: Preference::Balanced,
        pinned: None,
    };
    let best = |v: &Value| parse(v).candidates(MAIN, &mixed, FLOOR)[0].model;
    assert_eq!(best(&value), 1);
    value["models"][1]["quality"] = json!(10);
    assert_eq!(best(&value), 0);
    assert!(crate::policy::valid_name(&"a".repeat(128)));
    for invalid in ["_prefix", "file.gguf/", "space here", "ñ", &"a".repeat(129)] {
        assert!(!crate::policy::valid_name(invalid));
    }
}

#[tokio::test]
async fn config_files_are_bounded_and_regular() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profiles.json");
    assert!(config(&path).await.is_err());
    assert!(config(root.path()).await.is_err());
    std::fs::write(&path, serde_json::to_vec(&fixture()).unwrap()).unwrap();
    assert_eq!(config(&path).await.unwrap().models.len(), 3);
    let mut data = serde_json::to_vec(&fixture()).unwrap();
    data.resize(256 * 1024, b' ');
    std::fs::write(&path, &data).unwrap();
    assert_eq!(config(&path).await.unwrap().models.len(), 3);
    data.push(b' ');
    std::fs::write(&path, &data).unwrap();
    assert!(config(&path)
        .await
        .unwrap_err()
        .to_string()
        .contains("256 KiB"));
}
