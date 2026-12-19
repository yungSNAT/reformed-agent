//! Accept the line records from one Linux cargo-llvm-cov report.
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Component, Path};

fn source<'a>(name: &'a str, root: &Path) -> Result<&'a str, &'static str> {
    let path = name
        .strip_prefix("/home/runner/work/reformed-agent/reformed-agent/")
        .unwrap_or(name);
    let file = Path::new(path);
    if !(path.starts_with("crates/") || path.starts_with(".github/sonar/"))
        || !path.ends_with(".rs")
        || path.contains(['\\', '\r', '\0'])
        || file
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("unexpected source path in Rust coverage");
    }
    let full = root.join(file);
    if !full.is_file() || full.canonicalize().as_deref().ok() != Some(full.as_path()) {
        return Err("coverage does not match the checked-out Rust sources");
    }
    Ok(path)
}

fn prepare(
    input: impl BufRead,
    mut output: impl Write,
    root: &Path,
    required: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut in_file = false;
    let mut last = 0;
    let mut hits = false;
    let mut applies = false;
    for line in input.lines() {
        let line = line?;
        if let Some(name) = line.strip_prefix("SF:") {
            if in_file {
                return Err("missing end_of_record".into());
            }
            let file = source(name, root)?;
            applies = file.starts_with(required);
            writeln!(output, "SF:{file}")?;
            in_file = true;
            last = 0;
        } else if let Some(data) = line.strip_prefix("DA:") {
            let (line, count) = data.split_once(',').ok_or("malformed DA record")?;
            let line: u32 = line.parse()?;
            let count: u64 = count.parse()?;
            if !in_file || line <= last {
                return Err("invalid Rust coverage line".into());
            }
            writeln!(output, "DA:{line},{count}")?;
            last = line;
            hits |= applies && count > 0;
        } else if line == "end_of_record" {
            if !in_file {
                return Err("unexpected end_of_record".into());
            }
            writeln!(output, "end_of_record")?;
            in_file = false;
        }
    }
    if in_file || !hits {
        return Err("incomplete Rust coverage or no executed lines".into());
    }
    output.flush()?;
    Ok(())
}

pub(super) fn read() -> Result<(), Box<dyn std::error::Error>> {
    let root = fs::canonicalize(env::args_os().nth(2).ok_or("missing checkout")?)?;
    let report = File::open(env::args_os().nth(3).ok_or("missing LCOV file")?)?;
    if !report.metadata()?.is_file() || report.metadata()?.len() > 128 * 1024 * 1024 {
        return Err("unexpected coverage file".into());
    }
    prepare(
        BufReader::new(report),
        BufWriter::new(io::stdout().lock()),
        &root,
        match env::args().nth(4).as_deref() {
            Some("reader") => ".github/sonar/",
            Some("workspace") | None => "crates/",
            _ => return Err("unknown report scope".into()),
        },
    )
}

/// Removes each whole record whose path is in `listed`, the NUL-separated
/// files that the base changed after the head branched. Pull request coverage
/// measures the merge, so these records do not describe the head's sources.
fn drop_listed(report: impl BufRead, mut output: impl Write, listed: &str) -> io::Result<()> {
    let mut keep = true;
    for line in report.lines() {
        let line = line?;
        if let Some(name) = line.strip_prefix("SF:") {
            let path = name
                .strip_prefix("/home/runner/work/reformed-agent/reformed-agent/")
                .unwrap_or(name);
            keep = !listed.split('\0').any(|s| s == path);
        }
        if keep {
            writeln!(output, "{line}")?;
        }
        keep |= line == "end_of_record";
    }
    output.flush()
}

pub(super) fn drop_changed() -> Result<(), Box<dyn std::error::Error>> {
    let (Some(report), Some(listed)) = (env::args_os().nth(2), env::args_os().nth(3)) else {
        return Err("expected an LCOV file and a list of changed files".into());
    };
    let report = File::open(report)?;
    let file = report.metadata()?;
    if !file.is_file() || file.len() > 128 * 1024 * 1024 {
        return Err("unexpected coverage file".into());
    }
    let listed = fs::read_to_string(listed)?;
    drop_listed(
        BufReader::new(report),
        BufWriter::new(io::stdout().lock()),
        &listed,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = ".github/sonar/report.rs";

    fn check(text: &str) -> Result<String, Box<dyn std::error::Error>> {
        let mut out = Vec::new();
        prepare(
            text.as_bytes(),
            &mut out,
            &fs::canonicalize(".")?,
            ".github/sonar/",
        )?;
        Ok(String::from_utf8(out)?)
    }

    #[test]
    fn maps_runner_paths_and_keeps_missed_lines() {
        let relative = format!("SF:{FILE}\nDA:1,2\nDA:2,0\nend_of_record\n");
        let absolute =
            relative.replace("SF:", "SF:/home/runner/work/reformed-agent/reformed-agent/");
        assert_eq!(check(&absolute).unwrap(), relative);
        assert_eq!(check(&relative).unwrap(), relative);
    }

    #[test]
    fn reader_hits_cannot_hide_an_empty_workspace() {
        let root = fs::canonicalize(".").unwrap();
        let reader = format!("SF:{FILE}\nDA:1,2\nend_of_record\n");
        let workspace = "SF:crates/hermes-core/src/lib.rs\nDA:1,0\nend_of_record\n";
        for report in [reader.clone(), format!("{workspace}{reader}")] {
            assert!(prepare(report.as_bytes(), io::sink(), &root, "crates/").is_err());
        }
        let covered = workspace.replace("DA:1,0", "DA:1,1");
        prepare(covered.as_bytes(), io::sink(), &root, "crates/").unwrap();
    }

    #[test]
    fn refuses_empty_truncated_and_malformed_reports() {
        for data in [
            "",
            "DA:1,0\n",
            "DA:1\n",
            "DA:0,1\n",
            "DA:2,1\nDA:1,1\n",
            "DA:1,-1\n",
        ] {
            assert!(check(&format!("SF:{FILE}\n{data}end_of_record\n")).is_err());
        }
        assert!(check("").is_err());
        assert!(check(&format!("SF:{FILE}\nDA:1,2\n")).is_err());
        assert!(check(&format!("SF:{FILE}\nSF:{FILE}\nDA:1,1\nend_of_record")).is_err());
        assert!(check("DA:1,2\nend_of_record").is_err());
        assert!(check("end_of_record").is_err());
    }

    #[test]
    fn rejects_unmapped_and_escaping_sources() {
        for bad in [
            "crates/missing.rs",
            "/tmp/unrelated.rs",
            "crates/../../outside.rs",
            "crates/Cargo.toml",
        ] {
            assert!(check(&format!("SF:{bad}\nDA:1,1\nend_of_record")).is_err());
        }
    }

    const LIB: &str = "crates/hermes-core/src/lib.rs";

    /// Runs the drop pass and validation as the workflow chains them.
    fn chain(text: &str, listed: &str, root: &Path, required: &str) -> Result<String, String> {
        let mut kept = Vec::new();
        drop_listed(text.as_bytes(), &mut kept, listed).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        prepare(&kept[..], &mut out, root, required).map_err(|e| e.to_string())?;
        Ok(String::from_utf8(out).unwrap())
    }

    fn here() -> std::path::PathBuf {
        fs::canonicalize(".").unwrap()
    }

    #[test]
    fn drops_whole_listed_records_and_keeps_their_neighbours() {
        let before = format!("SF:{FILE}\nDA:1,2\nDA:2,0\nend_of_record\n");
        let after = "SF:.github/sonar/main.rs\nDA:3,1\nend_of_record\n";
        let added = "SF:/home/runner/work/reformed-agent/reformed-agent/crates/missing.rs\nDA:3,4\nend_of_record\n";
        let changed = format!("SF:{LIB}\nDA:7,1\nend_of_record\n");
        let report = format!("{before}{added}{after}{changed}");
        let listed = format!("crates/missing.rs\0{LIB}\0");
        let mut kept = Vec::new();
        drop_listed(report.as_bytes(), &mut kept, &listed).unwrap();
        assert_eq!(String::from_utf8(kept).unwrap(), format!("{before}{after}"));
        let result = chain(&report, &listed, &here(), ".github/sonar/");
        assert_eq!(result.unwrap(), format!("{before}{after}"));
    }

    #[test]
    fn a_truncated_listed_record_cannot_hide_its_neighbours() {
        let next = format!("SF:{FILE}\nDA:1,1\nend_of_record\n");
        let listed = "crates/missing.rs";
        let report = format!("SF:{listed}\nDA:1,1\n{next}");
        let mut kept = Vec::new();
        drop_listed(report.as_bytes(), &mut kept, listed).unwrap();
        assert_eq!(String::from_utf8(kept).unwrap(), next);
        let stray = format!("SF:{listed}\nDA:1,1\nend_of_record\nDA:2,1\n{next}");
        let error = chain(&stray, listed, &here(), ".github/sonar/");
        assert_eq!(error.unwrap_err(), "invalid Rust coverage line");
    }

    #[test]
    fn unlisted_missing_and_unsafe_sources_still_fail() {
        let listed = "crates/other.rs\0crates/missing\0";
        let missing = format!(
            "SF:crates/missing.rs\nDA:1,1\nend_of_record\nSF:{FILE}\nDA:1,1\nend_of_record\n"
        );
        let error = chain(&missing, listed, &here(), ".github/sonar/");
        assert_eq!(
            error.unwrap_err(),
            "coverage does not match the checked-out Rust sources"
        );
        for bad in [
            "/tmp/unrelated.rs",
            "crates/../../outside.rs",
            "crates\\other.rs",
            "crates/Cargo.toml",
        ] {
            let error = chain(
                &format!("SF:{bad}\nDA:1,1\nend_of_record\n"),
                listed,
                &here(),
                "crates/",
            );
            assert_eq!(
                error.unwrap_err(),
                "unexpected source path in Rust coverage"
            );
        }
    }

    #[test]
    fn dropped_records_cannot_satisfy_the_required_scope() {
        let report = format!("SF:{LIB}\nDA:1,1\nend_of_record\nSF:{FILE}\nDA:1,2\nend_of_record\n");
        assert!(chain(&report, "", &here(), "crates/").is_ok());
        let error = chain(&report, LIB, &here(), "crates/");
        assert_eq!(
            error.unwrap_err(),
            "incomplete Rust coverage or no executed lines"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unlisted_symlinked_sources_still_fail() {
        use std::os::unix::fs::symlink;
        let root = env::temp_dir().join(format!("sonar-report-{}", std::process::id()));
        fs::create_dir_all(root.join("crates/real")).unwrap();
        fs::write(root.join("crates/real/a.rs"), "").unwrap();
        symlink("real/a.rs", root.join("crates/file.rs")).unwrap();
        symlink("real/gone.rs", root.join("crates/dangling.rs")).unwrap();
        symlink("real", root.join("crates/dir")).unwrap();
        let root = fs::canonicalize(&root).unwrap();
        for path in ["crates/file.rs", "crates/dangling.rs", "crates/dir/a.rs"] {
            let report = format!("SF:{path}\nDA:1,1\nend_of_record\n");
            let error = chain(&report, "crates/other.rs", &root, "crates/");
            assert_eq!(
                error.unwrap_err(),
                "coverage does not match the checked-out Rust sources"
            );
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
