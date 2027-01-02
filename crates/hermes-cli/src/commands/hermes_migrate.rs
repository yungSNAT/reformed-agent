// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `migrate`: move a Hermes Agent home into a Reformed home.
//!
//! A dry run unless `--apply`. The Hermes home is only read: links and special
//! files are never followed or copied, `state.db` is opened read-only without
//! creating sidecar files, and no file content is printed. Every write is a new
//! entry, published without replacing anything, and a failed run removes what
//! it created.

mod cron;
mod cron_import;
mod document;
mod mcp;
mod state_db;
#[cfg(test)]
mod tests;

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use hermes_agent::session_persistence::SessionPersistence;
use hermes_core::{AgentError, Message};
use tempfile::NamedTempFile;

use super::hermes_history::{
    add_prepared_to_store, create_private_profile, load_snapshot_messages, new_messages_to_append,
    new_profile_path, write_snapshot, HermesHistorySummary, PreparedSession, SessionImporter,
};

/// Only a named MCP server map needs conversion. Never print file contents.
const FILES: [&str; 3] = ["config.yaml", ".env", "SOUL.md"];
/// Folders copied as trees.
const TREES: [&str; 4] = ["memories", "skills", "plugins", "scripts"];

pub struct MigrateRequest<'a> {
    pub from: &'a Path,
    pub to: &'a Path,
    pub apply: bool,
    pub into_existing: bool,
}

/// One line per item; `failed` means the plan has an error, so `--apply`
/// wrote nothing.
#[derive(Debug, Default)]
pub struct MigrateReport {
    pub lines: Vec<String>,
    pub failed: bool,
}

/// Hermes's own default home: `~/.hermes`, or `%LOCALAPPDATA%\hermes` on
/// Windows, with `HERMES_DATA_DIR_SUFFIX` appended. Never `HERMES_HOME`, which
/// names Reformed's home here.
pub fn default_hermes_home() -> PathBuf {
    let mut name = std::ffi::OsString::from(if cfg!(windows) { "hermes" } else { ".hermes" });
    name.push(std::env::var_os("HERMES_DATA_DIR_SUFFIX").unwrap_or_default());
    #[cfg(windows)]
    let base = std::env::var("LOCALAPPDATA")
        .ok()
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
        .map_or_else(
            || hermes_config::user_home_dir().join("AppData").join("Local"),
            PathBuf::from,
        );
    #[cfg(not(windows))]
    let base = hermes_config::user_home_dir();
    base.join(name)
}

fn refuse(message: String) -> AgentError {
    AgentError::Config(message)
}

/// Plan the migration and, with `apply`, carry it out.
pub fn migrate_hermes(request: &MigrateRequest<'_>) -> Result<MigrateReport, AgentError> {
    let from = fs::canonicalize(request.from)
        .ok()
        .filter(|path| path.is_dir())
        .ok_or_else(|| refuse(format!("No Hermes home at {}", request.from.display())))?;
    let existing = present(request.to);
    if existing && !request.into_existing {
        return Err(refuse(format!(
            "{} already exists; pass --into-existing to add to it without replacing anything",
            request.to.display()
        )));
    }
    let to = if existing {
        fs::canonicalize(request.to)
    } else {
        new_profile_path(request.to)
    }
    .map_err(|error| refuse(format!("Reformed home {}: {error}", request.to.display())))?;
    if existing && !to.is_dir() {
        return Err(refuse(format!("{} is not a folder", request.to.display())));
    }
    if to.starts_with(&from) || from.starts_with(&to) {
        return Err(refuse(
            "The Hermes and Reformed homes must be separate folders, neither inside the other"
                .into(),
        ));
    }
    let header = migration_header(request, existing);
    let plan = Run::new(&from, &to, None).items()?;
    if !request.apply || plan.failed {
        let mut report = with_header(header, plan);
        report.lines.push(if report.failed {
            "Nothing was written: fix the errors above, then run again.".into()
        } else {
            "Dry run: nothing was written. Run again with --apply to migrate.".into()
        });
        return Ok(report);
    }
    apply_migration(&from, &to, existing, header)
}

fn migration_header(request: &MigrateRequest<'_>, existing: bool) -> Vec<String> {
    vec![
        format!("Hermes home: {}", request.from.display()),
        format!(
            "Reformed home: {}{}",
            request.to.display(),
            if existing { " (existing)" } else { " (new)" }
        ),
    ]
}

fn apply_migration(
    from: &Path,
    to: &Path,
    existing: bool,
    header: Vec<String>,
) -> Result<MigrateReport, AgentError> {
    if !existing {
        create_private_profile(to).map_err(write_error)?;
    }
    let mut writer = Writer::default();
    let outcome = Run::new(from, to, Some(&mut writer)).items();
    match outcome {
        Ok(report) if !report.failed => {
            writer.commit_backups();
            #[cfg_attr(not(windows), allow(unused_mut))]
            let mut report = with_header(header, report);
            #[cfg(windows)]
            if existing {
                report
                    .lines
                    .push("Files inherit the existing Reformed home's permissions.".into());
            }
            Ok(report)
        }
        outcome => {
            let mut left = writer.rollback();
            rollback_created_dir(existing, to, &mut left);
            finalize_failed_migration(header, outcome, left)
        }
    }
}

fn rollback_created_dir(existing: bool, to: &Path, left: &mut Vec<PathBuf>) {
    if !existing && fs::remove_dir(to).is_err() {
        left.push(to.to_path_buf());
    }
}

fn finalize_failed_migration(
    header: Vec<String>,
    outcome: Result<MigrateReport, AgentError>,
    left: Vec<PathBuf>,
) -> Result<MigrateReport, AgentError> {
    let cleanup = if left.is_empty() {
        String::new()
    } else {
        format!(
            " {} entries it created could not be removed, first {}",
            left.len(),
            left[0].display()
        )
    };
    let mut report = match outcome {
        Err(error) => return Err(AgentError::Io(format!("{error}.{cleanup}"))),
        Ok(report) => with_header(header, report),
    };
    report.lines.push(format!(
        "Nothing was written: the Hermes home changed during the run.{cleanup}"
    ));
    Ok(report)
}

fn with_header(mut header: Vec<String>, report: MigrateReport) -> MigrateReport {
    header.extend(report.lines);
    MigrateReport {
        lines: header,
        failed: report.failed,
    }
}

fn write_error(error: io::Error) -> AgentError {
    AgentError::Io(format!("Migration write failed: {error}"))
}

/// True unless the path is known to be absent, so an unreadable entry counts
/// as present and is never written over.
fn present(path: &Path) -> bool {
    !matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

enum Source {
    Missing,
    File,
    Dir,
    /// A link, special file or unreadable entry.
    Other,
}

fn source(path: &Path) -> Source {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Source::Missing,
        Ok(meta) if meta.is_file() => Source::File,
        Ok(meta) if meta.is_dir() => Source::Dir,
        _ => Source::Other,
    }
}

/// Opens a regular file without following a link at its last component.
pub(super) fn open_regular(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Every entry this run created or replaced, so a failure restores prior state.
#[derive(Default)]
struct Writer {
    created: Vec<PathBuf>,
    backups: Vec<(PathBuf, PathBuf)>,
}

impl Writer {
    fn mkdir(&mut self, path: &Path) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(path)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(path)?;
        self.created.push(path.to_path_buf());
        Ok(())
    }

    fn copy_file(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let mut input = open_regular(from)?;
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            input.metadata()?.permissions().mode() & 0o111 != 0
        };
        #[cfg(not(unix))]
        let executable = false;
        let mut temp = NamedTempFile::new_in(parent(to)?)?;
        io::copy(&mut input, temp.as_file_mut())?;
        self.publish(temp, to, executable)
    }

    fn write_new(&mut self, bytes: &[u8], to: &Path) -> io::Result<()> {
        let mut temp = NamedTempFile::new_in(parent(to)?)?;
        temp.write_all(bytes)?;
        self.publish(temp, to, false)
    }

    /// Owner-only on Unix (`0700` for an executable), then a no-clobber rename.
    fn publish(&mut self, temp: NamedTempFile, to: &Path, executable: bool) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o700 } else { 0o600 };
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = executable;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(to).map_err(|error| error.error)?;
        self.created.push(to.to_path_buf());
        Ok(())
    }

    /// Hard-links a staged file into place, which fails rather than replace.
    fn link_new(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(from, fs::Permissions::from_mode(0o600))?;
        }
        fs::hard_link(from, to)?;
        self.created.push(to.to_path_buf());
        Ok(())
    }

    /// Replaces an existing regular file atomically after backing it up, or
    /// links a brand-new file into place.
    fn replace_file(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        if present(to) {
            if !matches!(source(to), Source::File) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "target path is not a regular file",
                ));
            }
            let backup_name = format!(
                ".reformed-migrate-backup-{}-{}.tmp",
                std::process::id(),
                self.backups.len()
            );
            let backup = parent(to)?.join(backup_name);
            fs::rename(to, &backup)?;
            self.backups.push((to.to_path_buf(), backup));
        }
        self.link_new(from, to)
    }

    /// Removes temporary backup files once the migration succeeds.
    fn commit_backups(&mut self) {
        for (_, backup) in self.backups.drain(..) {
            let _ = fs::remove_file(backup);
        }
    }

    /// Removes what this run created, newest first, and restores any backed-up
    /// files; returns entries that could not be cleaned up.
    fn rollback(self) -> Vec<PathBuf> {
        let mut left = Vec::new();
        for path in self.created.into_iter().rev() {
            let removed = if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                fs::remove_dir(&path)
            } else {
                fs::remove_file(&path)
            };
            if removed.is_err() {
                left.push(path);
            }
        }
        for (target, backup) in self.backups.into_iter().rev() {
            if fs::rename(&backup, &target).is_err() {
                left.push(backup);
            }
        }
        left
    }
}

fn parent(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
}

/// One pass over the items: a plan without a writer, the migration with one.
struct Run<'a> {
    from: &'a Path,
    to: &'a Path,
    writer: Option<&'a mut Writer>,
    report: MigrateReport,
}

impl<'a> Run<'a> {
    fn new(from: &'a Path, to: &'a Path, writer: Option<&'a mut Writer>) -> Self {
        Self {
            from,
            to,
            writer,
            report: MigrateReport::default(),
        }
    }

    fn line(&mut self, line: String) {
        self.report.lines.push(line);
    }

    fn problem(&mut self, line: String) {
        self.report.failed = true;
        self.report.lines.push(format!("error: {line}"));
    }

    fn copied(&self) -> &'static str {
        if self.writer.is_some() {
            "copied"
        } else {
            "to copy"
        }
    }

    fn items(mut self) -> Result<MigrateReport, AgentError> {
        for name in FILES {
            self.file(name).map_err(write_error)?;
        }
        if present(&self.from.join("mcp_servers.json")) {
            self.line("mcp_servers.json: separate source file skipped. Import server definitions from config.yaml.".into());
        }
        for name in TREES {
            self.tree(name).map_err(write_error)?;
        }
        self.sessions()?;
        self.cron().map_err(write_error)?;
        if present(&self.from.join("auth.json")) {
            self.line("auth.json: not migrated; sign in to each provider again in Reformed".into());
        }
        Ok(self.report)
    }

    fn file(&mut self, name: &str) -> io::Result<()> {
        let to = self.to.join(name);
        match source(&self.from.join(name)) {
            Source::Missing => self.line(format!("{name}: not in the Hermes home")),
            Source::Dir | Source::Other => {
                self.line(format!("{name}: skipped, not a regular file"));
            }
            Source::File if present(&to) => self.line(format!(
                "{name}: skipped, already in the Reformed home and left unchanged"
            )),
            Source::File if name == "config.yaml" => self.config()?,
            Source::File => {
                if let Some(writer) = self.writer.as_deref_mut() {
                    writer.copy_file(&self.from.join(name), &to)?;
                }
                let copied = self.copied();
                self.line(format!("{name}: {copied}"));
            }
        }
        Ok(())
    }

    fn tree(&mut self, name: &str) -> io::Result<()> {
        let to = self.to.join(name);
        match source(&self.from.join(name)) {
            Source::Missing => self.line(format!("{name}/: not in the Hermes home")),
            Source::File | Source::Other => self.line(format!("{name}/: skipped, not a folder")),
            Source::Dir if present(&to) => self.line(format!(
                "{name}/: skipped, already in the Reformed home and left unchanged"
            )),
            Source::Dir => {
                if let Some(writer) = self.writer.as_deref_mut() {
                    writer.mkdir(&to)?;
                }
                let from = self.from.join(name);
                let mut files = 0;
                let mut skipped = Vec::new();
                self.copy_tree(&from, &to, Path::new(name), &mut files, &mut skipped)?;
                let copied = self.copied();
                self.line(format!("{name}/: {copied}, {files} files"));
                for path in skipped {
                    self.line(format!(
                        "  skipped {}: a link or special file",
                        path.display()
                    ));
                }
            }
        }
        Ok(())
    }

    fn copy_tree(
        &mut self,
        from: &Path,
        to: &Path,
        relative: &Path,
        files: &mut usize,
        skipped: &mut Vec<PathBuf>,
    ) -> io::Result<()> {
        let mut entries = fs::read_dir(from)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        entries.sort();
        for name in entries {
            let (from, to, relative) = (from.join(&name), to.join(&name), relative.join(&name));
            match source(&from) {
                Source::Dir => {
                    if let Some(writer) = self.writer.as_deref_mut() {
                        writer.mkdir(&to)?;
                    }
                    self.copy_tree(&from, &to, &relative, files, skipped)?;
                }
                Source::File => {
                    if let Some(writer) = self.writer.as_deref_mut() {
                        writer.copy_file(&from, &to)?;
                    }
                    *files += 1;
                }
                Source::Missing | Source::Other => skipped.push(relative),
            }
        }
        Ok(())
    }

    fn sessions(&mut self) -> Result<(), AgentError> {
        let from = self.from.join("state.db");
        match source(&from) {
            Source::Missing => {
                self.line("state.db: not in the Hermes home".into());
                return Ok(());
            }
            Source::Dir | Source::Other => {
                self.line("state.db: skipped, not a regular file".into());
                return Ok(());
            }
            Source::File => {}
        }
        let has_db = present(&self.to.join("sessions.db"));
        let has_dir = present(&self.to.join("sessions"));
        if has_db && !matches!(source(&self.to.join("sessions.db")), Source::File) {
            self.line(
                "state.db: skipped, sessions.db in the Reformed home is not a regular file".into(),
            );
            return Ok(());
        }
        if has_dir && !matches!(source(&self.to.join("sessions")), Source::Dir) {
            self.line("state.db: skipped, sessions in the Reformed home is not a folder".into());
            return Ok(());
        }
        let conn = match state_db::open(&from) {
            Ok(conn) => conn,
            Err(reason) => {
                self.problem(format!("state.db: {reason}"));
                return Ok(());
            }
        };
        if has_db || has_dir {
            self.merge_existing_sessions(&conn, has_db, has_dir);
        } else {
            self.import_fresh_sessions(&conn);
        }
        Ok(())
    }

    fn import_fresh_sessions(&mut self, conn: &rusqlite::Connection) {
        let read = match self.writer.as_deref_mut() {
            None => {
                let mut importer = SessionImporter::new(None);
                state_db::read(conn, &mut importer).map(|orphans| (importer.summary, orphans))
            }
            Some(writer) => import_sessions(conn, self.to, writer),
        };
        match read {
            Ok((summary, orphans)) => {
                let copied = self.copied();
                self.line(format!(
                    "state.db: {copied} {} sessions with {} active messages; {} inactive or metadata rows left out",
                    summary.sessions, summary.messages, summary.excluded_rows
                ));
                if orphans > 0 {
                    self.line(format!(
                        "  {orphans} message rows belong to no session and are left out"
                    ));
                }
            }
            Err(error) => self.record_state_db_error(error),
        }
    }

    fn merge_existing_sessions(
        &mut self,
        conn: &rusqlite::Connection,
        has_db: bool,
        has_dir: bool,
    ) {
        let plan = match plan_incremental_sessions(conn, self.to, has_db, has_dir) {
            Ok(plan) => plan,
            Err(error) => {
                self.record_state_db_error(error);
                return;
            }
        };
        if let Some(writer) = self.writer.as_deref_mut() {
            if let Err(error) = apply_incremental_sessions(&plan, self.to, has_db, has_dir, writer)
            {
                self.record_state_db_error(error);
                return;
            }
        }
        let verb = if self.writer.is_some() {
            "merged"
        } else {
            "to merge"
        };
        self.line(format!(
            "state.db: {verb} {} new and {} updated sessions ({} unchanged) with {} new active messages; {} inactive or metadata rows left out",
            plan.new_sessions,
            plan.updated_sessions,
            plan.unchanged_sessions,
            plan.added_messages,
            plan.excluded_rows
        ));
        if plan.orphans > 0 {
            self.line(format!(
                "  {} message rows belong to no session and are left out",
                plan.orphans
            ));
        }
    }

    fn record_state_db_error(&mut self, error: AgentError) {
        match error {
            AgentError::Config(reason) => self.problem(format!("state.db: {reason}")),
            error => self.problem(format!("state.db: {error}")),
        }
    }
}

enum SessionPlan {
    New(PreparedSession),
    Update {
        session: PreparedSession,
        merged: Vec<Message>,
    },
    Unchanged,
}

struct MergePlan {
    actions: Vec<SessionPlan>,
    new_sessions: usize,
    updated_sessions: usize,
    unchanged_sessions: usize,
    added_messages: usize,
    excluded_rows: usize,
    orphans: usize,
}

fn existing_session_messages(
    to: &Path,
    has_db: bool,
    has_dir: bool,
    id: &str,
) -> Result<Option<Vec<Message>>, AgentError> {
    if has_db {
        let store = SessionPersistence::new(to);
        if store.has_session(id)? {
            return Ok(Some(store.load_session(id)?));
        }
    }
    if has_dir {
        let snapshot = to.join("sessions").join(format!("{id}.json"));
        if matches!(source(&snapshot), Source::File) {
            return Ok(Some(load_snapshot_messages(&snapshot)?));
        }
    }
    Ok(None)
}

impl MergePlan {
    fn push_session(&mut self, session: PreparedSession, existing: Option<Vec<Message>>) {
        match existing {
            None => {
                self.new_sessions += 1;
                self.added_messages += session.messages.len();
                self.actions.push(SessionPlan::New(session));
            }
            Some(mut existing) => {
                let incoming: Vec<Message> = session
                    .messages
                    .iter()
                    .map(|(msg, _)| msg.clone())
                    .collect();
                let delta = new_messages_to_append(&existing, &incoming);
                if delta.is_empty() {
                    self.unchanged_sessions += 1;
                    self.actions.push(SessionPlan::Unchanged);
                } else {
                    self.updated_sessions += 1;
                    self.added_messages += delta.len();
                    existing.extend_from_slice(delta);
                    self.actions.push(SessionPlan::Update {
                        session,
                        merged: existing,
                    });
                }
            }
        }
    }
}

fn plan_incremental_sessions(
    conn: &rusqlite::Connection,
    to: &Path,
    has_db: bool,
    has_dir: bool,
) -> Result<MergePlan, AgentError> {
    let mut importer = SessionImporter::collect();
    let orphans = state_db::read(conn, &mut importer)?;
    let (prepared, summary) = importer.into_collected();
    let mut plan = MergePlan {
        actions: Vec::with_capacity(prepared.len()),
        new_sessions: 0,
        updated_sessions: 0,
        unchanged_sessions: 0,
        added_messages: 0,
        excluded_rows: summary.excluded_rows,
        orphans,
    };
    for session in prepared {
        let existing = existing_session_messages(to, has_db, has_dir, &session.id)?;
        plan.push_session(session, existing);
    }
    Ok(plan)
}

fn stage_existing_db(to: &Path, stage_dir: &Path) -> Result<(), AgentError> {
    SessionPersistence::new(to).truncate_wal_checkpoint()?;
    let mut src = open_regular(&to.join("sessions.db")).map_err(write_error)?;
    let mut dst = File::create_new(stage_dir.join("sessions.db")).map_err(write_error)?;
    io::copy(&mut src, &mut dst).map_err(write_error)?;
    dst.sync_all().map_err(write_error)
}

fn persist_updated_session(
    store: &SessionPersistence,
    session: &PreparedSession,
    merged: &[Message],
) -> Result<(), AgentError> {
    store.persist_session(
        &session.id,
        merged,
        session.model.as_deref(),
        session.source.as_deref(),
        session.title.as_deref(),
        session.system_prompt.as_deref(),
    )
}

fn write_staged_merge(
    plan: &MergePlan,
    stage_dir: &Path,
    staged_sessions: &Path,
) -> Result<Vec<String>, AgentError> {
    let store = SessionPersistence::new(stage_dir);
    let mut files = Vec::new();
    store.import_sessions(|import| {
        for action in &plan.actions {
            if let SessionPlan::New(session) = action {
                let messages: Vec<Message> = session
                    .messages
                    .iter()
                    .map(|(msg, _)| msg.clone())
                    .collect();
                let name = format!("{}.json", session.id);
                write_snapshot(&staged_sessions.join(&name), session, &messages)?;
                add_prepared_to_store(import, session)?;
                files.push(name);
            }
        }
        Ok(())
    })?;
    for action in &plan.actions {
        if let SessionPlan::Update { session, merged } = action {
            persist_updated_session(&store, session, merged)?;
            let name = format!("{}.json", session.id);
            write_snapshot(&staged_sessions.join(&name), session, merged)?;
            files.push(name);
        }
    }
    store.truncate_wal_checkpoint()?;
    files.sort();
    Ok(files)
}

fn apply_incremental_sessions(
    plan: &MergePlan,
    to: &Path,
    has_db: bool,
    has_dir: bool,
    writer: &mut Writer,
) -> Result<(), AgentError> {
    if plan.new_sessions == 0 && plan.updated_sessions == 0 {
        return Ok(());
    }
    let stage = tempfile::tempdir_in(to).map_err(write_error)?;
    let staged_sessions = stage.path().join("sessions");
    fs::create_dir(&staged_sessions).map_err(write_error)?;
    if has_db {
        stage_existing_db(to, stage.path())?;
    }
    let files = write_staged_merge(plan, stage.path(), &staged_sessions)?;
    writer
        .replace_file(&stage.path().join("sessions.db"), &to.join("sessions.db"))
        .map_err(write_error)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = to.join(format!("sessions.db{suffix}"));
        if matches!(source(&sidecar), Source::File) {
            let _ = fs::remove_file(sidecar);
        }
    }
    let sessions_dir = to.join("sessions");
    if !has_dir {
        writer.mkdir(&sessions_dir).map_err(write_error)?;
    }
    for name in files {
        writer
            .replace_file(&staged_sessions.join(&name), &sessions_dir.join(&name))
            .map_err(write_error)?;
    }
    Ok(())
}

/// Converts the sessions in a staging folder inside the target, then links
/// the database and snapshots into place.
fn import_sessions(
    conn: &rusqlite::Connection,
    to: &Path,
    writer: &mut Writer,
) -> Result<(HermesHistorySummary, usize), AgentError> {
    let stage = tempfile::tempdir_in(to).map_err(write_error)?;
    let staged = stage.path().join("sessions");
    fs::create_dir(&staged).map_err(write_error)?;
    let store = SessionPersistence::new(stage.path());
    let read = store.import_sessions(|import| {
        let mut importer = SessionImporter::new(Some((staged.as_path(), import)));
        let orphans = state_db::read(conn, &mut importer)?;
        Ok((importer.summary, orphans))
    })?;
    writer
        .link_new(store.db_path(), &to.join("sessions.db"))
        .map_err(write_error)?;
    let sessions = to.join("sessions");
    writer.mkdir(&sessions).map_err(write_error)?;
    let mut names = fs::read_dir(&staged)
        .and_then(|entries| {
            entries
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect::<io::Result<Vec<_>>>()
        })
        .map_err(write_error)?;
    names.sort();
    for name in names {
        writer
            .link_new(&staged.join(&name), &sessions.join(&name))
            .map_err(write_error)?;
    }
    Ok(read)
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "hermes_migrate_coverage_gen.rs"]
mod coverage_gen_commands_hermes_migrate;

#[cfg(test)]
mod hermes_migrate_unit_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_migration_resolves_local_app_data_and_fallback() {
        let _lock = crate::test_env_lock::lock();
        let _env =
            crate::test_env_lock::EnvGuard::capture(&["LOCALAPPDATA", "HERMES_DATA_DIR_SUFFIX"]);
        std::env::set_var("HERMES_DATA_DIR_SUFFIX", "-work");
        std::env::set_var("LOCALAPPDATA", r" C:\profile data ");
        assert_eq!(
            default_hermes_home(),
            Path::new(r"C:\profile data\hermes-work")
        );
        std::env::set_var("LOCALAPPDATA", "  ");
        assert_eq!(
            default_hermes_home(),
            hermes_config::user_home_dir().join("AppData/Local/hermes-work")
        );
    }

    #[test]
    fn rollback_and_failed_migration_report_leftover_entries() {
        let dir = tempfile::tempdir().unwrap();
        let non_empty = dir.path().join("to");
        fs::create_dir(&non_empty).unwrap();
        fs::write(non_empty.join("keep"), "x").unwrap();
        let mut left = Vec::new();
        rollback_created_dir(false, &non_empty, &mut left);
        assert_eq!(left, vec![non_empty.clone()]);

        let report = finalize_failed_migration(
            vec!["header".into()],
            Ok(MigrateReport {
                lines: vec!["problem".into()],
                failed: true,
            }),
            left,
        )
        .unwrap();
        assert!(report
            .lines
            .last()
            .unwrap()
            .contains("1 entries it created"));

        let mut run = Run::new(dir.path(), &non_empty, None);
        run.record_state_db_error(AgentError::Io("disk".into()));
        assert!(run.report.failed);
        assert!(run.report.lines.iter().any(|line| line.contains("disk")));
    }

    #[test]
    fn writer_replace_file_rejects_non_file_and_restores_on_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.dat");
        let dst = dir.path().join("dst.dat");
        let folder = dir.path().join("folder");
        fs::write(&src, b"new").unwrap();
        fs::write(&dst, b"old").unwrap();
        fs::create_dir(&folder).unwrap();

        let mut writer = Writer::default();
        assert_eq!(
            writer.replace_file(&src, &folder).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        writer.replace_file(&src, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"new");
        let left = writer.rollback();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(fs::read(&dst).unwrap(), b"old");

        let mut broken = Writer::default();
        broken
            .backups
            .push((dir.path().join("dst.dat"), dir.path().join("missing.tmp")));
        assert_eq!(broken.rollback(), vec![dir.path().join("missing.tmp")]);
    }
}
