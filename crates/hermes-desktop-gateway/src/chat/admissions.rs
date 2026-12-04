//! Prompts recorded before they are accepted. Each prompt's admission is a row in
//! `desktop_admissions.db` in the Hermes home, written before the client is told the prompt was
//! taken, moved to `started` before its turn calls the model and settled before its last event.
//! It is apart from the sessions database, so a long hold on that one (an index rebuild, another
//! process's transaction) neither refuses nor delays a prompt. A gateway that
//! starts again finds what the last one left (see `Chat::claim_admissions`): `queued` prompts
//! run again in order and a `started` one becomes `unknown`, never run twice.
//!
//! One gateway a home records: it holds `desktop_admissions.lock` for its life. Settled rows
//! are kept as receipts for retried submissions for [`KEEP_SECONDS`], at most [`KEEP_RECEIPTS`]
//! of them.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use super::session::Queued;
use crate::attach::StagedImage;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS desktop_admissions (
        admission_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, input_id TEXT,
        canonical INTEGER NOT NULL, sequence INTEGER NOT NULL, text TEXT NOT NULL,
        images TEXT NOT NULL, status TEXT NOT NULL, generation INTEGER,
        updated_at INTEGER NOT NULL);
    CREATE UNIQUE INDEX IF NOT EXISTS desktop_admissions_input
        ON desktop_admissions (session_id, input_id);";

const COLUMNS: &str = "SELECT admission_id, session_id, input_id, canonical, sequence, text, \
                       images, status, generation FROM desktop_admissions";

/// How long a settled admission is kept as a receipt, and how many are kept at most.
pub(super) const KEEP_SECONDS: i64 = 7 * 24 * 60 * 60;
pub(super) const KEEP_RECEIPTS: i64 = 1024;

/// Drops settled rows past [`KEEP_SECONDS`] or [`KEEP_RECEIPTS`].
const PRUNE: &str = "DELETE FROM desktop_admissions
    WHERE status IN ('completed', 'failed', 'unknown')
    AND (updated_at < CAST(strftime('%s', 'now') AS INTEGER) - ?1
        OR admission_id NOT IN (SELECT admission_id FROM desktop_admissions
            WHERE status IN ('completed', 'failed', 'unknown')
            ORDER BY updated_at DESC, rowid DESC LIMIT ?2))";

/// How long a write waits for another connection's lock before the prompt is refused.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The image types a staged image can have (`attach::image_kind`).
const IMAGE_TYPES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/bmp",
];

/// The admissions of the home this gateway owns.
pub(super) struct Admissions {
    db: PathBuf,
    /// Held, so no other gateway records or recovers this home's prompts meanwhile.
    _lock: File,
}

/// An admission as recorded.
pub(super) struct Row {
    pub(super) admission_id: String,
    pub(super) session_id: String,
    pub(super) input_id: Option<String>,
    pub(super) canonical: bool,
    pub(super) sequence: u64,
    pub(super) text: String,
    pub(super) images: Vec<StagedImage>,
    /// `queued`, `started`, `completed`, `failed` or `unknown`.
    pub(super) status: String,
    pub(super) generation: Option<u64>,
}

impl Admissions {
    /// Takes `<home>/desktop_admissions.lock`; refused while another gateway holds it.
    pub(super) fn claim(home: &Path) -> Result<Self, String> {
        let path = home.join("desktop_admissions.lock");
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        lock.try_lock()
            .map_err(|e| format!("cannot lock {}: {e}", path.display()))?;
        Ok(Self {
            db: home.join("desktop_admissions.db"),
            _lock: lock,
        })
    }

    fn with<T>(&self, work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, String> {
        let open = || {
            let db = Connection::open(&self.db)?;
            db.busy_timeout(BUSY_TIMEOUT)?;
            // Each commit reaches the disk before the write returns.
            db.pragma_update(None, "synchronous", "FULL")?;
            db.execute_batch(SCHEMA)?;
            Ok(db)
        };
        open().and_then(|db| work(&db)).map_err(|e| e.to_string())
    }

    /// Records `prompt`, admitted to session `session_id` as its `sequence`th: `started` as
    /// turn `generation` when given, else `queued`.
    pub(super) fn insert(
        &self,
        session_id: &str,
        prompt: &Queued,
        sequence: u64,
        generation: Option<u64>,
    ) -> Result<(), String> {
        let admission = prompt.admission.as_deref();
        let images: Vec<Value> = prompt
            .images
            .iter()
            .map(|image| json!([image.path.to_string_lossy(), image.mime, image.bytes]))
            .collect();
        let status = if generation.is_some() {
            "started"
        } else {
            "queued"
        };
        self.with(|db| {
            db.execute(
                "INSERT INTO desktop_admissions VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, \
                 CAST(strftime('%s', 'now') AS INTEGER))",
                params![
                    prompt.receipt,
                    session_id,
                    admission.and_then(|a| a.input_id.as_deref()),
                    admission.is_some(),
                    sequence as i64,
                    prompt.text,
                    Value::Array(images).to_string(),
                    status,
                    generation.map(|g| g as i64),
                ],
            )
        })
        .map(drop)
    }

    /// Moves a `queued` or `started` admission to `status`, with its turn's `generation` when
    /// given, then prunes the settled ones.
    pub(super) fn set(
        &self,
        receipt: &str,
        status: &str,
        generation: Option<u64>,
    ) -> Result<(), String> {
        self.with(|db| {
            db.execute(
                "UPDATE desktop_admissions SET status = ?2,
                    generation = COALESCE(?3, generation),
                    updated_at = CAST(strftime('%s', 'now') AS INTEGER)
                 WHERE admission_id = ?1 AND status IN ('queued', 'started')",
                params![receipt, status, generation.map(|g| g as i64)],
            )?;
            db.execute(PRUNE, params![KEEP_SECONDS, KEEP_RECEIPTS])
        })
        .map(drop)
    }

    /// The admission session `session_id` recorded for submission `input_id`.
    pub(super) fn find(&self, session_id: &str, input_id: &str) -> Result<Option<Row>, String> {
        self.with(|db| {
            db.query_row(
                &format!("{COLUMNS} WHERE session_id = ?1 AND input_id = ?2"),
                params![session_id, input_id],
                row,
            )
            .optional()
        })
    }

    /// What a gateway that stopped left: each `started` admission becomes `unknown`, the
    /// settled ones are pruned, and the `queued` and `unknown` ones come back in each
    /// session's order.
    pub(super) fn recover(&self) -> Result<Vec<Row>, String> {
        self.with(|db| {
            db.execute(
                "UPDATE desktop_admissions SET status = 'unknown',
                    updated_at = CAST(strftime('%s', 'now') AS INTEGER)
                 WHERE status = 'started'",
                [],
            )?;
            db.execute(PRUNE, params![KEEP_SECONDS, KEEP_RECEIPTS])?;
            let mut rows = db.prepare(&format!(
                "{COLUMNS} WHERE status IN ('queued', 'unknown') ORDER BY session_id, sequence"
            ))?;
            let recovered = rows.query_map([], row)?.collect();
            recovered
        })
    }
}

fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let images: String = row.get(6)?;
    let images = serde_json::from_str::<Vec<(PathBuf, String, usize)>>(&images)
        .unwrap_or_default()
        .into_iter()
        .map(|(path, mime, bytes)| StagedImage {
            path,
            mime: IMAGE_TYPES
                .into_iter()
                .find(|t| *t == mime)
                .unwrap_or("image/png"),
            bytes,
        })
        .collect();
    Ok(Row {
        admission_id: row.get(0)?,
        session_id: row.get(1)?,
        input_id: row.get(2)?,
        canonical: row.get(3)?,
        sequence: row.get::<_, i64>(4)? as u64,
        text: row.get(5)?,
        images,
        status: row.get(7)?,
        generation: row.get::<_, Option<i64>>(8)?.map(|g| g as u64),
    })
}
