// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Import pinned, local text presets from an idle router. Never start a model to guess its cost.

use super::policy::{
    valid_name, Config, Memory, Model, Preference, Selection, Step, AUX, FLOOR, MAIN,
};
use super::router::{Catalogue, Entry};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub fn discover(port: u16, catalogue: &Catalogue) -> Result<(Config, usize), &'static str> {
    if catalogue.occupied_by_other(None) {
        return Err("setup needs an idle, dedicated router");
    }
    let mut groups: BTreeMap<String, Vec<Step>> = BTreeMap::new();
    let mut skipped = 0;
    for entry in &catalogue.data {
        if let Some((name, step)) = measured_step(entry) {
            groups.entry(name).or_default().push(step);
        } else {
            skipped += 1;
        }
    }
    if groups.is_empty() {
        return Err("no measured local text presets with fixed context of at least 65536");
    }
    let models = groups
        .into_iter()
        .map(|(name, mut steps)| {
            steps.sort_by_key(|s| std::cmp::Reverse(s.context));
            Model {
                name,
                steps,
                quality: None,
                tokens_per_second: None,
                auxiliary: false,
            }
        })
        .collect();
    let config = Config {
        engine: super::policy::Engine::LlamaCpp,
        router_port: port,
        listen_port: 8091,
        reserve_ram_mib: 2048,
        reserve_vram_mib: 1024,
        recovery_samples: 3,
        preference: Preference::Chain,
        models,
    };
    config.validate()?;
    Ok((config, skipped))
}

impl Entry {
    pub fn text_only(&self) -> bool {
        self.architecture["input_modalities"] == json!(["text"])
            && self.architecture["output_modalities"] == json!(["text"])
    }

    fn fixed_memory(&self, context: u32) -> Option<Memory> {
        let memory = &self.memory;
        let low = &memory["min"];
        let high = &memory["max"];
        if memory["status"] != "measured"
            || low["n_ctx"].as_u64()? != u64::from(context)
            || high["n_ctx"].as_u64()? != u64::from(context)
        {
            return None;
        }
        let size = footprint(low)?;
        (size.ram_mib != 0 && size == footprint(high)?).then_some(size)
    }

    // Manual budgets work without measurements. A newer measurement can veto them.
    pub fn within_budget(&self, step: &Step) -> bool {
        let actual = &self.memory["effective"];
        let reported = if self.status.value == "loaded" && !actual.is_null() {
            if actual["n_ctx"].as_u64() != Some(u64::from(step.context)) {
                return false;
            }
            footprint(actual)
        } else if self.memory["status"] == "measured" {
            self.fixed_memory(step.context)
        } else {
            return true;
        };
        reported.is_some_and(|size| {
            size.ram_mib > 0
                && size.ram_mib <= step.ram_mib
                && size
                    .vram_mib
                    .iter()
                    .enumerate()
                    .all(|(card, mib)| step.vram_mib.get(card).is_some_and(|limit| mib <= limit))
        })
    }
}

fn measured_step(entry: &Entry) -> Option<(String, Step)> {
    let context = entry.context_length?;
    if context < FLOOR || !entry.unloaded() || !valid_name(&entry.id) || !entry.text_only() {
        return None;
    }
    let name = entry
        .id
        .strip_suffix(&format!("-{context}"))
        .unwrap_or(&entry.id);
    if !valid_name(name) || matches!(name, MAIN | AUX) {
        return None;
    }
    let low = entry.fixed_memory(context)?;
    let step = Step {
        preset: entry.id.clone(),
        context,
        ram_mib: low.ram_mib,
        vram_mib: low.vram_mib,
    };
    Some((name.to_owned(), step))
}

fn footprint(measurement: &Value) -> Option<Memory> {
    let mut result = Memory::default();
    for row in measurement["devices"].as_array()? {
        let size = row["model"]
            .as_u64()?
            .checked_add(row["context"].as_u64()?)?
            .checked_add(row["compute"].as_u64()?)?
            .div_ceil(1024 * 1024);
        if size == 0 {
            continue;
        }
        match (row["kind"].as_str()?, row["name"].as_str()?) {
            ("host", _) => result.ram_mib = result.ram_mib.checked_add(size)?,
            ("device", name) => {
                let card = name.strip_prefix("CUDA")?.parse::<usize>().ok()?;
                if card >= 16 {
                    return None;
                }
                if card >= result.vram_mib.len() {
                    result.vram_mib.resize(card + 1, 0);
                }
                result.vram_mib[card] = result.vram_mib[card].checked_add(size)?;
            }
            _ => return None,
        }
    }
    Some(result)
}

pub fn recommendation(config: &Config, free: &Memory, catalogue: &Catalogue) -> Value {
    let selection = Selection {
        preference: config.preference,
        pinned: None,
    };
    let choose = |name| {
        config
            .candidates(name, &selection, FLOOR)
            .into_iter()
            .find(|&c| catalogue.available(config.step(c)) && config.fits(c, free, None))
            .map(|c| &config.step(c).preset)
    };
    json!({
        "main": choose(MAIN),
        "auxiliary": choose(AUX),
        "available_mib": free,
        "provider": format!("turbofit:{MAIN}"),
        "config": {
            "safety": {"cloud_escalation": "never"},
            "llm_providers": {"turbofit": {"model": MAIN,
                "base_url": format!("http://127.0.0.1:{}/v1", config.listen_port)}}
        }
    })
}
