// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A step is a measured router preset, never an extrapolation from a parameter count.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const FLOOR: u32 = 65_536;
pub const MAIN: &str = "auto";
pub const AUX: &str = "aux";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    #[default]
    LlamaCpp,
    Ollama,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Preference {
    #[default]
    Chain,
    Intelligence,
    Speed,
    Balanced,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub engine: Engine,
    pub listen_port: u16,
    pub router_port: u16,
    pub reserve_ram_mib: u64,
    pub reserve_vram_mib: u64,
    pub recovery_samples: u8,
    #[serde(default)]
    pub preference: Preference,
    pub models: Vec<Model>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_per_second: Option<f64>,
    #[serde(default)]
    pub auxiliary: bool,
    pub steps: Vec<Step>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub preset: String,
    pub context: u32,
    pub ram_mib: u64,
    #[serde(default)]
    pub vram_mib: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Memory {
    pub ram_mib: u64,
    pub vram_mib: Vec<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Choice {
    pub model: usize,
    pub step: usize,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    #[serde(default)]
    pub preference: Preference,
    pub pinned: Option<String>,
}

pub fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

impl Config {
    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        let config: Self = serde_json::from_slice(bytes).map_err(|_| "invalid TurboFit JSON")?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.listen_port == self.router_port
            || self.listen_port == 0
            || self.router_port == 0
            || self.reserve_ram_mib == 0
            || self.reserve_vram_mib == 0
            || !(2..=60).contains(&self.recovery_samples)
        {
            return Err(
                "use distinct non-zero ports, positive reserves and 2 to 60 recovery samples",
            );
        }
        if self.models.len() > 64 || !self.models.iter().any(|m| !m.auxiliary) {
            return Err("configure a main model and at most 64 models");
        }
        let mut names = HashSet::new();
        let mut presets = HashSet::new();
        for model in &self.models {
            if !valid_name(&model.name)
                || matches!(model.name.as_str(), MAIN | AUX)
                || !names.insert(&model.name)
            {
                return Err("invalid or duplicate model name");
            }
            model.validate(&mut presets)?;
        }
        self.check_ranking(self.preference)
    }

    pub fn check_ranking(&self, preference: Preference) -> Result<(), &'static str> {
        if self.models.iter().any(|m| m.score(preference).is_none()) {
            return Err("ranking needs comparable measurements for every model");
        }
        Ok(())
    }

    pub fn step(&self, choice: Choice) -> &Step {
        &self.models[choice.model].steps[choice.step]
    }

    pub fn gpu_count(&self) -> usize {
        self.models
            .iter()
            .flat_map(|m| &m.steps)
            .map(|s| s.vram_mib.len())
            .max()
            .unwrap_or(0)
    }

    pub fn accepts(&self, name: &str) -> bool {
        name == MAIN
            || self
                .models
                .iter()
                .any(|m| m.name == name || (name == AUX && m.auxiliary))
    }

    pub fn candidates(&self, requested: &str, select: &Selection, minimum: u32) -> Vec<Choice> {
        let name = if requested == MAIN {
            select.pinned.as_deref().unwrap_or(MAIN)
        } else {
            requested
        };
        let mut models: Vec<_> = self
            .models
            .iter()
            .enumerate()
            .filter(|(_, m)| match name {
                MAIN => !m.auxiliary,
                AUX => m.auxiliary,
                _ => name == m.name,
            })
            .collect();
        // A stable sort leaves equal scores in the owner's fallback order.
        models.sort_by(|(_, left), (_, right)| {
            right
                .score(select.preference)
                .unwrap_or_default()
                .total_cmp(&left.score(select.preference).unwrap_or_default())
        });
        models
            .into_iter()
            .flat_map(|(model, m)| {
                m.steps.iter().enumerate().filter_map(move |(step, s)| {
                    (s.context >= minimum).then_some(Choice { model, step })
                })
            })
            .collect()
    }

    pub fn fits(&self, choice: Choice, free: &Memory, resident: Option<Choice>) -> bool {
        let step = self.step(choice);
        let held = resident.map(|c| self.step(c));
        let needed = step.ram_mib.saturating_sub(held.map_or(0, |s| s.ram_mib));
        if free
            .ram_mib
            .checked_sub(self.reserve_ram_mib)
            .is_none_or(|room| room < needed)
        {
            return false;
        }
        step.vram_mib.iter().enumerate().all(|(card, &mib)| {
            let current = held
                .and_then(|s| s.vram_mib.get(card))
                .copied()
                .unwrap_or(0);
            mib == 0
                || free
                    .vram_mib
                    .get(card)
                    .and_then(|free| free.checked_sub(self.reserve_vram_mib))
                    .is_some_and(|room| room >= mib.saturating_sub(current))
        })
    }
}

impl Model {
    fn validate<'a>(&'a self, presets: &mut HashSet<&'a str>) -> Result<(), &'static str> {
        if self.quality.is_some_and(|q| !(1..=10_000).contains(&q))
            || self
                .tokens_per_second
                .is_some_and(|speed| !(speed > 0.0 && speed <= 1_000_000.0))
            || !(1..=16).contains(&self.steps.len())
        {
            return Err("use positive measurements and 1 to 16 presets per model");
        }
        let mut previous = u32::MAX;
        for step in &self.steps {
            if !valid_name(&step.preset) || !presets.insert(&step.preset) {
                return Err("use unique local router preset names");
            }
            if step.context < FLOOR
                || step.context >= previous
                || step.ram_mib == 0
                || step.vram_mib.len() > 16
            {
                return Err(
                    "presets need descending context of at least 65536, RAM and at most 16 cards",
                );
            }
            previous = step.context;
        }
        Ok(())
    }

    fn score(&self, preference: Preference) -> Option<f64> {
        match preference {
            Preference::Chain => Some(0.0),
            Preference::Intelligence => self.quality.map(f64::from),
            Preference::Speed => self.tokens_per_second,
            Preference::Balanced => Some(f64::from(self.quality?) * self.tokens_per_second?),
        }
    }
}
