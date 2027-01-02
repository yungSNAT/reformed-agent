// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What the sub-agents of one parent spend together. Each reply is added as it arrives, so a
//! sub-agent that fails or times out still counts.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The spend of all sub-agents of one parent, in US dollars.
#[derive(Debug, Default)]
pub(crate) struct SharedSpend(Mutex<Totals>);

#[derive(Debug, Default)]
struct Totals {
    spent: f64,
    charged: f64,
}

impl SharedSpend {
    fn totals(&self) -> MutexGuard<'_, Totals> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the parent has not been charged yet.
    pub(crate) fn uncharged(&self) -> f64 {
        let totals = self.totals();
        totals.spent - totals.charged
    }

    /// Hands over what the parent has not been charged yet, if anything.
    pub(crate) fn take_uncharged(&self) -> Option<f64> {
        let mut totals = self.totals();
        let usd = totals.spent - totals.charged;
        totals.charged = totals.spent;
        (usd > 0.0).then_some(usd)
    }
}

/// One sub-agent's view of the shared spend, from the moment it starts.
#[derive(Debug, Clone)]
pub(crate) struct SpendShare {
    shared: Arc<SharedSpend>,
    at_start: f64,
}

impl SpendShare {
    pub(crate) fn new(shared: &Arc<SharedSpend>) -> Self {
        Self {
            shared: Arc::clone(shared),
            at_start: shared.totals().spent,
        }
    }

    /// Adds a reply's cost. Returns what the other sub-agents have spent since this one, which
    /// has now spent `own` in all, started.
    pub(crate) fn add(&self, usd: f64, own: f64) -> f64 {
        let mut totals = self.shared.totals();
        totals.spent += usd;
        totals.spent - self.at_start - own
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_agents_see_each_others_spend_and_the_parent_is_charged_once() {
        let shared = Arc::new(SharedSpend::default());
        assert_eq!(shared.take_uncharged(), None);

        let first = SpendShare::new(&shared);
        assert_eq!(first.add(1.0, 1.0), 0.0);
        let second = SpendShare::new(&shared);
        assert_eq!(second.add(0.5, 0.5), 0.0, "the first spent before it");
        assert_eq!(first.add(2.0, 3.0), 0.5);
        assert_eq!(second.add(0.25, 0.75), 2.0);

        assert_eq!(shared.uncharged(), 3.75);
        assert_eq!(shared.take_uncharged(), Some(3.75));
        assert_eq!(shared.uncharged(), 0.0);
        assert_eq!(shared.take_uncharged(), None);
        first.add(1.0, 4.0);
        assert_eq!(shared.take_uncharged(), Some(1.0));
    }
}
