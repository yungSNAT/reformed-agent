// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Reusable-buffer file reading, line matching, and single-scope parallel
//! subtree/file scanning for [`super::LocalSearchBackend`].

use std::fs::OpenOptions;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use regex::Regex;

use super::walk::{
    is_dot_config_dir, read_sorted_entries, scan_content_dir_level, walk_content_dir, EntryFilter,
};
use super::{
    map_parallel_ordered_with, worker_count, CandidateFile, ContentMatches, FileHit, Skipped,
    MAX_SEARCH_DEPTH, MAX_SEARCH_FILE_BYTES,
};

const PARALLEL_FILE_THRESHOLD: usize = 16;
const SCAN_WAVE_SIZE: usize = 2048;
const INITIAL_READ_BUF_BYTES: usize = 32 * 1024;
const MAX_RETAINED_BUF_BYTES: usize = 256 * 1024;
const MAX_MATCH_LINE_CHARS: usize = 500;

#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

fn truncate_match_line(line: &str) -> &str {
    if line.len() <= MAX_MATCH_LINE_CHARS {
        return line;
    }
    line.char_indices()
        .nth(MAX_MATCH_LINE_CHARS)
        .map_or(line, |(idx, _)| &line[..idx])
}

fn scan_lines_no_context(
    content: &str,
    re: &Regex,
    fetch_limit: usize,
    count_all: bool,
) -> (Vec<(usize, String)>, usize) {
    let (mut lines_out, mut count) = (Vec::new(), 0usize);
    for (idx, line) in content.lines().enumerate() {
        if !re.is_match(line) {
            continue;
        }
        count += 1;
        if lines_out.len() < fetch_limit {
            lines_out.push((idx + 1, truncate_match_line(line).to_owned()));
        } else if !count_all {
            break;
        }
    }
    (lines_out, count)
}

pub(super) fn scan_lines_with_context(
    content: &str,
    re: &Regex,
    context: usize,
    fetch_limit: usize,
    count_all: bool,
) -> (Vec<(usize, String)>, usize) {
    let lines: Vec<&str> = content.lines().collect();
    let (mut lines_out, mut next, mut count) = (Vec::new(), 0usize, 0usize);
    for (hit, line) in lines.iter().enumerate() {
        if !re.is_match(line) {
            continue;
        }
        count += 1;
        if lines_out.len() == fetch_limit {
            continue;
        }
        let start = next.max(hit.saturating_sub(context));
        let end = (hit + 1).saturating_add(context).min(lines.len());
        for (index, text) in lines.iter().enumerate().take(end).skip(start) {
            lines_out.push((index + 1, truncate_match_line(text).to_owned()));
            if lines_out.len() == fetch_limit {
                break;
            }
        }
        next = end;
        if !count_all && lines_out.len() == fetch_limit {
            break;
        }
    }
    (lines_out, count)
}

fn scan_file_lines(
    path: &Path,
    content: &str,
    re: &Regex,
    context: usize,
    fetch_limit: usize,
    count_all: bool,
) -> Option<FileHit> {
    let (lines, count) = if context == 0 {
        scan_lines_no_context(content, re, fetch_limit, count_all)
    } else {
        scan_lines_with_context(content, re, context, fetch_limit, count_all)
    };
    (count > 0).then(|| FileHit {
        file: path.to_string_lossy().into_owned(),
        lines,
        count,
    })
}

pub(super) fn read_regular_into_buf_nofollow_bounded(
    path: &Path,
    max_bytes: usize,
    buf: &mut Vec<u8>,
) -> bool {
    if buf.capacity() > MAX_RETAINED_BUF_BYTES {
        *buf = Vec::with_capacity(INITIAL_READ_BUF_BYTES);
    }
    buf.clear();
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let Ok((file, meta)) = opts.open(path).and_then(|f| f.metadata().map(|m| (f, m))) else {
        return false;
    };
    #[cfg(windows)]
    let is_reparse = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    #[cfg(not(windows))]
    let is_reparse = false;
    if is_reparse || !meta.is_file() || meta.len() > max_bytes as u64 {
        return false;
    }
    let limit = (max_bytes as u64).saturating_add(1);
    file.take(limit).read_to_end(buf).is_ok() && buf.len() <= max_bytes
}

pub(super) struct ScanSpec<'a> {
    pub(super) re: &'a Regex,
    pub(super) prefilter: Option<&'a Regex>,
    pub(super) context: usize,
    pub(super) limit: usize,
    pub(super) count_all: bool,
}

pub(super) fn scan_path_into_hit(
    real: &Path,
    display_fn: impl FnOnce() -> PathBuf,
    spec: &ScanSpec<'_>,
    buf: &mut Vec<u8>,
) -> Option<FileHit> {
    if !read_regular_into_buf_nofollow_bounded(real, MAX_SEARCH_FILE_BYTES, buf) {
        return None;
    }
    let Ok(content) = std::str::from_utf8(buf) else {
        return None;
    };
    if spec.prefilter.is_some_and(|pf| !pf.is_match(content)) {
        return None;
    }
    let display = display_fn();
    scan_file_lines(
        &display,
        content,
        spec.re,
        spec.context,
        spec.limit,
        spec.count_all,
    )
}

struct SubtreeScanState<'a> {
    dir_buf: PathBuf,
    real_buf: PathBuf,
    read_buf: &'a mut Vec<u8>,
    hits: Vec<FileHit>,
    matched_rows: usize,
    skipped: Skipped,
}

fn scan_subtree_file(
    st: &mut SubtreeScanState<'_>,
    file_name: &std::ffi::OsStr,
    file_len: u64,
    spec: &ScanSpec<'_>,
) {
    if file_len > MAX_SEARCH_FILE_BYTES as u64 {
        st.skipped.large_files += 1;
        return;
    }
    st.real_buf.push(file_name);
    let sub_spec = ScanSpec {
        limit: spec.limit - st.matched_rows,
        ..*spec
    };
    if let Some(hit) = scan_path_into_hit(
        &st.real_buf,
        || st.dir_buf.join(file_name),
        &sub_spec,
        st.read_buf,
    ) {
        st.matched_rows += hit.lines.len();
        st.hits.push(hit);
    }
    st.real_buf.pop();
}

fn walk_and_scan_subtree(
    st: &mut SubtreeScanState<'_>,
    file_glob: Option<&Regex>,
    filter: &EntryFilter<'_>,
    spec: &ScanSpec<'_>,
    depth: u32,
) {
    if depth >= MAX_SEARCH_DEPTH || st.matched_rows >= spec.limit {
        return;
    }
    let parent_dot_config = is_dot_config_dir(&st.real_buf);
    for entry in read_sorted_entries(&st.real_buf, true, true) {
        if st.matched_rows >= spec.limit {
            break;
        }
        let name = entry.file_name.to_str().unwrap_or("");
        let Some(is_dir) = entry.unlinked_is_dir else {
            st.skipped.links += 1;
            continue;
        };
        if !filter.allowed(
            &st.real_buf,
            &entry.file_name,
            name,
            is_dir,
            parent_dot_config,
        ) {
            st.skipped.protected += 1;
            continue;
        }
        if is_dir {
            st.dir_buf.push(&entry.file_name);
            st.real_buf.push(&entry.file_name);
            walk_and_scan_subtree(st, file_glob, filter, spec, depth + 1);
            st.real_buf.pop();
            st.dir_buf.pop();
        } else if file_glob.is_none_or(|glob| glob.is_match(name)) {
            scan_subtree_file(st, &entry.file_name, entry.file_len, spec);
        }
    }
}

fn scan_wave_worker(
    wave: &[CandidateFile],
    spec: &ScanSpec<'_>,
    next: &AtomicUsize,
    stop_at: &AtomicUsize,
) -> Vec<(usize, FileHit)> {
    let (mut buf, mut local) = (Vec::with_capacity(INITIAL_READ_BUF_BYTES), Vec::new());
    loop {
        let start = next.fetch_add(4, Ordering::Relaxed);
        let cap = stop_at.load(Ordering::Acquire);
        if start >= cap {
            break;
        }
        for (offset, cand) in wave[start..(start + 4).min(cap)].iter().enumerate() {
            let idx = start + offset;
            if idx >= stop_at.load(Ordering::Acquire) {
                break;
            }
            if let Some(hit) =
                scan_path_into_hit(&cand.real, || cand.display.clone(), spec, &mut buf)
            {
                if hit.lines.len() >= spec.limit {
                    stop_at.fetch_min(idx + 1, Ordering::AcqRel);
                }
                local.push((idx, hit));
            }
        }
    }
    local
}

fn scan_wave_parallel(wave: &[CandidateFile], spec: &ScanSpec<'_>) -> Vec<(usize, FileHit)> {
    let (next, stop_at) = (AtomicUsize::new(0), AtomicUsize::new(wave.len()));
    let threads = worker_count((wave.len() / 4).max(2));
    let mut hits: Vec<(usize, FileHit)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let (next, stop_at) = (&next, &stop_at);
                scope.spawn(move || scan_wave_worker(wave, spec, next, stop_at))
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });
    hits.sort_unstable_by_key(|(idx, _)| *idx);
    hits
}

pub(super) fn scan_candidates_chunked(
    candidates: &[CandidateFile],
    spec_base: &ScanSpec<'_>,
    fetch_limit: usize,
    found: &mut ContentMatches,
    wave_size: usize,
) {
    if candidates.len() <= PARALLEL_FILE_THRESHOLD {
        let mut buf = Vec::with_capacity(INITIAL_READ_BUF_BYTES);
        for cand in candidates {
            if found.matches.len() >= fetch_limit {
                break;
            }
            let spec = ScanSpec {
                limit: fetch_limit - found.matches.len(),
                ..*spec_base
            };
            if let Some(hit) =
                scan_path_into_hit(&cand.real, || cand.display.clone(), &spec, &mut buf)
            {
                found.merge_hit(hit, fetch_limit);
            }
        }
        return;
    }
    for wave in candidates.chunks(wave_size) {
        if found.matches.len() >= fetch_limit {
            break;
        }
        let spec = ScanSpec {
            limit: fetch_limit - found.matches.len(),
            ..*spec_base
        };
        for (_, hit) in scan_wave_parallel(wave, &spec) {
            found.merge_hit(hit, fetch_limit);
            if found.matches.len() >= fetch_limit {
                break;
            }
        }
    }
}

pub(super) struct SearchQuery<'a> {
    pub(super) re: &'a Regex,
    pub(super) prefilter: Option<&'a Regex>,
    pub(super) file_glob: Option<&'a Regex>,
    pub(super) context: usize,
    pub(super) fetch_limit: usize,
    pub(super) filter: &'a EntryFilter<'a>,
}

fn scan_subdirs_parallel(
    subdirs: &[(PathBuf, PathBuf)],
    q: &SearchQuery<'_>,
    spec: &ScanSpec<'_>,
    depth: u32,
    found: &mut ContentMatches,
) {
    let parts = map_parallel_ordered_with(
        subdirs,
        || Vec::with_capacity(INITIAL_READ_BUF_BYTES),
        |read_buf, (sub_dir, sub_real)| {
            let mut st = SubtreeScanState {
                dir_buf: sub_dir.clone(),
                real_buf: sub_real.clone(),
                read_buf,
                hits: Vec::new(),
                matched_rows: 0,
                skipped: Skipped::default(),
            };
            walk_and_scan_subtree(&mut st, q.file_glob, q.filter, spec, depth);
            (st.hits, st.skipped)
        },
    );
    for (hits, skipped) in parts {
        if found.matches.len() >= q.fetch_limit {
            break;
        }
        found.skipped.merge(skipped);
        for hit in hits {
            found.merge_hit(hit, q.fetch_limit);
            if found.matches.len() >= q.fetch_limit {
                break;
            }
        }
    }
}

fn walk_subdirs_into(
    subdirs: &[(PathBuf, PathBuf)],
    q: &SearchQuery<'_>,
    depth: u32,
    cands: &mut Vec<CandidateFile>,
    skipped: &mut Skipped,
) {
    for (sub_dir, sub_real) in subdirs {
        walk_content_dir(
            sub_dir,
            sub_real,
            q.file_glob,
            q.filter,
            depth,
            cands,
            skipped,
        );
    }
}

pub(super) fn search_content_sync(
    q: &SearchQuery<'_>,
    dir: &Path,
    real: &Path,
    found: &mut ContentMatches,
    start_depth: u32,
) {
    if found.matches.len() >= q.fetch_limit || start_depth >= MAX_SEARCH_DEPTH {
        return;
    }
    let (mut cands, mut subdirs, mut skipped) = (Vec::new(), Vec::new(), Skipped::default());
    scan_content_dir_level(
        dir,
        real,
        q.file_glob,
        q.filter,
        &mut cands,
        &mut subdirs,
        &mut skipped,
    );
    found.skipped.merge(skipped);
    let spec = ScanSpec {
        re: q.re,
        prefilter: q.prefilter,
        context: q.context,
        limit: q.fetch_limit - found.matches.len(),
        count_all: found.count_all,
    };
    let sequential = subdirs.len() < 2 || start_depth + 1 >= MAX_SEARCH_DEPTH;
    if sequential {
        walk_subdirs_into(&subdirs, q, start_depth + 1, &mut cands, &mut found.skipped);
    }
    scan_candidates_chunked(&cands, &spec, q.fetch_limit, found, SCAN_WAVE_SIZE);
    if !sequential && found.matches.len() < q.fetch_limit {
        let rem = ScanSpec {
            limit: q.fetch_limit - found.matches.len(),
            ..spec
        };
        scan_subdirs_parallel(&subdirs, q, &rem, start_depth + 1, found);
    }
}
