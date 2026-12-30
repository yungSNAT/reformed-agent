// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Keep a prompt across a restart when the sessions database cannot save it before the model runs,
//! and put back the prompts a restart left waiting.

use std::path::PathBuf;
use std::sync::Arc;

use hermes_agent::SessionPersistence;
use hermes_core::Message;
use rusqlite::params;
use sha2::{Digest, Sha256};

use super::defaults::TurnModelConfig;
use super::{
    with_images, with_markers, Admission, Admissions, Chat, Queued, Row, StagedImage, Turn,
    NO_CONNECTION,
};

/// The image types a staged image can have (`attach::image_kind`).
const IMAGE_TYPES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/bmp",
];

/// What the model gets once the prompt is `kept`: its words and images. The session keeps the
/// words, also when an image can no longer be read.
pub(super) async fn model_content(
    kept: Result<(), String>,
    text: String,
    images: Vec<StagedImage>,
) -> Result<String, String> {
    kept?;
    if images.is_empty() {
        return Ok(text);
    }
    tokio::task::spawn_blocking(move || with_images(text, &images))
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
}

impl Admission {
    /// The admission recorded as `row` before a restart.
    pub(super) fn recovered(chat: &Chat, row: &Row) -> Self {
        let (id, input) = (row.admission_id.clone(), row.input_id.clone());
        let mut admission = Self::new(chat, id, input, row.text.clone());
        admission.sequence = row.sequence;
        admission.generation = row.generation.unwrap_or_default();
        admission
    }
}

impl Queued {
    /// The prompt recorded as `row`, waiting again after a restart.
    pub(super) fn recovered(row: Row, admission: Option<Admission>) -> Self {
        Self {
            owner: NO_CONNECTION,
            allow_workspace_instructions: false,
            text: row.text,
            images: row.images.unwrap_or_default(),
            admission: admission.map(Box::new),
            receipt: row.admission_id,
            turn_config: Box::new(TurnModelConfig {
                model: row.model,
                reasoning_effort: row.reasoning_effort,
                settings_revision: row.settings_revision,
            }),
        }
    }
}

/// The images a row records, or `None` when they cannot be read back.
pub(super) fn recorded_images(saved: &str) -> Option<Vec<StagedImage>> {
    let images: Vec<(PathBuf, String, usize)> = serde_json::from_str(saved).ok()?;
    let known = |(path, mime, bytes)| {
        let mime = IMAGE_TYPES.into_iter().find(|t| *t == mime)?;
        Some(StagedImage { path, mime, bytes })
    };
    images.into_iter().map(known).collect()
}

impl Admissions {
    /// Only a running turn can leave a recovery marker. Only a restart can consume it.
    pub(super) fn set_prompt_base(&self, receipt: &str, base: Option<&str>) -> Result<(), String> {
        let status = if base.is_some() { "started" } else { "unknown" };
        let changed = self.with(|db| {
            db.execute(
                "UPDATE desktop_admissions SET prompt_base = ?2
                 WHERE admission_id = ?1 AND status = ?3",
                params![receipt, base, status],
            )
        })?;
        if changed != 1 {
            return Err("the admission changed during prompt recovery".into());
        }
        Ok(())
    }
}

fn prompt_digest(prior: &[Message], text: &str) -> Result<String, String> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, &(prior, text)).map_err(|e| e.to_string())?;
    Ok(format!("{:x}", hash.finalize()))
}

impl Turn {
    /// If a prompt write failed or is still blocked, leave its place in the independent
    /// admissions journal before asking the model. The normal save needs no extra write.
    pub(super) async fn mark_unsaved_prompt(
        &self,
        transcript: Arc<Vec<Message>>,
    ) -> Result<(), String> {
        let Some(store) = self.chat.admissions.get().cloned() else {
            return Ok(());
        };
        let receipt = self.receipt.clone();
        tokio::task::spawn_blocking(move || {
            let (prompt, prior) = transcript.split_last().ok_or("missing prompt")?;
            let base = prompt_digest(prior, prompt.content.as_deref().ok_or("empty prompt")?)?;
            store.set_prompt_base(&receipt, Some(&base))
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

impl Chat {
    /// Puts back the prompt of a turn that a restart cut short before it was saved.
    pub(super) fn recover_unsaved(&self, store: &Admissions, row: &Row) {
        if let ("unknown", Some(base)) = (row.status.as_str(), row.prompt_base.as_deref()) {
            if let Err(error) = self.recover_prompt(store, row, base) {
                tracing::warn!("could not recover a desktop prompt: {error}");
            }
        }
    }

    /// Recover only the missing write. A delayed save, a reply or an edit changes the
    /// digest, even when two consecutive prompts have exactly the same words.
    fn recover_prompt(&self, store: &Admissions, row: &Row, base: &str) -> Result<(), String> {
        let sessions = SessionPersistence::new(&self.home);
        let id = &row.session_id;
        let prior = sessions
            .load_local_session(id)
            .map_err(|e| e.to_string())?
            .ok_or("session not found")?;
        let text = match row.images.as_deref() {
            Some([]) => row.text.clone(),
            Some(images) => with_markers(row.text.clone(), images),
            None => return Err("the prompt attachments could not be read".into()),
        };
        if prompt_digest(&prior, &text)? == base {
            sessions
                .recover_local_prompt(id, prior, text, row.model.as_deref())
                .map_err(|e| e.to_string())?;
        }
        store.set_prompt_base(&row.admission_id, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_includes_the_prior_rows_and_the_exact_prompt() {
        let prior = [Message::user("again"), Message::assistant("one")];
        let text = "héron\n\"two\"";
        let expected = serde_json::to_string(&(&prior, text)).unwrap();
        let marker = prompt_digest(&prior, text).unwrap();
        assert_eq!(marker, crate::chat::admissions::digest(&expected));
        assert_ne!(marker, prompt_digest(&prior, "again").unwrap());
        assert_ne!(marker, prompt_digest(&prior[..1], text).unwrap());
    }
}
