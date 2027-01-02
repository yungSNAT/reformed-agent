//! The shell that runs POSIX scripts, which Windows has only through Git for
//! Windows or MSYS2, and the Windows `PATH` parsing that finds it.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// The shell to start for a POSIX script: `unix_shell`, or on Windows the full
/// path of the `sh.exe` (else `bash.exe`) that `PATH` leads to, or a standard
/// Git for Windows install. A standard install puts only its `cmd` folder on
/// `PATH`, which has none, or nothing on `PATH` at all.
pub fn posix_shell(unix_shell: &str) -> io::Result<String> {
    let env = shell_env();
    posix_shell_env_in(
        unix_shell,
        &env,
        cfg!(windows).then_some(';'),
        Path::is_file,
    )
}

fn shell_env() -> BTreeMap<String, String> {
    [
        "PATH",
        "ProgramFiles",
        "ProgramW6432",
        "ProgramFiles(x86)",
        "LOCALAPPDATA",
    ]
    .into_iter()
    .filter_map(|key| {
        std::env::var_os(key).map(|value| (key.to_string(), value.to_string_lossy().into_owned()))
    })
    .collect()
}

#[cfg(test)]
fn posix_shell_in(
    unix_shell: &str,
    path: &str,
    windows_sep: Option<char>,
    is_file: fn(&Path) -> bool,
) -> io::Result<String> {
    let env = BTreeMap::from([("PATH".to_string(), path.to_string())]);
    posix_shell_env_in(unix_shell, &env, windows_sep, is_file)
}

fn posix_shell_env_in(
    unix_shell: &str,
    env: &BTreeMap<String, String>,
    windows_sep: Option<char>,
    is_file: fn(&Path) -> bool,
) -> io::Result<String> {
    if windows_sep.is_none() {
        return Ok(unix_shell.to_string());
    }
    find_windows_shell("sh", env, windows_sep, is_file).ok_or_else(|| {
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
    let git_roots = git_install_roots(env);
    names.iter().find_map(|name| {
        safe_dirs
            .iter()
            .find_map(|d| existing_exe(Path::new(d.as_ref()).join(name), is_file))
            .or_else(|| {
                safe_dirs
                    .iter()
                    .find_map(|d| find_git_sibling_shell(Path::new(d.as_ref()), name, is_file))
            })
            .or_else(|| {
                git_roots
                    .iter()
                    .find_map(|root| find_git_root_shell(root, name, is_file))
            })
    })
}

fn existing_exe(path: PathBuf, is_file: fn(&Path) -> bool) -> Option<String> {
    is_file(&path).then(|| path.to_string_lossy().into_owned())
}

/// Standard Git for Windows install folders named by the environment.
fn git_install_roots(env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(|key| env_path(env, key))
        .map(|base| base.join("Git"))
        .collect();
    if let Some(local) = env_path(env, "LOCALAPPDATA") {
        roots.push(local.join("Programs").join("Git"));
    }
    roots
}

fn env_path(env: &BTreeMap<String, String>, key: &str) -> Option<PathBuf> {
    let raw = env
        .get(key)
        .or_else(|| {
            env.iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, value)| value)
        })?
        .trim();
    is_local_absolute_path(raw).then(|| PathBuf::from(raw))
}

fn find_git_root_shell(root: &Path, shell: &str, is_file: fn(&Path) -> bool) -> Option<String> {
    [&["bin"][..], &["usr", "bin"][..]]
        .into_iter()
        .find_map(|rel| existing_exe(join_segments(root, rel).join(shell), is_file))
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
    find_git_root_shell(dir.parent()?, shell, is_file)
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
    fn posix_shell_finds_a_standard_git_install_when_path_has_no_shell() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let program_files = tmp.path().join("Program Files");
        let git = program_files.join("Git");
        let usr_bin = git.join("usr").join("bin").join("sh.exe");
        touch(&usr_bin);
        let env = BTreeMap::from([
            (
                "PATH".to_string(),
                tmp.path().join("System32").display().to_string(),
            ),
            (
                "ProgramFiles".to_string(),
                program_files.display().to_string(),
            ),
        ]);
        let found = posix_shell_env_in("sh", &env, Some(';'), Path::is_file).unwrap();
        assert_eq!(Path::new(&found), usr_bin);

        // `bin\sh.exe` comes before `usr\bin\sh.exe`, and PATH still comes first.
        let bin_sh = git.join("bin").join("sh.exe");
        touch(&bin_sh);
        let found = posix_shell_env_in("sh", &env, Some(';'), Path::is_file).unwrap();
        assert_eq!(Path::new(&found), bin_sh);
        let tools = tmp.path().join("tools");
        let path_sh = tools.join("sh.exe");
        touch(&path_sh);
        let with_path = BTreeMap::from([
            ("PATH".to_string(), tools.display().to_string()),
            (
                "ProgramFiles".to_string(),
                program_files.display().to_string(),
            ),
        ]);
        let found = posix_shell_env_in("sh", &with_path, Some(';'), Path::is_file).unwrap();
        assert_eq!(Path::new(&found), path_sh);
    }

    #[test]
    fn standard_git_locations_ignore_relative_and_unc_folders() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let local = tmp.path().join("Local");
        let sh = local
            .join("Programs")
            .join("Git")
            .join("usr")
            .join("bin")
            .join("sh.exe");
        touch(&sh);
        let env = BTreeMap::from([
            ("PATH".to_string(), String::new()),
            ("LOCALAPPDATA".to_string(), local.display().to_string()),
            ("ProgramFiles".to_string(), "relative".to_string()),
            ("ProgramW6432".to_string(), r"\\server\share".to_string()),
        ]);
        let found = posix_shell_env_in("sh", &env, Some(';'), Path::is_file).unwrap();
        assert_eq!(Path::new(&found), sh);
        let none = BTreeMap::from([
            ("PATH".to_string(), String::new()),
            ("ProgramFiles".to_string(), "relative".to_string()),
        ]);
        let err = posix_shell_env_in("sh", &none, Some(';'), Path::is_file).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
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
