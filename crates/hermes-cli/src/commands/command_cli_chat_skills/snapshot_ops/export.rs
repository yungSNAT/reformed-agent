//! Build a size-limited tar stream from a skills directory.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::Path;

use flate2::write::GzEncoder;
use flate2::Compression;

use super::{
    is_safe_segment, is_symlink_or_reparse, open_no_follow_read, BoundedWriter,
    MAX_DECOMPRESSED_STREAM_BYTES, MAX_ENTRY_BYTES, MAX_SNAPSHOT_DEPTH, MAX_SNAPSHOT_ENTRIES,
    MAX_TOTAL_EXTRACTED_BYTES,
};

fn append_regular_file<W: io::Write>(
    tar: &mut tar::Builder<W>,
    child_src: &Path,
    child_arc: &Path,
    remaining: &mut u64,
) -> io::Result<()> {
    let mut file = open_no_follow_read(child_src)?;
    let size = file.metadata()?.len();
    if size > MAX_ENTRY_BYTES || size > *remaining {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "{} exceeds the snapshot size limits ({MAX_ENTRY_BYTES} bytes per file, \
                 {MAX_TOTAL_EXTRACTED_BYTES} bytes in total)",
                child_src.display()
            ),
        ));
    }
    *remaining -= size;
    tar.append_file(child_arc, &mut file)
}

fn append_tree_entry<W: io::Write>(
    tar: &mut tar::Builder<W>,
    child_src: &Path,
    child_arc: &Path,
    depth: usize,
    budget: &mut ExportBudget,
) -> io::Result<()> {
    let meta = fs::symlink_metadata(child_src)?;
    if is_symlink_or_reparse(&meta) || (!meta.is_dir() && !meta.is_file()) {
        budget.skipped += 1;
        return Ok(());
    }
    if budget.entries == 0 {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("snapshot exceeds import entry limit ({MAX_SNAPSHOT_ENTRIES} entries)"),
        ));
    }
    budget.entries -= 1;
    if !child_src
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_safe_segment)
    {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("unsupported snapshot path {}", child_src.display()),
        ));
    }
    if meta.is_dir() {
        tar.append_dir(child_arc, child_src)?;
        return append_skills_tree(tar, child_src, child_arc, depth + 1, budget);
    }
    append_regular_file(tar, child_src, child_arc, &mut budget.bytes)
}

struct ExportBudget {
    entries: usize,
    bytes: u64,
    skipped: usize,
}

fn append_skills_tree<W: io::Write>(
    tar: &mut tar::Builder<W>,
    src_dir: &Path,
    archive_prefix: &Path,
    depth: usize,
    budget: &mut ExportBudget,
) -> io::Result<()> {
    if depth >= MAX_SNAPSHOT_DEPTH {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "skills directory nesting exceeds maximum depth ({MAX_SNAPSHOT_DEPTH} levels) at {}",
                src_dir.display()
            ),
        ));
    }
    let mut names: Vec<OsString> = fs::read_dir(src_dir)?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<io::Result<_>>()?;
    names.sort();
    for name in names {
        let (src, arc) = (src_dir.join(&name), archive_prefix.join(&name));
        append_tree_entry(tar, &src, &arc, depth, budget)?;
    }
    Ok(())
}

pub(super) fn write_skills_archive(skills_dir: &Path, tar_gz: &mut File) -> io::Result<usize> {
    let mut tar = tar::Builder::new(BoundedWriter {
        inner: GzEncoder::new(tar_gz, Compression::default()),
        remaining: MAX_DECOMPRESSED_STREAM_BYTES,
    });
    tar.follow_symlinks(false);
    // Import accepts regular files only; tar would otherwise write files with holes as GNU sparse.
    tar.sparse(false);
    tar.append_dir("skills", skills_dir)?;
    let mut budget = ExportBudget {
        entries: MAX_SNAPSHOT_ENTRIES - 1,
        bytes: MAX_TOTAL_EXTRACTED_BYTES,
        skipped: 0,
    };
    append_skills_tree(&mut tar, skills_dir, Path::new("skills"), 0, &mut budget)?;
    tar.into_inner()?.inner.finish()?;
    Ok(budget.skipped)
}
