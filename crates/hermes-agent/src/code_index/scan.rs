// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Handle-pinned parallel workspace traversal and file indexing for `code_index`.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use hermes_config::pinned_dir::{PinnedDir, PinnedDirOpen, PinnedEntryKind};

use super::pinned_fs::{build_indexed_file, read_bounded_utf8_with_hint, should_skip_dir};
use super::symbols::is_indexable_source_path;
use super::{IndexStats, IndexedFile, Stamp};

const MAX_SCAN_WORKERS: usize = 8;
const FILE_BATCH_SIZE: usize = 16;

pub(super) struct ScanOutcome {
    pub(super) stats: IndexStats,
    pub(super) new_files: Vec<(PathBuf, IndexedFile)>,
}

struct PendingFile {
    name: OsString,
    rel_path: PathBuf,
    len: u64,
    stamp: Option<Stamp>,
}

enum WorkItem {
    Dir {
        parent: Arc<PinnedDir>,
        rel_dir: PathBuf,
        name: OsString,
    },
    FileBatch {
        dir: Arc<PinnedDir>,
        files: Vec<PendingFile>,
    },
}

struct QueueState {
    stack: Vec<WorkItem>,
    active_workers: usize,
}

struct SharedQueue {
    state: Mutex<QueueState>,
    available: Condvar,
    claimed: AtomicUsize,
    stop: AtomicBool,
    max_files: usize,
    max_file_bytes: usize,
}

impl SharedQueue {
    fn new(max_files: usize, max_file_bytes: usize) -> Self {
        Self {
            state: Mutex::new(QueueState {
                stack: Vec::new(),
                active_workers: 0,
            }),
            available: Condvar::new(),
            claimed: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            max_files,
            max_file_bytes,
        }
    }

    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn claim_file_slot(&self) -> bool {
        let ok = self
            .claimed
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < self.max_files).then_some(n + 1)
            })
            .is_ok();
        if !ok {
            self.stop.store(true, Ordering::Relaxed);
        }
        ok
    }

    fn push_initial(&self, items: Vec<WorkItem>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.stack.extend(items);
    }

    fn pop(&self) -> Option<WorkItem> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if self.is_stopped() {
                self.available.notify_all();
                return None;
            }
            if let Some(item) = state.stack.pop() {
                state.active_workers += 1;
                return Some(item);
            }
            if state.active_workers == 0 {
                self.available.notify_all();
                return None;
            }
            state = self
                .available
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn finish_item(&self, spawned: Vec<WorkItem>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.active_workers -= 1;
        if self.is_stopped() {
            state.stack.clear();
            self.available.notify_all();
        } else if !spawned.is_empty() {
            state.stack.extend(spawned);
            self.available.notify_all();
        } else if state.stack.is_empty() && state.active_workers == 0 {
            self.available.notify_all();
        }
    }
}

#[derive(Default)]
struct WorkerOutcome {
    files_read: usize,
    files_indexed: usize,
    symbols_indexed: usize,
    new_files: Vec<(PathBuf, IndexedFile)>,
}

impl WorkerOutcome {
    fn merge(&mut self, other: Self) {
        self.files_read += other.files_read;
        self.files_indexed += other.files_indexed;
        self.symbols_indexed += other.symbols_indexed;
        self.new_files.extend(other.new_files);
    }
}

pub(super) fn scan_workspace(
    root: PinnedDir,
    previous: &HashMap<PathBuf, IndexedFile>,
    max_files: usize,
    max_file_bytes: usize,
) -> ScanOutcome {
    let queue = SharedQueue::new(max_files, max_file_bytes);
    let mut local = WorkerOutcome::default();
    let initial = scan_directory(root, PathBuf::new(), previous, &queue, &mut local);
    if !initial.is_empty() && !queue.is_stopped() {
        queue.push_initial(initial);
        run_workers(&queue, previous, worker_count(max_files), &mut local);
    }
    ScanOutcome {
        stats: IndexStats {
            files_scanned: queue.claimed.load(Ordering::Relaxed),
            files_indexed: local.files_indexed,
            symbols_indexed: local.symbols_indexed,
            files_read: local.files_read,
        },
        new_files: local.new_files,
    }
}

fn worker_count(max_files: usize) -> usize {
    if max_files <= FILE_BATCH_SIZE {
        return 1;
    }
    std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .clamp(1, MAX_SCAN_WORKERS)
}

fn run_workers(
    queue: &SharedQueue,
    previous: &HashMap<PathBuf, IndexedFile>,
    workers: usize,
    local: &mut WorkerOutcome,
) {
    let extra = workers.saturating_sub(1);
    let outcomes = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..extra)
            .map(|_| {
                scope.spawn(|| {
                    let mut out = WorkerOutcome::default();
                    run_worker(queue, previous, &mut out);
                    out
                })
            })
            .collect();
        run_worker(queue, previous, local);
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect::<Vec<_>>()
    });
    for out in outcomes {
        local.merge(out);
    }
}

fn run_worker(
    queue: &SharedQueue,
    previous: &HashMap<PathBuf, IndexedFile>,
    local: &mut WorkerOutcome,
) {
    while let Some(item) = queue.pop() {
        let spawned = match item {
            WorkItem::Dir {
                parent,
                rel_dir,
                name,
            } => open_and_scan_child(&parent, rel_dir, &name, previous, queue, local),
            WorkItem::FileBatch { dir, files } => {
                read_pending_files(&dir, files, queue.max_file_bytes, local);
                Vec::new()
            }
        };
        queue.finish_item(spawned);
    }
}

fn open_and_scan_child(
    parent: &PinnedDir,
    rel_dir: PathBuf,
    name: &OsStr,
    previous: &HashMap<PathBuf, IndexedFile>,
    queue: &SharedQueue,
    local: &mut WorkerOutcome,
) -> Vec<WorkItem> {
    let PinnedDirOpen::Opened(child) = parent.open_child_dir_checked(name) else {
        return Vec::new();
    };
    scan_directory(child, rel_dir, previous, queue, local)
}

struct DirCollector {
    probe: PathBuf,
    child_dirs: Vec<OsString>,
    pending_files: Vec<PendingFile>,
}

impl DirCollector {
    fn new(rel_dir: &Path) -> Self {
        let mut probe = PathBuf::with_capacity(rel_dir.as_os_str().len() + 64);
        probe.push(rel_dir);
        Self {
            probe,
            child_dirs: Vec::new(),
            pending_files: Vec::new(),
        }
    }
}

fn scan_directory(
    dir: PinnedDir,
    rel_dir: PathBuf,
    previous: &HashMap<PathBuf, IndexedFile>,
    queue: &SharedQueue,
    local: &mut WorkerOutcome,
) -> Vec<WorkItem> {
    let entries = dir.list_entries_with_stats().unwrap_or_default();
    let mut collected = DirCollector::new(&rel_dir);

    for entry in entries {
        if queue.is_stopped() || !classify_dir_entry(entry, &mut collected, previous, queue, local)
        {
            break;
        }
    }

    dispatch_dir_work(
        dir,
        rel_dir,
        collected.child_dirs,
        collected.pending_files,
        queue,
        local,
    )
}

fn classify_dir_entry(
    entry: hermes_config::pinned_dir::PinnedEntryStat,
    collected: &mut DirCollector,
    previous: &HashMap<PathBuf, IndexedFile>,
    queue: &SharedQueue,
    local: &mut WorkerOutcome,
) -> bool {
    if entry.kind == PinnedEntryKind::Directory {
        if !should_skip_dir(Path::new(&entry.name)) {
            collected.child_dirs.push(entry.name);
        }
        return true;
    }
    if entry.kind != PinnedEntryKind::RegularFile
        || !is_indexable_source_path(Path::new(&entry.name))
    {
        return true;
    }
    if !queue.claim_file_slot() {
        return false;
    }
    let stamp = entry.modified.map(|modified| Stamp {
        len: entry.len,
        modified,
    });
    collected.probe.push(&entry.name);
    if !try_keep_unchanged(previous, collected.probe.as_path(), stamp, local) {
        collected.pending_files.push(PendingFile {
            name: entry.name,
            rel_path: collected.probe.clone(),
            len: entry.len,
            stamp,
        });
    }
    collected.probe.pop();
    true
}

fn try_keep_unchanged(
    previous: &HashMap<PathBuf, IndexedFile>,
    rel_path: &Path,
    stamp: Option<Stamp>,
    local: &mut WorkerOutcome,
) -> bool {
    let Some(existing) = previous.get(rel_path) else {
        return false;
    };
    if stamp.is_none() || existing.stamp != stamp || !existing.seen.mark_once() {
        return false;
    }
    local.files_indexed += 1;
    local.symbols_indexed += existing.symbols.len();
    true
}

fn dispatch_dir_work(
    dir: PinnedDir,
    rel_dir: PathBuf,
    child_dirs: Vec<OsString>,
    mut pending_files: Vec<PendingFile>,
    queue: &SharedQueue,
    local: &mut WorkerOutcome,
) -> Vec<WorkItem> {
    let offload_files = pending_files.len() > FILE_BATCH_SIZE && queue.max_files > FILE_BATCH_SIZE;
    if child_dirs.is_empty() && !offload_files {
        read_pending_files(&dir, pending_files, queue.max_file_bytes, local);
        return Vec::new();
    }
    let dir = Arc::new(dir);
    let mut spawned = Vec::with_capacity(child_dirs.len() + 4);
    for name in child_dirs {
        let child_rel = rel_dir.join(&name);
        spawned.push(WorkItem::Dir {
            parent: Arc::clone(&dir),
            rel_dir: child_rel,
            name,
        });
    }
    if offload_files {
        while pending_files.len() > FILE_BATCH_SIZE {
            let split_at = pending_files.len() - FILE_BATCH_SIZE;
            let batch = pending_files.split_off(split_at);
            spawned.push(WorkItem::FileBatch {
                dir: Arc::clone(&dir),
                files: batch,
            });
        }
    }
    read_pending_files(&dir, pending_files, queue.max_file_bytes, local);
    spawned
}

fn read_pending_files(
    dir: &PinnedDir,
    files: Vec<PendingFile>,
    max_file_bytes: usize,
    local: &mut WorkerOutcome,
) {
    for pending in files {
        local.files_read += 1;
        if pending.len > max_file_bytes as u64 {
            continue;
        }
        let Some(indexed) = index_from_dir(
            dir,
            &pending.name,
            &pending.rel_path,
            max_file_bytes,
            pending.len,
            pending.stamp,
        ) else {
            continue;
        };
        local.files_indexed += 1;
        local.symbols_indexed += indexed.symbols.len();
        local.new_files.push((pending.rel_path, indexed));
    }
}

fn index_from_dir(
    dir: &PinnedDir,
    name: &OsStr,
    rel_path: &Path,
    max_file_bytes: usize,
    len_hint: u64,
    listing_stamp: Option<Stamp>,
) -> Option<IndexedFile> {
    let file = dir.open_regular_file(name).ok()?;
    let cap_hint = usize::try_from(len_hint).unwrap_or(max_file_bytes);
    let content = read_bounded_utf8_with_hint(file, max_file_bytes, cap_hint)?;
    Some(build_indexed_file(rel_path, content, listing_stamp))
}

#[cfg(test)]
pub(super) fn exercise_missing_child_open(root: &PinnedDir) -> bool {
    let queue = SharedQueue::new(4, 1024);
    let previous = HashMap::new();
    let mut local = WorkerOutcome::default();
    open_and_scan_child(
        root,
        PathBuf::from("missing"),
        OsStr::new("missing"),
        &previous,
        &queue,
        &mut local,
    )
    .is_empty()
}
