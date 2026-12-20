//! Local paths named by ACP resource URIs.

use std::path::PathBuf;

use url::Url;

/// Only local resources may reach the text and image readers.
pub(super) fn path_from_file_uri(uri: &str) -> Option<PathBuf> {
    let raw = uri.trim();
    let Some((_, location)) = raw
        .split_once(':')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("file"))
    else {
        return bare_path(raw);
    };

    let parsed = Url::parse(raw).ok()?;
    // The URL parser normalises localhost to no host.
    if parsed.host().is_some()
        || parsed
            .path()
            .as_bytes()
            .windows(3)
            .any(|part| part.eq_ignore_ascii_case(b"%2f") || part.eq_ignore_ascii_case(b"%5c"))
    {
        return None;
    }

    // Inspect the original spelling. URL parsing collapses leading
    // separators in the path, including those after localhost.
    let separator = ['/', '\\'];
    let Some(after_root) = location.strip_prefix(separator) else {
        // A literal Unix filename can contain a colon.
        return bare_path(raw);
    };
    if after_root
        .strip_prefix(separator)
        .and_then(|rest| rest.split_once(separator))
        .is_some_and(|(_, path)| path.starts_with(separator))
    {
        return None;
    }
    local_path(&parsed)
}

fn bare_path(raw: &str) -> Option<PathBuf> {
    let share = match raw.as_bytes() {
        // Verbatim drive paths are local, unlike verbatim UNC paths.
        [b'\\', b'\\', b'?', b'\\', drive, b':', b'\\', ..] if drive.is_ascii_alphabetic() => false,
        [b'/' | b'\\', b'/' | b'\\', ..] => true,
        _ => false,
    };
    (!raw.is_empty() && !raw.contains("://") && !share).then(|| PathBuf::from(raw))
}

#[cfg(windows)]
fn local_path(parsed: &Url) -> Option<PathBuf> {
    // A bare drive such as `file:///C:` names no file, and `to_file_path`
    // asserts in debug builds that the path it returns is absolute.
    parsed.path_segments()?.nth(1)?;
    parsed.to_file_path().ok()
}

/// Elsewhere a drive-letter URI from a Windows editor names the drive's WSL
/// mount (`file:///C:/a.txt` is `/mnt/c/a.txt`), for an agent inside WSL.
#[cfg(not(windows))]
fn local_path(parsed: &Url) -> Option<PathBuf> {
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
            ("folder/a%2fb.txt", Some("folder/a%2fb.txt")),
            (r"C:\Work\a.txt", Some(r"C:\Work\a.txt")),
            (r"\\?\C:\Work\a.txt", Some(r"\\?\C:\Work\a.txt")),
            (" \t ", None),
            ("https://example.invalid/report.txt", None),
        ]);
    }

    #[test]
    fn resource_paths_refuse_shares_and_encoded_separators_before_io() {
        for uri in [
            "file://server/share/report.txt",
            "file://server/C:/report.txt",
            "file://127.0.0.1/share/report.txt",
            "file://[::1]/share/report.txt",
            "file://localhost@server/share/report.txt",
            "file://localhost//server/share/report.txt",
            r"file://localhost/\server\share\report.txt",
            "file:////server/share/report.txt",
            r"file:\\server\share\report.txt",
            "file:///%2Fserver/share/report.txt",
            "file:///%5c%5Cserver/share/report.txt",
            "file:///C:/a%2fb.txt",
            "file:///C:/a%5Cb.txt",
            "file:%2F%2Fserver/share/report.txt",
            r"\\server\share\report.txt",
            "//server/share/report.txt",
            r"/\server\share\report.txt",
            r"\/server/share/report.txt",
            r"\\?\UNC\server\share\report.txt",
            r"\\?\1:\share\report.txt",
        ] {
            assert_eq!(path_from_file_uri(uri), None, "{uri}");
        }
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
            ("FILE://LOCALHOST/C:/a%23b.txt", Some(r"C:\a#b.txt")),
            (r"file://C:\Work\a.txt", Some(r"C:\Work\a.txt")),
            ("file:///C%3A/Work/a.txt", Some(r"C:\Work\a.txt")),
            ("file:///C:", None),
            ("file:///", None),
            ("file:///tmp/a.txt", None),
        ]);
    }

    #[cfg(not(windows))]
    #[test]
    fn drive_letter_uris_map_to_wsl_mounts() {
        assert_paths(&[
            ("file:notes.txt", Some("file:notes.txt")),
            ("file:///C:/Users/x/a.txt", Some("/mnt/c/Users/x/a.txt")),
            ("file:///D:/Work/report.txt", Some("/mnt/d/Work/report.txt")),
            ("file://localhost/tmp/report.txt", Some("/tmp/report.txt")),
            ("file:///", Some("/")),
            ("file:///%3Aflag.txt", Some(":flag.txt")),
        ]);
    }
}
