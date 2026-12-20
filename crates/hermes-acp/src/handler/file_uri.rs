//! Local paths named by ACP resource URIs.

use std::path::PathBuf;

use url::Url;

/// The local path a resource URI names: a bare path as given, or a `file:`
/// URI decoded for this platform. Other schemes give `None`.
pub(super) fn path_from_file_uri(uri: &str) -> Option<PathBuf> {
    let raw = uri.trim();
    if raw.is_empty() {
        return None;
    }
    if !raw.contains("://") {
        return Some(PathBuf::from(raw));
    }
    let parsed = Url::parse(raw).ok()?;
    if parsed.scheme() != "file" {
        return None;
    }
    local_path(&parsed)
}

/// Native Windows: `file:///C:/a%20b.txt` is `C:\a b.txt` and
/// `file://server/share/a.txt` is `\\server\share\a.txt`.
#[cfg(windows)]
fn local_path(parsed: &Url) -> Option<PathBuf> {
    // A bare drive such as `file:///C:` names no file, and `to_file_path`
    // asserts in debug builds that the path it returns is absolute.
    if parsed.host().is_none() && parsed.path_segments()?.count() < 2 {
        return None;
    }
    parsed.to_file_path().ok()
}

/// Elsewhere a drive-letter URI from a Windows editor names the drive's WSL
/// mount (`file:///C:/a.txt` is `/mnt/c/a.txt`), for an agent inside WSL.
#[cfg(not(windows))]
fn local_path(parsed: &Url) -> Option<PathBuf> {
    if parsed
        .host_str()
        .is_some_and(|host| host != "localhost" && !host.is_empty())
    {
        return None;
    }
    let mut path_text = parsed.path().to_string();
    if path_text.starts_with("/%3A") {
        path_text = path_text.replacen("/%3A", ":", 1);
    }
    if path_text.len() >= 3 {
        let bytes = path_text.as_bytes();
        if bytes[0] == b'/' && bytes[2] == b':' && bytes[1].is_ascii_alphabetic() {
            let drive = (bytes[1] as char).to_ascii_lowercase();
            let rest = path_text[3..]
                .trim_start_matches(['/', '\\'])
                .replace('\\', "/");
            return Some(PathBuf::from(format!("/mnt/{drive}/{rest}")));
        }
    }
    Some(PathBuf::from(path_text))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::path_from_file_uri;

    fn assert_paths(cases: &[(&str, Option<&str>)]) {
        for (uri, path) in cases {
            assert_eq!(path_from_file_uri(uri), path.map(PathBuf::from), "{uri}");
        }
    }

    #[test]
    fn bare_paths_pass_through_and_other_schemes_are_refused() {
        assert_paths(&[
            ("  folder/report.txt  ", Some("folder/report.txt")),
            (" \t ", None),
            ("https://example.invalid/report.txt", None),
        ]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_file_uris_give_native_paths() {
        assert_paths(&[
            ("file:///C:/Users/x/a.txt", Some(r"C:\Users\x\a.txt")),
            (
                "file:///C:/Users/x/my%20notes.txt",
                Some(r"C:\Users\x\my notes.txt"),
            ),
            ("file://localhost/D:/Work/a.txt", Some(r"D:\Work\a.txt")),
            ("file://server/share/a.txt", Some(r"\\server\share\a.txt")),
            ("file:///C:", None),
            ("file:///", None),
            ("file:///tmp/a.txt", None),
        ]);
    }

    #[cfg(not(windows))]
    #[test]
    fn drive_letter_uris_map_to_wsl_mounts() {
        assert_paths(&[
            ("file:///C:/Users/x/a.txt", Some("/mnt/c/Users/x/a.txt")),
            ("file:///D:/Work/report.txt", Some("/mnt/d/Work/report.txt")),
            ("file://localhost/tmp/report.txt", Some("/tmp/report.txt")),
            ("file:///", Some("/")),
            ("file:///%3Aflag.txt", Some(":flag.txt")),
            ("file://server/share/report.txt", None),
        ]);
    }
}
