//! The shell that runs POSIX scripts, which Windows has only through Git for
//! Windows or MSYS2, and the Windows `PATH` parsing that finds it.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// The shell to start for a POSIX script: `unix_shell`, or on Windows the full
/// path of the `sh.exe` (else `bash.exe`) that `PATH` leads to. A standard Git
/// for Windows install puts only its `cmd` folder on `PATH`, which has none.
pub fn posix_shell(unix_shell: &str) -> io::Result<String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    posix_shell_in(
        unix_shell,
        &path.to_string_lossy(),
        cfg!(windows).then_some(';'),
        Path::is_file,
    )
}

fn posix_shell_in(
    unix_shell: &str,
    path: &str,
    windows_sep: Option<char>,
    is_file: fn(&Path) -> bool,
) -> io::Result<String> {
    if windows_sep.is_none() {
        return Ok(unix_shell.to_string());
    }
    let env = BTreeMap::from([("PATH".to_string(), path.to_string())]);
    find_windows_shell("sh", &env, windows_sep, is_file).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "no `sh` found. Install Git for Windows (https://git-scm.com/downloads/win), \
             or add the folder that has sh.exe to PATH, then restart Reformed Agent",
        )
    })
}

/// Finds a Windows shell binary (`bash.exe` or `sh.exe`) from `PATH`,
/// skipping relative, UNC, `System32` (WSL), and `WindowsApps` entries.
fn find_windows_shell(
    lang: &str,
    env: &BTreeMap<String, String>,
    sep: Option<char>,
    is_file: fn(&Path) -> bool,
) -> Option<String> {
    let (sep, path_key) = sep.zip(find_path_key(env, true))?;
    let names: &[&str] = if lang == "sh" {
        &["sh.exe", "bash.exe"]
    } else {
        &["bash.exe"]
    };
    let safe_dirs: Vec<Cow<'_, str>> = split_path_entries(&env[&path_key], sep)
        .into_iter()
        .map(unquote_path_entry)
        .filter(|e| {
            is_local_absolute_path(e)
                && !has_path_segment_ci(e, "System32")
                && !has_path_segment_ci(e, "WindowsApps")
        })
        .collect();
    names.iter().find_map(|name| {
        safe_dirs
            .iter()
            .find_map(|d| {
                let exe = Path::new(d.as_ref()).join(name);
                is_file(&exe).then(|| exe.to_string_lossy().into_owned())
            })
            .or_else(|| {
                safe_dirs
                    .iter()
                    .find_map(|d| find_git_sibling_shell(Path::new(d.as_ref()), name, is_file))
            })
    })
}

/// The Windows shell binary for `lang` that `PATH` leads to, else
/// `default_interpreter`, as when `sep` is `None` (not Windows).
pub fn resolve_windows_shell_or_default(
    lang: &str,
    default_interpreter: &str,
    env: &BTreeMap<String, String>,
    sep: Option<char>,
    is_file: fn(&Path) -> bool,
) -> String {
    find_windows_shell(lang, env, sep, is_file).unwrap_or_else(|| default_interpreter.to_string())
}

fn find_git_sibling_shell(dir: &Path, shell: &str, is_file: fn(&Path) -> bool) -> Option<String> {
    if !last_path_segment(&dir.to_string_lossy()).eq_ignore_ascii_case("cmd")
        || !is_file(&dir.join("git.exe"))
    {
        return None;
    }
    let root = dir.parent()?;
    [&["bin"][..], &["usr", "bin"][..]]
        .into_iter()
        .find_map(|rel| {
            let exe = join_segments(root, rel).join(shell);
            is_file(&exe).then(|| exe.to_string_lossy().into_owned())
        })
}

/// Git Bash's reading of an MSYS path (`/tmp/x`, `/c/x`), or `None` for any other path. Built on
/// every platform so its tests run everywhere; only Windows uses it.
pub fn git_bash_path(candidate: &str) -> Option<PathBuf> {
    if let Some(rest) = candidate
        .strip_prefix("/tmp")
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
    {
        return Some(std::env::temp_dir().join(rest.trim_start_matches('/')));
    }
    let (drive, rest) = candidate
        .strip_prefix('/')
        .and_then(|path| path.split_at_checked(1))
        .filter(|(drive, rest)| {
            drive.as_bytes()[0].is_ascii_alphabetic() && (rest.is_empty() || rest.starts_with('/'))
        })?;
    Some(PathBuf::from(format!(
        "{}:/{}",
        drive.to_ascii_uppercase(),
        rest.trim_start_matches('/')
    )))
}

/// A path as a tool call names it, for this machine's file system. On Windows
/// the terminal tool runs Git Bash, so a file tool must read `/tmp/x`, `/c/x`
/// and `~\x` as that shell does; Windows would look for them on the current
/// drive or in a folder named `~`. Other paths stay as they are.
pub fn host_path(path: &str) -> Cow<'_, str> {
    host_path_on(path, cfg!(windows))
}

fn host_path_on(path: &str, windows: bool) -> Cow<'_, str> {
    if !windows {
        return Cow::Borrowed(path);
    }
    if let Some(rest) = path.strip_prefix(r"~\") {
        return Cow::Owned(format!("~/{rest}"));
    }
    git_bash_path(path).map_or(Cow::Borrowed(path), |found| {
        Cow::Owned(found.to_string_lossy().into_owned())
    })
}

/// A `PATH` entry without the quotes Windows allows around one.
pub fn unquote_path_entry(entry: &str) -> Cow<'_, str> {
    if entry.contains('"') {
        Cow::Owned(entry.replace('"', ""))
    } else {
        Cow::Borrowed(entry)
    }
}

/// Splits a `PATH` value at each `sep` outside quotes.
pub fn split_path_entries(path: &str, sep: char) -> Vec<&str> {
    let mut entries = Vec::new();
    let mut in_quotes = false;
    let mut start = 0;
    for (idx, ch) in path.char_indices() {
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch == sep && !in_quotes {
            entries.push(&path[start..idx]);
            start = idx + ch.len_utf8();
        }
    }
    entries.push(&path[start..]);
    entries
}

fn is_local_absolute_path_with(raw: &str, allow_posix_root: bool) -> bool {
    let raw = unquote_path_entry(raw);
    match raw.as_bytes() {
        [] | [b'\\' | b'/', b'\\' | b'/', ..] => false,
        [d, b':', b'\\' | b'/', ..] if d.is_ascii_alphabetic() => true,
        [b'/', ..] => allow_posix_root,
        _ => false,
    }
}

/// Whether `raw` is an absolute path on this machine, so neither relative nor
/// UNC. A POSIX root counts except on Windows.
pub fn is_local_absolute_path(raw: &str) -> bool {
    is_local_absolute_path_with(raw, cfg!(not(windows)))
}

/// Whether a folder in `raw` is named `needle`, ignoring case.
pub fn has_path_segment_ci(raw: &str, needle: &str) -> bool {
    unquote_path_entry(raw)
        .split(['\\', '/'])
        .any(|seg| seg.eq_ignore_ascii_case(needle))
}

/// The last name in `raw`, whichever slash it uses.
pub fn last_path_segment(raw: &str) -> &str {
    raw.trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
}

/// `root` with each of `segments` joined to it.
pub fn join_segments(root: &Path, segments: &[&str]) -> PathBuf {
    segments
        .iter()
        .fold(root.to_path_buf(), |acc, seg| acc.join(seg))
}

/// The key that holds `PATH` in `env`, whatever its case if `case_insensitive`.
pub fn find_path_key(env: &BTreeMap<String, String>, case_insensitive: bool) -> Option<String> {
    if env.contains_key("PATH") {
        return Some("PATH".to_string());
    }
    if case_insensitive {
        return env
            .keys()
            .find(|key| key.eq_ignore_ascii_case("PATH"))
            .cloned();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, b"fixture").expect("touch");
    }

    fn find_sh(path: &str) -> io::Result<String> {
        posix_shell_in("/unused", path, Some(';'), Path::is_file)
    }

    #[test]
    fn git_bash_paths_name_the_drive_or_the_temporary_directory() {
        let temp = std::env::temp_dir();
        assert_eq!(git_bash_path("/tmp/x.sh"), Some(temp.join("x.sh")));
        assert_eq!(git_bash_path("/tmp"), Some(temp.join("")));
        assert_eq!(
            git_bash_path("/c/Users/me/x.sh"),
            Some(PathBuf::from("C:/Users/me/x.sh"))
        );
        assert_eq!(git_bash_path("/d"), Some(PathBuf::from("D:/")));
        for other in ["/tmpx", "/cd/x", "/1/x", "/", "c/x", ""] {
            assert_eq!(git_bash_path(other), None, "{other}");
        }
    }

    #[test]
    fn tool_paths_follow_git_bash_only_on_windows() {
        let temp = std::env::temp_dir().join("x.sh");
        for (path, windows) in [
            ("/tmp/x.sh", temp.to_str().expect("UTF-8 temp dir")),
            ("/c/Users/me", "C:/Users/me"),
            (r"~\notes\a.txt", r"~/notes\a.txt"),
            ("~/a.txt", "~/a.txt"),
            ("~", "~"),
            (r"C:\a.txt", r"C:\a.txt"),
            ("src/a.txt", "src/a.txt"),
        ] {
            assert_eq!(host_path_on(path, true), windows);
            assert_eq!(host_path_on(path, false), path);
            assert_eq!(host_path(path), host_path_on(path, cfg!(windows)));
        }
    }

    #[test]
    fn posix_shell_is_beside_the_git_folder_that_the_installer_puts_on_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let git = tmp.path().join("Git");
        let cmd = git.join("cmd");
        touch(&cmd.join("git.exe"));
        let path = format!(
            "{};{}",
            tmp.path().join("System32").display(),
            cmd.display()
        );

        // `bin` starts the shell with Git's own tools on its PATH.
        for rel in [&["usr", "bin", "sh.exe"][..], &["bin", "sh.exe"][..]] {
            let sh = join_segments(&git, rel);
            touch(&sh);
            assert_eq!(Path::new(&find_sh(&path).unwrap()), sh);
        }

        // A shell on PATH itself comes first, and `sh.exe` before `bash.exe`.
        let msys = tmp.path().join("msys64");
        let path = format!("{path};{}", msys.display());
        touch(&msys.join("bash.exe"));
        assert_eq!(
            Path::new(&find_sh(&path).unwrap()),
            git.join("bin").join("sh.exe")
        );
        touch(&msys.join("sh.exe"));
        assert_eq!(Path::new(&find_sh(&path).unwrap()), msys.join("sh.exe"));
    }

    #[test]
    fn a_missing_posix_shell_says_what_to_install() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for ignored in ["System32", "WindowsApps"] {
            touch(&tmp.path().join(ignored).join("bash.exe"));
        }
        let path = format!(
            "{0}/System32;{0}/WindowsApps;relative",
            tmp.path().display()
        );
        let err = find_sh(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(err.to_string().contains("Install Git for Windows"), "{err}");

        let unsafe_err =
            posix_shell_in("sh", r"relative;\\server\share\bin", Some(';'), |_| true).unwrap_err();
        assert_eq!(unsafe_err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn only_windows_looks_for_the_posix_shell() {
        assert_eq!(
            posix_shell_in("/bin/bash", "", None, |_| true).unwrap(),
            "/bin/bash"
        );
        let shell = posix_shell("/bin/bash").unwrap();
        #[cfg(windows)]
        {
            assert!(is_local_absolute_path(&shell), "{shell}");
            assert!(Path::new(&shell).is_file(), "{shell}");
        }
        #[cfg(not(windows))]
        assert_eq!(shell, "/bin/bash");
    }

    #[test]
    fn path_predicates_and_key_lookup_enforce_local_absolute_boundaries() {
        for bad in [
            "",
            r"\\s\s\G",
            "//s/s/G",
            r"/\s\s\G",
            r"\/s\s\G",
            r"\\?\UNC\s\s",
            r"/\?\UNC\s\s",
            "rel/g",
            "C:rel",
            "1:\\G",
            "C:",
        ] {
            assert!(!is_local_absolute_path(bad), "{bad}");
        }
        assert!(is_local_absolute_path(r"C:\Program Files\Git"));
        assert!(is_local_absolute_path("\"C:/Program Files/Git\""));
        assert_eq!(is_local_absolute_path("/usr/bin"), cfg!(not(windows)));
        assert!(is_local_absolute_path_with("/usr/bin", true));
        assert!(!is_local_absolute_path_with("/usr/bin", false));
        assert!(!is_local_absolute_path_with("//s/s/G", true));
        assert!(!is_local_absolute_path_with(r"/\s\s\G", true));
        assert!(!is_local_absolute_path_with("1:\\G", true));
        assert!(has_path_segment_ci(r"C:\Windows\SYSTEM32", "System32"));
        assert!(!has_path_segment_ci(r"C:\MyWindowsApps\Git", "WindowsApps"));
        assert_eq!(last_path_segment("C:\\Git\\cmd\\"), "cmd");
        let mut env = BTreeMap::new();
        assert_eq!(find_path_key(&env, true), None);
        env.insert("Path".into(), "a".into());
        assert_eq!(find_path_key(&env, false), None);
        assert_eq!(find_path_key(&env, true).as_deref(), Some("Path"));
        env.insert("PATH".into(), "b".into());
        assert_eq!(find_path_key(&env, false).as_deref(), Some("PATH"));
    }

    #[test]
    fn find_git_sibling_shell_requires_both_cmd_segment_and_git_exe() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();

        let fake_cmd = join_segments(root, &["fake", "cmd"]);
        let fake_bash = join_segments(root, &["fake", "usr", "bin", "bash.exe"]);
        std::fs::create_dir_all(&fake_cmd).expect("fake cmd");
        touch(&fake_bash);
        assert_eq!(
            find_git_sibling_shell(&fake_cmd, "bash.exe", Path::is_file),
            None
        );

        let non_cmd = join_segments(root, &["other", "tools"]);
        let other_bash = join_segments(root, &["other", "bin", "bash.exe"]);
        touch(&non_cmd.join("git.exe"));
        touch(&other_bash);
        assert_eq!(
            find_git_sibling_shell(&non_cmd, "bash.exe", Path::is_file),
            None
        );

        let real_cmd = join_segments(root, &["real", "cmd"]);
        let real_bash = join_segments(root, &["real", "bin", "bash.exe"]);
        touch(&real_cmd.join("git.exe"));
        touch(&real_bash);
        assert_eq!(
            find_git_sibling_shell(&real_cmd, "bash.exe", Path::is_file).as_deref(),
            Some(real_bash.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn windows_path_parsing_respects_quoted_semicolons_for_shell_lookup() {
        assert_eq!(
            split_path_entries("\"C:\\Dev;Tools\\Git\\cmd\";C:\\Other", ';'),
            vec!["\"C:\\Dev;Tools\\Git\\cmd\"", "C:\\Other"]
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let semi = tmp.path().join("Dev;Tools");
        let git_cmd = join_segments(&semi, &["Git", "cmd"]);
        let git_bash = join_segments(&semi, &["Git", "usr", "bin", "bash.exe"]);
        let untouched = semi.join("Other");
        touch(&git_cmd.join("git.exe"));
        touch(&git_bash);
        std::fs::create_dir_all(&untouched).expect("untouched");
        let shell_env = BTreeMap::from([(
            "Path".into(),
            format!("\"{}\";\"{}\"", untouched.display(), git_cmd.display()),
        )]);
        assert_eq!(
            resolve_windows_shell_or_default("bash", "bash", &shell_env, Some(';'), Path::is_file),
            git_bash.to_string_lossy()
        );
    }

    #[test]
    fn shell_lookup_searches_past_a_lossy_non_unicode_path_entry() {
        let tmp = tempfile::tempdir().expect("tempdir");
        touch(&tmp.path().join("bash.exe"));
        let lossy = String::from_utf8_lossy(b"/not-unicode-\xff");
        let env = BTreeMap::from([("PATH".into(), format!("{lossy};{}", tmp.path().display()))]);
        let shell =
            resolve_windows_shell_or_default("bash", "bash", &env, Some(';'), Path::is_file);
        assert_eq!(Path::new(&shell), tmp.path().join("bash.exe"));
    }
}
