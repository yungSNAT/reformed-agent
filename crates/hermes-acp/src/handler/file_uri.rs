// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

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

    let separator = ['/', '\\'];
    let Some(after_root) = location.strip_prefix(separator) else {
        // A bare Unix filename can contain a colon and literal percent escapes.
        // An encoded root could hide a network share.
        if location.as_bytes().get(..3).is_some_and(encoded_separator) {
            return None;
        }
        return bare_path(raw);
    };
    // Inspect the original spelling. URL parsing collapses leading
    // separators in the path, including those after localhost.
    if after_root
        .strip_prefix(separator)
        .and_then(|rest| rest.split_once(separator))
        .is_some_and(|(_, path)| path.starts_with(separator))
    {
        return None;
    }
    let parsed = Url::parse(raw).ok()?;
    // The URL parser normalises localhost to no host.
    if parsed.host().is_some() || parsed.path().as_bytes().windows(3).any(encoded_separator) {
        return None;
    }
    local_path(&parsed)
}

fn encoded_separator(part: &[u8]) -> bool {
    part.eq_ignore_ascii_case(b"%2f") || part.eq_ignore_ascii_case(b"%5c")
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

fn local_path(parsed: &Url) -> Option<PathBuf> {
    // A bare Windows drive such as file:///C: is not an absolute path.
    // A debug build of to_file_path would assert on it.
    #[cfg(windows)]
    parsed.path_segments()?.nth(1)?;
    let path = parsed.to_file_path().ok()?;

    // A drive-letter URI from a Windows editor can name a WSL mount.
    #[cfg(not(windows))]
    {
        if parsed.path().starts_with("/%3A") {
            return Some(path.strip_prefix("/").ok()?.to_path_buf());
        }
        let mut parts = path.components();
        let drive = parts.nth(1).map(|part| part.as_os_str().as_encoded_bytes());
        if let Some([letter, b':']) = drive {
            if letter.is_ascii_alphabetic() {
                let drive = char::from(letter.to_ascii_lowercase());
                return Some(PathBuf::from(format!("/mnt/{drive}")).join(parts.as_path()));
            }
        }
    }
    Some(path)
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
    fn native_path_and_file_uri_resolve_to_the_same_attachment() {
        let path = if cfg!(windows) {
            r"C:\Work\notes with spaces.md"
        } else {
            "/work/notes with spaces.md"
        };
        let uri = url::Url::from_file_path(path).unwrap();
        let native = path_from_file_uri(path);
        assert_eq!(native, Some(PathBuf::from(path)));
        assert_eq!(path_from_file_uri(uri.as_str()), native);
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
            "file:%5C%5Cserver/share/report.txt",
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
            ("file:///C%3A", None),
            ("file:///", None),
            ("file:///tmp/a.txt", None),
        ]);
    }

    #[cfg(not(windows))]
    #[test]
    fn literal_file_names_are_not_decoded_as_uris() {
        assert_paths(&[
            ("file:notes%2f.txt", Some("file:notes%2f.txt")),
            ("file:notes%20a.txt", Some("file:notes%20a.txt")),
            ("file:///tmp/my%20notes.txt", Some("/tmp/my notes.txt")),
            ("file:///tmp/a%252fb.txt", Some("/tmp/a%2fb.txt")),
        ]);
    }

    #[cfg(not(windows))]
    #[test]
    fn drive_mapping_preserves_non_utf8_filenames() {
        let path = path_from_file_uri("file:///C:/Work/%FF.txt").unwrap();
        assert_eq!(path.as_os_str().as_encoded_bytes(), b"/mnt/c/Work/\xff.txt");
    }

    #[cfg(not(windows))]
    #[test]
    fn drive_letter_uris_map_to_wsl_mounts() {
        assert_paths(&[
            ("file:notes.txt", Some("file:notes.txt")),
            ("file:///C:/Users/x/a.txt", Some("/mnt/c/Users/x/a.txt")),
            ("file:///C%3A/Work/a%20b.txt", Some("/mnt/c/Work/a b.txt")),
            ("file:///D:/Work/report.txt", Some("/mnt/d/Work/report.txt")),
            ("file:///1:/Work/report.txt", Some("/1:/Work/report.txt")),
            ("file://localhost/tmp/report.txt", Some("/tmp/report.txt")),
            ("file:///", Some("/")),
            ("file:///%3Aflag.txt", Some(":flag.txt")),
        ]);
    }
}
