// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Own only presets loaded by this controller. Never borrow a peer's memory.

use super::hardware::Probe;
use super::policy::{Choice, Config, Memory, Selection, AUX, FLOOR, MAIN};
use super::router::{Catalogue, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

#[derive(Clone)]
pub struct Demand {
    pub name: String,
    pub minimum: u32,
}

pub struct Controller {
    pub config: Arc<Config>,
    pub router: Router,
    probe: Arc<dyn Probe>,
    selection: Selection,
    resident: Option<Choice>,
    last: Option<(Demand, Instant)>,
    recovery: Option<(Choice, u8)>,
    retry_after: HashMap<Choice, Instant>,
    yielded: bool,
    free: Option<Memory>,
    failure: Option<&'static str>,
}

impl Controller {
    pub fn new(config: Arc<Config>, router: Router, probe: Arc<dyn Probe>) -> Self {
        Self {
            selection: Selection {
                preference: config.preference,
                pinned: None,
            },
            config,
            router,
            probe,
            resident: None,
            last: None,
            recovery: None,
            retry_after: HashMap::new(),
            yielded: false,
            free: None,
            failure: None,
        }
    }

    pub fn status(&self) -> Value {
        let active = self.resident.map(|choice| {
            let step = self.config.step(choice);
            let model = &self.config.models[choice.model];
            json!({
                "model": model.name, "preset": step.preset, "context": step.context,
                "measured_tokens_per_second": model.tokens_per_second,
            })
        });
        json!({
            "selection": self.selection,
            "main": self.ladder(MAIN),
            "auxiliary": self.ladder(AUX),
            "available_mib": self.free,
            "active": active,
            "yielded": self.yielded,
            "recovery_samples": self.recovery.map_or(0, |(_, n)| n),
            "error": self.failure,
        })
    }

    fn ladder(&self, name: &str) -> Vec<Value> {
        self.config.candidates(name, &self.selection, FLOOR).into_iter().map(|choice| {
            let step = self.config.step(choice);
            json!({
                "model": self.config.models[choice.model].name,
                "preset": step.preset,
                "context": step.context,
                "fits_memory": self.free.as_ref().map(|free| self.config.fits(choice, free, self.resident)),
                "active": self.resident == Some(choice),
                "retry_pending": self.retry_after.contains_key(&choice)
            })
        }).collect()
    }

    pub fn shift(&mut self, selection: Selection) -> Result<(), &'static str> {
        self.config.check_ranking(selection.preference)?;
        if selection.pinned.as_deref().is_some_and(|name| {
            !self
                .config
                .models
                .iter()
                .any(|m| !m.auxiliary && m.name == name)
        }) {
            return Err("unknown main model");
        }
        self.selection = selection;
        self.recovery = None;
        Ok(())
    }

    pub async fn sample(&mut self) -> Result<Memory, &'static str> {
        self.free = self.probe.sample().await;
        self.free.clone().ok_or("available memory is unknown")
    }

    pub async fn release(&mut self) -> Result<(), &'static str> {
        if self.resident.is_some() {
            self.observe().await?;
        }
        self.discard().await
    }

    async fn discard(&mut self) -> Result<(), &'static str> {
        if let Some(current) = self.resident {
            let preset = &self.config.step(current).preset;
            self.router.unload(preset).await?;
            self.resident = None;
        }
        Ok(())
    }

    async fn observe(&mut self) -> Result<Catalogue, &'static str> {
        let catalogue = self.router.catalogue().await?;
        if let Some(current) = self.resident {
            let step = self.config.step(current);
            match catalogue.entry(&step.preset) {
                Some(e) if e.ready(step.context) && e.within_budget(step) => {}
                Some(e) if e.status.value == "unloaded" => self.resident = None,
                _ => return Err("active preset changed outside TurboFit"),
            }
        }
        let ours = self.resident.map(|c| self.config.step(c).preset.as_str());
        if catalogue.occupied_by_other(ours) {
            return Err("router is busy with another model");
        }
        Ok(catalogue)
    }

    // A single transient sample must not undo a downgrade or reload a yielded model.
    fn recovered(&mut self, choice: Choice, previous: Option<(Choice, u8)>) -> bool {
        let count = match previous {
            Some((previous, n)) if previous == choice => n.saturating_add(1),
            _ => 1,
        };
        self.recovery = Some((choice, count));
        count >= self.config.recovery_samples
    }

    async fn load(&mut self, choice: Choice) -> Result<(), &'static str> {
        let step = self.config.step(choice);
        self.router.load(step).await?;
        self.resident = Some(choice);
        self.router.ready(step).await?;
        let free = self.sample().await?;
        if self.config.fits(choice, &free, self.resident) {
            Ok(())
        } else {
            Err("preset left too little headroom")
        }
    }

    async fn load_first(
        &mut self,
        choices: &[Choice],
        mut catalogue: Catalogue,
        mut available: Memory,
    ) -> Result<Choice, &'static str> {
        let mut failure = "no measured preset fits";
        let mut attempts = 0;
        for &choice in choices {
            if !self.config.fits(choice, &available, None)
                || !catalogue.available(self.config.step(choice))
            {
                continue;
            }
            match self.load(choice).await {
                Ok(()) => return Ok(choice),
                Err(reason) => {
                    failure = reason;
                    self.retry_after
                        .insert(choice, Instant::now() + Duration::from_secs(60));
                }
            }
            // Acknowledged loads belong to us even if the child reported a bad context.
            self.discard().await?;
            attempts += 1;
            if attempts == 3 {
                break;
            }
            catalogue = self.observe().await?;
            available = self.sample().await?;
        }
        self.yielded = true;
        Err(failure)
    }

    async fn replace(&mut self, choices: &[Choice]) -> Result<Choice, &'static str> {
        self.discard().await?;
        let catalogue = self.observe().await?;
        let free = self.sample().await?;
        self.load_first(choices, catalogue, free).await
    }

    async fn check_headroom(&mut self) -> Result<Memory, &'static str> {
        match self.sample().await {
            Err(reason) if self.resident.is_some() => {
                self.yielded = true;
                self.discard().await?;
                Err(reason)
            }
            result => result,
        }
    }

    async fn choose(&mut self, demand: &Demand) -> Result<Choice, &'static str> {
        let previous = self.recovery.take();
        let catalogue = self.observe().await?;
        let free = self.check_headroom().await?;
        let mut choices = self
            .config
            .candidates(&demand.name, &self.selection, demand.minimum);
        choices.retain(|choice| !self.retry_after.contains_key(choice));
        let current = self.resident;
        if let Some(active) = current {
            if !self.config.fits(active, &free, current) {
                // An incompatible request must never turn pressure into a promotion.
                self.yielded = true;
                let lower = choices
                    .iter()
                    .position(|c| *c == active)
                    .map_or(&[][..], |index| &choices[index + 1..]);
                return self.replace(lower).await;
            }
        }
        if choices.is_empty() {
            return Err("no measured context fits this request");
        }
        let index = choices.iter().position(|&c| {
            (current == Some(c) || catalogue.available(self.config.step(c)))
                && self.config.fits(c, &free, current)
        });
        let Some(index) = index else {
            // A rejected first request has no resident to recover in the background.
            self.yielded = current.is_none() && self.last.is_some();
            return Err("no measured preset fits");
        };
        // Releasing the old preset can expose more memory. Only move down
        // from the choice that earned the recovery samples in this decision.
        let choices = &choices[index..];
        let target = choices[0];
        if current == Some(target) {
            return Ok(target);
        }
        let keep = current.filter(|c| choices.contains(c));
        if (self.yielded || keep.is_some()) && !self.recovered(target, previous) {
            return keep.ok_or("waiting for sustained headroom");
        }
        self.recovery = None;
        if current.is_some() {
            self.replace(choices).await
        } else {
            self.load_first(choices, catalogue, free).await
        }
    }

    async fn route(&mut self, demand: &Demand, now: Instant) -> Result<String, &'static str> {
        self.retry_after.retain(|_, until| *until > now);
        match self.choose(demand).await {
            Ok(choice) => {
                self.yielded = false;
                self.failure = None;
                Ok(self.config.step(choice).preset.clone())
            }
            Err(reason) => {
                self.failure = Some(reason);
                Err(reason)
            }
        }
    }

    pub async fn request(&mut self, demand: Demand) -> Result<String, &'static str> {
        let result = self.route(&demand, Instant::now()).await?;
        self.last = Some((demand, Instant::now()));
        Ok(result)
    }

    pub fn completed(&mut self, time: Instant) {
        if let Some((_, last)) = &mut self.last {
            *last = (*last).max(time);
        }
    }

    pub async fn tick(&mut self) -> Result<(), &'static str> {
        self.tick_at(Instant::now()).await
    }

    pub(super) async fn tick_at(&mut self, now: Instant) -> Result<(), &'static str> {
        let Some((demand, time)) = self.last.clone() else {
            return Ok(());
        };
        if now.duration_since(time) >= Duration::from_secs(300) {
            self.release().await?;
            self.last = None;
            self.recovery = None;
            self.failure = None;
            self.yielded = false;
            return Ok(());
        }
        self.route(&demand, now).await.map(|_| ())
    }

    #[cfg(test)]
    pub(super) fn next_retry(&self) -> Option<Instant> {
        self.retry_after.values().copied().min()
    }
}
