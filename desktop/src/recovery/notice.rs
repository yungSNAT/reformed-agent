// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What the notice above the chat says about earlier messages.

/// What the gateway reported about a recorded turn, kept until the user dismisses it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct RecoveryNotice {
    pub(super) message: String,
    /// The interrupted prompt as the gateway holds it, for display only.
    pub(super) prompt: Option<String>,
    /// A finished reply the gateway could not save.
    pub(super) reply: Option<String>,
}

impl RecoveryNotice {
    fn lines(&self) -> Vec<String> {
        let labelled = |label: &str, text: Option<&str>| {
            text.filter(|text| !text.is_empty())
                .map(|text| format!("{label}{text}"))
        };
        let prompt = labelled("Your message: ", self.prompt.as_deref());
        let reply = labelled("Reply: ", self.reply.as_deref());
        [Some(self.message.clone()), prompt, reply]
            .into_iter()
            .flatten()
            .collect()
    }
}

/// What the page shows for `notices`, oldest first. It has room for 5 lines and the ledger can add 1,
/// so all but the newest share the first line, which keeps its line breaks.
pub(super) fn lines(notices: &[RecoveryNotice]) -> Vec<String> {
    let Some((newest, earlier)) = notices.split_last() else {
        return Vec::new();
    };
    let earlier: Vec<_> = earlier.iter().flat_map(RecoveryNotice::lines).collect();
    let earlier = (!earlier.is_empty()).then(|| earlier.join("\n"));
    earlier.into_iter().chain(newest.lines()).collect()
}
