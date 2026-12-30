// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// Whether `arg` is PowerShell's parameter `name` (in lower case) or an abbreviation of it,
/// after `-`, `--` or `/`.
pub(super) fn is_powershell_flag(arg: &str, name: &str) -> bool {
    let arg = arg.to_ascii_lowercase();
    arg.strip_prefix("--")
        .or_else(|| arg.strip_prefix(['-', '/']))
        .is_some_and(|flag| !flag.is_empty() && name.starts_with(flag))
}

/// Whether `arg` is PowerShell's `-Command` in full or as `-c`.
pub(super) fn is_powershell_command(arg: &str) -> bool {
    ["-c", "-command", "/c", "/command"]
        .iter()
        .any(|flag| arg.eq_ignore_ascii_case(flag))
}

/// Whether `arg` is PowerShell's `-File` in full or as `-f`.
pub(super) fn is_powershell_file(arg: &str) -> bool {
    ["-f", "-file", "/f", "/file"]
        .iter()
        .any(|flag| arg.eq_ignore_ascii_case(flag))
}

/// Whether PowerShell's words, in lower case, hold `-EncodedCommand`: in a common form
/// anywhere, or in any form before a script.
pub(super) fn has_encoded_command(lower: &[String]) -> bool {
    let common = ["-e", "-ec", "-enc", "-encodedcommand", "/e", "/ec", "/enc"];
    lower.iter().any(|t| common.contains(&t.as_str()))
        || before_script(lower)
            .iter()
            .any(|t| is_powershell_flag(t, "encodedcommand") || is_powershell_flag(t, "ec"))
}

/// PowerShell's words up to the script it runs (`x.ps1`); the ones after it are the script's.
pub(super) fn before_script(words: &[String]) -> &[String] {
    let is_script = |word: &String| word.to_ascii_lowercase().ends_with(".ps1");
    // The first word may be `pwsh.ps1`.
    let script = words.iter().skip(1).position(is_script);
    script.map_or(words, |at| &words[..=at])
}

/// The subcommand of a package manager, past its options, their values and cargo's
/// `+toolchain`. `lower` holds the command's words in lower case, `exe` first.
pub(super) fn package_publish_subcommand<'a>(exe: &str, lower: &'a [String]) -> Option<&'a str> {
    let valued: &[&str] = match exe {
        "cargo" => &["-c", "--config", "-z", "--color", "--manifest-path"],
        "npm" => &[
            "--prefix",
            "-c",
            "--userconfig",
            "--workspace",
            "-w",
            "--access",
            "--tag",
            "--otp",
            "--registry",
        ],
        "pnpm" => &["-c", "--dir", "--filter", "-f"],
        "yarn" => &["--cwd", "--use-yarnrc"],
        _ => &[],
    };
    let mut skip = true;
    lower.iter().map(String::as_str).find(|word| {
        if std::mem::take(&mut skip) {
            return false;
        }
        skip = valued.contains(word);
        !word.starts_with(['-', '+'])
    })
}
