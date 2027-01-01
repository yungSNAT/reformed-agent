// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Text of Windows programs that do not write UTF-8 to a pipe.

use tokio::process::Command;
use windows_sys::Win32::Globalization::{GetOEMCP, MultiByteToWideChar};

/// Python writes a pipe in the ANSI code page, and fails on a character it
/// lacks, unless UTF-8 mode is on. A value the user set is kept.
pub(super) fn ask_python_for_utf8(cmd: &mut Command) {
    if std::env::var_os("PYTHONUTF8").is_none() {
        cmd.env("PYTHONUTF8", "1");
    }
}

/// Decodes each line as UTF-8 or, where it is not, in the code page of a new
/// console, which PowerShell and cmd write to a pipe.
pub(super) fn decode(bytes: &[u8]) -> String {
    // SAFETY: the call takes no arguments and only reads a system setting.
    decode_lines(bytes, unsafe { GetOEMCP() })
}

fn decode_lines(bytes: &[u8], code_page: u32) -> String {
    bytes
        .split_inclusive(|byte| *byte == b'\n')
        .map(|line| match std::str::from_utf8(line) {
            Ok(text) => text.to_string(),
            // A UTF-8 character cut off by the end of the output.
            Err(error) if error.error_len().is_none() => lossy(line),
            Err(_) => from_code_page(line, code_page).unwrap_or_else(|| lossy(line)),
        })
        .collect()
}

fn lossy(line: &[u8]) -> String {
    String::from_utf8_lossy(line).into_owned()
}

fn from_code_page(line: &[u8], code_page: u32) -> Option<String> {
    let length = i32::try_from(line.len()).ok()?;
    let convert = |wide: *mut u16, capacity: i32| {
        // SAFETY: `line` holds `length` bytes, and `wide` has room for `capacity`
        // units or is null with a capacity of 0, which only asks for the length.
        let written =
            unsafe { MultiByteToWideChar(code_page, 0, line.as_ptr(), length, wide, capacity) };
        usize::try_from(written).ok().filter(|count| *count > 0)
    };
    let mut wide = vec![0_u16; convert(std::ptr::null_mut(), 0)?];
    let written = convert(wide.as_mut_ptr(), i32::try_from(wide.len()).ok()?)?;
    Some(String::from_utf16_lossy(&wide[..written]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lines_that_are_not_utf8_use_the_code_page() {
        let output = b"caf\xc3\xa9\r\ncaf\x82\r\nplain\n";
        assert_eq!(decode_lines(output, 437), "café\r\ncafé\r\nplain\n");
        assert_eq!(decode_lines(b"\x8a\xbf\x8e\x9a\n", 932), "漢字\n");
        assert_eq!(decode_lines(b"", 437), "");
    }

    #[test]
    fn a_cut_character_or_an_unknown_code_page_gives_a_replacement_character() {
        assert_eq!(decode_lines(b"ok\ncaf\xc3", 437), "ok\ncaf\u{fffd}");
        assert_eq!(decode_lines(b"caf\x82\n", 12345), "caf\u{fffd}\n");
    }
}
