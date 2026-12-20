{
    mod snapshot_ops {
        use std::collections::BTreeSet;
        use std::ffi::OsString;
        use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
        use std::io::{self, ErrorKind, Read};
        #[cfg(unix)]
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        use std::path::{Component, Path, PathBuf};

        use flate2::read::GzDecoder;
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use hermes_core::AgentError;
        #[cfg(windows)]
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        const MAX_SNAPSHOT_ENTRIES: usize = 2_000;
        const MAX_ENTRY_BYTES: u64 = 10 * 1024 * 1024;
        const MAX_TOTAL_EXTRACTED_BYTES: u64 = 64 * 1024 * 1024;
        const MAX_DECOMPRESSED_STREAM_BYTES: u64 = MAX_TOTAL_EXTRACTED_BYTES + 8 * 1024 * 1024;
        const MAX_EXPORT_DEPTH: usize = 32;

        #[derive(Default)]
        struct StagedSnapshot {
            dirs: BTreeSet<PathBuf>,
            files: BTreeSet<PathBuf>,
        }

        #[derive(Default)]
        struct StageState {
            entry_count: usize,
            total_bytes: u64,
            staged: StagedSnapshot,
        }

        struct BoundedReader<R> {
            inner: R,
            read_bytes: u64,
            limit: u64,
        }

        impl<R: Read> Read for BoundedReader<R> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let read = self.inner.read(buf)?;
                self.read_bytes = self.read_bytes.saturating_add(read as u64);
                if self.read_bytes > self.limit {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        "decompressed snapshot stream exceeds maximum size",
                    ));
                }
                Ok(read)
            }
        }

        fn extract_err(err: impl std::fmt::Display) -> AgentError {
            AgentError::Io(format!("Failed to extract archive: {err}"))
        }

        fn skills_dir_err(err: impl std::fmt::Display) -> AgentError {
            AgentError::Io(format!("Failed to create skills dir: {err}"))
        }

        fn is_symlink_or_reparse(meta: &Metadata) -> bool {
            #[cfg(windows)]
            {
                meta.file_type().is_symlink()
                    || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            }
            #[cfg(not(windows))]
            {
                meta.file_type().is_symlink()
            }
        }

        fn create_private_dir(path: &Path, recursive: bool) -> io::Result<()> {
            let mut builder = DirBuilder::new();
            builder.recursive(recursive);
            #[cfg(unix)]
            builder.mode(0o700);
            builder.create(path)
        }

        fn create_private_file(path: &Path) -> io::Result<File> {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            opts.open(path)
        }

        fn open_no_follow_read(path: &Path) -> io::Result<File> {
            let mut opts = OpenOptions::new();
            opts.read(true);
            #[cfg(unix)]
            opts.custom_flags(libc::O_NOFOLLOW);
            opts.open(path)
        }

        fn is_windows_reserved_name(seg: &str) -> bool {
            let stem = seg.split('.').next().unwrap_or(seg).trim_end();
            let upper = stem.to_ascii_uppercase();
            matches!(
                upper.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) || ((upper.starts_with("COM") || upper.starts_with("LPT"))
                && upper.len() == 4
                && upper.as_bytes()[3].is_ascii_digit())
        }

        fn is_safe_segment(seg: &str) -> bool {
            let has_bad_char = seg.chars().any(|c| {
                c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
            });
            if seg.is_empty()
                || matches!(seg, "." | "..")
                || seg.ends_with(['.', ' '])
                || has_bad_char
                || is_windows_reserved_name(seg)
            {
                return false;
            }
            let mut comps = Path::new(seg).components();
            matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
        }

        fn strip_skills_prefix(raw: &str, is_dir: bool) -> Result<&str, AgentError> {
            if raw.is_empty() || raw.starts_with('/') || raw.contains('\\') {
                return Err(extract_err(format!("unsafe archive path '{raw}'")));
            }
            let trimmed = match raw.strip_suffix('/') {
                Some(rest) if is_dir => rest,
                Some(_) => return Err(extract_err(format!("file path ends with slash '{raw}'"))),
                None => raw,
            };
            if trimmed == "skills" {
                return Ok("");
            }
            trimmed.strip_prefix("skills/").ok_or_else(|| {
                extract_err(format!("archive path '{raw}' escapes skills directory"))
            })
        }

        fn validate_snapshot_entry_path(
            raw_bytes: &[u8],
            is_dir: bool,
        ) -> Result<Option<PathBuf>, AgentError> {
            let raw = std::str::from_utf8(raw_bytes)
                .map_err(|_| extract_err("archive entry path is not valid UTF-8"))?;
            let rest = strip_skills_prefix(raw, is_dir)?;
            if rest.is_empty() {
                return if is_dir {
                    Ok(None)
                } else {
                    Err(extract_err("archive entry 'skills' must be a directory"))
                };
            }
            let mut rel = PathBuf::new();
            for seg in rest.split('/') {
                if !is_safe_segment(seg) {
                    return Err(extract_err(format!("unsafe archive path '{raw}'")));
                }
                rel.push(seg);
            }
            Ok(Some(rel))
        }

        fn ensure_real_dir_chain(root: &Path, rel: &Path) -> io::Result<()> {
            let mut current = root.to_path_buf();
            for comp in rel.components() {
                current.push(comp);
                match fs::symlink_metadata(&current) {
                    Ok(meta) if !is_symlink_or_reparse(&meta) && meta.is_dir() => {}
                    Ok(_) => {
                        return Err(io::Error::new(
                            ErrorKind::InvalidInput,
                            format!("refusing non-directory or symlink at {}", current.display()),
                        ));
                    }
                    Err(_) => create_private_dir(&current, false)?,
                }
            }
            Ok(())
        }

        fn check_no_symlink_components(
            root: &Path,
            rel: &Path,
            expect_dir: bool,
        ) -> Result<(), AgentError> {
            let mut current = root.to_path_buf();
            let components: Vec<_> = rel.components().collect();
            for (idx, comp) in components.iter().enumerate() {
                current.push(comp);
                let Ok(meta) = fs::symlink_metadata(&current) else {
                    break;
                };
                let wrong_type = if idx + 1 == components.len() && !expect_dir {
                    !meta.is_file()
                } else {
                    !meta.is_dir()
                };
                if is_symlink_or_reparse(&meta) || wrong_type {
                    return Err(extract_err(format!(
                        "refusing unsafe destination path {}",
                        current.display()
                    )));
                }
            }
            Ok(())
        }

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
                    "snapshot exceeds import size limits",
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
                return Ok(());
            }
            if budget.entries == 0 {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "snapshot exceeds import entry limit",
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
                    "unsupported snapshot path",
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
        }

        fn append_skills_tree<W: io::Write>(
            tar: &mut tar::Builder<W>,
            src_dir: &Path,
            archive_prefix: &Path,
            depth: usize,
            budget: &mut ExportBudget,
        ) -> io::Result<()> {
            if depth >= MAX_EXPORT_DEPTH {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "skills directory nesting exceeds maximum depth",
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

        fn write_skills_archive(skills_dir: &Path, tar_gz: &mut File) -> io::Result<()> {
            let mut tar = tar::Builder::new(GzEncoder::new(tar_gz, Compression::default()));
            tar.follow_symlinks(false);
            tar.append_dir("skills", skills_dir)?;
            let mut budget = ExportBudget {
                entries: MAX_SNAPSHOT_ENTRIES - 1,
                bytes: MAX_TOTAL_EXTRACTED_BYTES,
            };
            append_skills_tree(&mut tar, skills_dir, Path::new("skills"), 0, &mut budget)?;
            tar.into_inner()?.finish().map(|_| ())
        }

        pub(super) fn export_snapshot(
            skills_dir: &Path,
            output: &Path,
        ) -> Result<bool, AgentError> {
            let meta = match fs::symlink_metadata(skills_dir) {
                Ok(meta) => meta,
                Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
                Err(err) => return Err(skills_dir_err(err)),
            };
            if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                return Err(AgentError::Io(format!(
                    "Failed to archive: refusing non-directory or symlinked skills path {}",
                    skills_dir.display()
                )));
            }
            let parent = output
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let mut tmp = tempfile::NamedTempFile::new_in(parent)
                .map_err(|e| AgentError::Io(format!("Failed to create archive: {e}")))?;
            if parent
                .canonicalize()?
                .starts_with(skills_dir.canonicalize()?)
            {
                return Err(AgentError::Io(
                    "Failed to archive: output inside skills directory".into(),
                ));
            }
            write_skills_archive(skills_dir, tmp.as_file_mut())
                .map_err(|err| AgentError::Io(format!("Failed to archive: {err}")))?;
            tmp.persist(output)
                .map_err(|err| AgentError::Io(format!("Failed to publish archive: {err}")))?;
            Ok(true)
        }

        fn prepare_skills_dir(skills_dir: &Path) -> Result<bool, AgentError> {
            if let Ok(meta) = fs::symlink_metadata(skills_dir) {
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    return Err(skills_dir_err(format!(
                        "refusing non-directory or symlinked path {}",
                        skills_dir.display()
                    )));
                }
                return Ok(false);
            }
            create_private_dir(skills_dir, true).map_err(skills_dir_err)?;
            Ok(true)
        }

        fn stage_regular_file<R: Read>(
            entry: &mut tar::Entry<'_, R>,
            stage_root: &Path,
            rel_path: PathBuf,
            state: &mut StageState,
        ) -> Result<(), AgentError> {
            let declared_size = entry.size();
            if declared_size > MAX_ENTRY_BYTES {
                return Err(extract_err(format!(
                    "archive entry exceeds maximum size ({MAX_ENTRY_BYTES} bytes)"
                )));
            }
            let remaining_total = MAX_TOTAL_EXTRACTED_BYTES
                .checked_sub(state.total_bytes)
                .filter(|&rem| declared_size <= rem)
                .ok_or_else(|| {
                    extract_err(format!(
                        "archive exceeds total extracted size limit ({MAX_TOTAL_EXTRACTED_BYTES} bytes)"
                    ))
                })?;
            if let Some(parent) = rel_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                ensure_real_dir_chain(stage_root, parent).map_err(extract_err)?;
            }
            let copy_cap = MAX_ENTRY_BYTES.min(remaining_total);
            let mut out = create_private_file(&stage_root.join(&rel_path)).map_err(extract_err)?;
            let copied = io::copy(&mut entry.take(copy_cap), &mut out).map_err(extract_err)?;
            #[cfg(unix)]
            if entry.header().mode().map_err(extract_err)? & 0o100 != 0 {
                out.set_permissions(fs::Permissions::from_mode(0o700))
                    .map_err(extract_err)?;
            }
            state.total_bytes += copied;
            state.staged.files.insert(rel_path);
            Ok(())
        }

        fn stage_one_entry<R: Read>(
            entry: &mut tar::Entry<'_, R>,
            stage_root: &Path,
            state: &mut StageState,
        ) -> Result<(), AgentError> {
            state.entry_count += 1;
            if state.entry_count > MAX_SNAPSHOT_ENTRIES {
                return Err(extract_err(format!(
                    "archive exceeds maximum entry count ({MAX_SNAPSHOT_ENTRIES})"
                )));
            }
            let entry_type = entry.header().entry_type();
            let is_dir = entry_type.is_dir();
            if !is_dir && !entry_type.is_file() {
                return Err(extract_err(format!(
                    "unsupported archive entry type {:?}",
                    entry_type
                )));
            }
            let Some(rel_path) = validate_snapshot_entry_path(entry.path_bytes().as_ref(), is_dir)?
            else {
                return Ok(());
            };
            if is_dir {
                ensure_real_dir_chain(stage_root, &rel_path).map_err(extract_err)?;
                state.staged.dirs.insert(rel_path);
                return Ok(());
            }
            stage_regular_file(entry, stage_root, rel_path, state)
        }

        fn extract_into_stage(
            tar_gz: File,
            stage_root: &Path,
        ) -> Result<StagedSnapshot, AgentError> {
            let bounded = BoundedReader {
                inner: GzDecoder::new(tar_gz),
                read_bytes: 0,
                limit: MAX_DECOMPRESSED_STREAM_BYTES,
            };
            let mut archive = tar::Archive::new(bounded);
            let mut state = StageState::default();
            for entry in archive.entries().map_err(extract_err)? {
                let mut entry = entry.map_err(extract_err)?;
                stage_one_entry(&mut entry, stage_root, &mut state)?;
            }
            Ok(state.staged)
        }

        fn verify_staged_destinations(
            skills_dir: &Path,
            staged: &StagedSnapshot,
        ) -> Result<(), AgentError> {
            for rel_dir in &staged.dirs {
                check_no_symlink_components(skills_dir, rel_dir, true)?;
            }
            for rel_file in &staged.files {
                check_no_symlink_components(skills_dir, rel_file, false)?;
            }
            Ok(())
        }

        fn commit_staged_snapshot(
            stage_root: &Path,
            skills_dir: &Path,
            staged: &StagedSnapshot,
        ) -> Result<(), AgentError> {
            verify_staged_destinations(skills_dir, staged)?;
            for rel_dir in &staged.dirs {
                ensure_real_dir_chain(skills_dir, rel_dir).map_err(extract_err)?;
            }
            for rel_file in &staged.files {
                if let Some(parent) = rel_file.parent().filter(|p| !p.as_os_str().is_empty()) {
                    ensure_real_dir_chain(skills_dir, parent).map_err(extract_err)?;
                }
                fs::rename(stage_root.join(rel_file), skills_dir.join(rel_file))
                    .map_err(extract_err)?;
            }
            Ok(())
        }

        pub(super) fn import_snapshot(skills_dir: &Path, input: &Path) -> Result<(), AgentError> {
            let tar_gz = File::open(input)
                .map_err(|e| AgentError::Io(format!("Failed to open archive: {e}")))?;
            let created_root = prepare_skills_dir(skills_dir)?;
            let stage_dir = tempfile::Builder::new()
                .prefix(".skills-snapshot-stage-")
                .tempdir_in(skills_dir)
                .map_err(extract_err)?;
            let result = extract_into_stage(tar_gz, stage_dir.path())
                .and_then(|staged| commit_staged_snapshot(stage_dir.path(), skills_dir, &staged));
            drop(stage_dir);
            if result.is_err() && created_root {
                let _ = fs::remove_dir(skills_dir);
            }
            result
        }
    }

    match name.as_deref().unwrap_or("export") {
        "export" => {
            let output = extra.unwrap_or_else(|| {
                format!(
                    "skills-snapshot-{}.tar.gz",
                    jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S")
                )
            });
            println!("Exporting skills snapshot to: {output}");
            let (skills_root, output_path) =
                (skills_dir.clone(), std::path::PathBuf::from(&output));
            let exported = tokio::task::spawn_blocking(move || {
                snapshot_ops::export_snapshot(&skills_root, &output_path)
            })
            .await
            .map_err(std::io::Error::from)??;
            if exported {
                println!("Snapshot exported to: {output}");
            } else {
                println!("No skills directory found.");
            }
        }
        "import" => {
            let input = extra.ok_or_else(|| {
                hermes_core::AgentError::Config(
                    "Missing snapshot path. Usage: hermes skills snapshot import <path>".into(),
                )
            })?;
            println!("Importing skills snapshot from: {input}");
            let (skills_root, input_path) = (skills_dir.clone(), std::path::PathBuf::from(&input));
            tokio::task::spawn_blocking(move || {
                snapshot_ops::import_snapshot(&skills_root, &input_path)
            })
            .await
            .map_err(std::io::Error::from)??;
            println!("Snapshot imported successfully.");
        }
        _ => println!("Usage: hermes skills snapshot export|import [path]"),
    }
}
