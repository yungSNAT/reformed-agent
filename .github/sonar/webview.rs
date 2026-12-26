// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Validate the WebView's Node LCOV before passing it to the scanner.
use std::fs;
use std::io::{BufRead, Write};
use std::path::Path;

use crate::Result;

const APP: &str = "desktop/ui/app.js";

pub(super) fn prepare(input: impl BufRead, output: impl Write, root: &Path) -> Result<()> {
    let source = root.join(APP);
    if !source.is_file() || source.canonicalize()? != source {
        return Err("missing WebView source or unexpected link".into());
    }
    validate(input, output, fs::read_to_string(source)?.lines().count())
}

fn validate(input: impl BufRead, mut output: impl Write, lines: usize) -> Result<()> {
    let mut records = input.lines();
    let mut header = records.next().transpose()?;
    if header.as_deref() == Some("TN:") {
        header = records.next().transpose()?;
    }
    if header.as_deref().and_then(|s| s.strip_prefix("SF:")) != Some(APP) {
        return Err("unexpected WebView coverage source".into());
    }
    writeln!(output, "SF:{APP}")?;
    let mut last = 0;
    let mut hit = false;
    while let Some(record) = records.next() {
        let record = record?;
        if let Some(data) = record.strip_prefix("DA:") {
            let (line, count) = data.split_once(',').ok_or("malformed WebView DA")?;
            let line: usize = line.parse()?;
            let count: u64 = count.parse()?;
            if line != last + 1 || line > lines {
                return Err("invalid WebView coverage line".into());
            }
            writeln!(output, "DA:{line},{count}")?;
            last = line;
            hit |= count > 0;
        } else if let Some(data) = record.strip_prefix("BRDA:") {
            let mut fields = data.splitn(4, ',');
            let mut number =
                || -> Result<u32> { Ok(fields.next().ok_or("short WebView BRDA")?.parse()?) };
            let (line, block, branch, taken) = (number()?, number()?, number()?, number()?);
            if line == 0 || line as usize > lines {
                return Err("invalid WebView branch line".into());
            }
            writeln!(output, "BRDA:{line},{block},{branch},{taken}")?;
        } else if record == "end_of_record" {
            if last != lines || !hit || records.next().is_some() {
                return Err("incomplete or multiple WebView reports".into());
            }
            writeln!(output, "end_of_record")?;
            output.flush()?;
            return Ok(());
        } else if record.starts_with("SF:") {
            return Err("multiple WebView sources".into());
        }
    }
    Err("unterminated WebView coverage".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "SF:desktop/ui/app.js\n";

    #[test]
    fn keeps_only_measured_lines_and_branches_including_misses() {
        let data = "BRDA:2,3,4,0\nBRDA:1,0,0,7\nDA:1,7\nDA:2,0\n";
        let input = format!("TN:\n{HEADER}FN:1,unused\n{data}LH:999\nend_of_record\n");
        let mut out = Vec::new();
        validate(input.as_bytes(), &mut out, 2).unwrap();
        assert_eq!(out, format!("{HEADER}{data}end_of_record\n").as_bytes());
    }

    #[test]
    fn rejects_unrelated_sources_and_partial_or_empty_reports() {
        for input in [
            "",
            "SF:crates/example.rs\nDA:1,1\nend_of_record\n",
            "SF:desktop\\ui\\app.js\nDA:1,1\nend_of_record\n",
            "SF:desktop/ui/../ui/app.js\nDA:1,1\nend_of_record\n",
            "SF:desktop/ui/app.js\nDA:1,1\n",
        ] {
            assert!(validate(input.as_bytes(), &mut Vec::new(), 1).is_err());
        }
        for rows in [
            "",
            "DA:1,0",
            "DA:2,1",
            "DA:1,1\nDA:1,1",
            "DA:1,1\nDA:2,1",
            "DA:1,1\nSF:other.js",
            "DA:1,1\nend_of_record\nSF:desktop/ui/app.js\nDA:1,1",
            "DA:1",
            "DA:1,1,extra",
            "DA:1,1\nBRDA:0,1,1,0",
            "DA:1,1\nBRDA:2,1,1,0",
            "DA:1,1\nBRDA:1,1,1",
            "DA:1,1\nBRDA:1,1,1,-",
            "DA:1,1\nBRDA:1,1,1,1,extra",
        ] {
            let input = format!("{HEADER}{rows}\nend_of_record\n");
            assert!(
                validate(input.as_bytes(), &mut Vec::new(), 1).is_err(),
                "{rows}"
            );
        }
    }

    #[test]
    fn requires_the_whole_checked_out_script() {
        let root = fs::canonicalize(".").unwrap();
        let mut input = HEADER.to_owned();
        for (i, _) in fs::read_to_string(root.join(APP))
            .unwrap()
            .lines()
            .enumerate()
        {
            input.push_str(&format!("DA:{},1\n", i + 1));
        }
        input.push_str("end_of_record\n");
        let mut out = Vec::new();
        prepare(input.as_bytes(), &mut out, &root).unwrap();
        assert_eq!(out, input.as_bytes());
        assert!(prepare(input.as_bytes(), &mut out, &root.join(".github")).is_err());
        assert!(validate(input.as_bytes(), &mut out, usize::MAX).is_err());
    }
}
