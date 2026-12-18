//! Bounded regular-file and embedded-blob I/O helpers for ACP prompt resources.

use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::Read;
use std::path::Path;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::Value;

#[cfg(all(
    unix,
    any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    )
))]
const UNIX_O_NONBLOCK: i32 = 0x0004;

#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "android"),
    any(target_arch = "mips", target_arch = "mips64")
))]
const UNIX_O_NONBLOCK: i32 = 0x0080;

#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "android"),
    any(target_arch = "sparc", target_arch = "sparc64")
))]
const UNIX_O_NONBLOCK: i32 = 0x4000;

#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "android"),
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "sparc",
        target_arch = "sparc64",
    ))
))]
const UNIX_O_NONBLOCK: i32 = 0x0800;

#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android",
    ))
))]
const UNIX_O_NONBLOCK: i32 = 0;

/// Failure returned when reading a bounded regular file.
#[derive(Debug)]
pub(super) enum BoundedReadError {
    TooLarge { size: u64, limit: usize },
    Io(io::Error),
}

/// Failure returned when an embedded base64 blob exceeds the encoded byte cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BoundedBlobTooLarge {
    pub(super) estimated_bytes: usize,
    pub(super) limit: usize,
}

/// Maximum standard base64 character length that can decode to `max_decoded_bytes`.
pub(super) fn max_base64_encoded_len(max_decoded_bytes: usize) -> usize {
    max_decoded_bytes.div_ceil(3).saturating_mul(4)
}

/// Estimate decoded byte count of an embedded blob without allocating.
pub(super) fn estimated_blob_decoded_len(blob: &str) -> usize {
    let len = blob.len();
    if !len.is_multiple_of(4) {
        return len;
    }
    let padding = if blob.ends_with("==") {
        2
    } else if blob.ends_with('=') {
        1
    } else {
        0
    };
    (len / 4).saturating_mul(3).saturating_sub(padding)
}

/// Decode an embedded ACP blob after verifying its encoded length fits the cap.
pub(super) fn decode_bounded_embedded_blob(
    blob: &str,
    max_decoded_bytes: usize,
) -> Result<Vec<u8>, BoundedBlobTooLarge> {
    if blob.len() > max_base64_encoded_len(max_decoded_bytes) {
        return Err(BoundedBlobTooLarge {
            estimated_bytes: estimated_blob_decoded_len(blob),
            limit: max_decoded_bytes,
        });
    }
    let bytes = BASE64_STANDARD
        .decode(blob)
        .unwrap_or_else(|_| blob.as_bytes().to_vec());
    Ok(bytes)
}

/// Reject any opened descriptor that is not a regular file.
pub(super) fn ensure_regular_file(is_file: bool) -> io::Result<()> {
    if !is_file {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "attached resource must be a regular file",
        ));
    }
    Ok(())
}

/// Open a path without blocking on Unix FIFOs and verify it is a regular file.
pub(super) fn open_regular_file(path: &Path) -> io::Result<(File, u64)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(UNIX_O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    ensure_regular_file(meta.file_type().is_file())?;
    Ok((file, meta.len()))
}

fn bounded_capacity_hint(hint_len: u64, max_bytes: usize) -> usize {
    usize::try_from(hint_len)
        .unwrap_or(max_bytes)
        .min(max_bytes)
}

/// Read a regular file in full only when its size stays within `max_bytes`.
pub(super) fn read_bounded_regular_file(
    path: &Path,
    max_bytes: usize,
) -> Result<Vec<u8>, BoundedReadError> {
    let (file, declared_len) = open_regular_file(path).map_err(BoundedReadError::Io)?;
    if declared_len > max_bytes as u64 {
        return Err(BoundedReadError::TooLarge {
            size: declared_len,
            limit: max_bytes,
        });
    }
    read_bounded_reader(file, declared_len, max_bytes)
}

/// Read up to `max_bytes` from `reader`, failing if more than `max_bytes` arrive.
pub(super) fn read_bounded_reader<R: Read>(
    reader: R,
    hint_len: u64,
    max_bytes: usize,
) -> Result<Vec<u8>, BoundedReadError> {
    let max_u64 = max_bytes as u64;
    let mut buf = Vec::with_capacity(bounded_capacity_hint(hint_len, max_bytes));
    reader
        .take(max_u64.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(BoundedReadError::Io)?;
    if buf.len() > max_bytes {
        return Err(BoundedReadError::TooLarge {
            size: buf.len() as u64,
            limit: max_bytes,
        });
    }
    Ok(buf)
}

/// Read at most `max_bytes` prefix bytes from a regular file and report its size.
pub(super) fn read_resource_prefix(path: &Path, max_bytes: usize) -> io::Result<(Vec<u8>, usize)> {
    let (file, declared_len) = open_regular_file(path)?;
    read_prefix_from_reader(file, declared_len, max_bytes)
}

/// Read at most `max_bytes` prefix bytes from `reader`, guarding against understated lengths.
pub(super) fn read_prefix_from_reader<R: Read>(
    reader: R,
    declared_len: u64,
    max_bytes: usize,
) -> io::Result<(Vec<u8>, usize)> {
    let max_u64 = max_bytes as u64;
    let mut buf = Vec::with_capacity(bounded_capacity_hint(declared_len, max_bytes));
    reader
        .take(max_u64.saturating_add(1))
        .read_to_end(&mut buf)?;
    let observed = buf.len();
    if buf.len() > max_bytes {
        buf.truncate(max_bytes);
    }
    let reported_size = usize::try_from(declared_len)
        .unwrap_or(usize::MAX)
        .max(observed);
    Ok((buf, reported_size))
}

pub(super) fn resource_note_parts(
    uri: &str,
    body: &str,
    name: Option<&str>,
    title: Option<&str>,
) -> Vec<Value> {
    vec![super::json_text_part(super::format_resource_text(
        uri, body, name, title, None,
    ))]
}

pub(super) fn resource_link_image_parts(
    path: &Path,
    uri: &str,
    name: Option<&str>,
    title: Option<&str>,
    image_mime: &str,
) -> Vec<Value> {
    match read_bounded_regular_file(path, super::MAX_ACP_RESOURCE_BYTES) {
        Ok(bytes) => vec![
            super::json_text_part(format!(
                "[Attached image: {}]\nURI: {}",
                super::resource_display_name(uri, name, title),
                uri
            )),
            super::json_image_part(super::build_image_data_url(image_mime, &bytes)),
        ],
        Err(BoundedReadError::TooLarge { size, limit }) => resource_note_parts(
            uri,
            &format!("[Image too large to inline: {size} bytes, cap={limit}]"),
            name,
            title,
        ),
        Err(BoundedReadError::Io(err)) => resource_note_parts(
            uri,
            &format!("[Could not read attached image: {err}]"),
            name,
            title,
        ),
    }
}

pub(super) fn resource_link_file_parts(
    path: &Path,
    uri: &str,
    name: Option<&str>,
    title: Option<&str>,
    mime: Option<&str>,
) -> Vec<Value> {
    match read_resource_prefix(path, super::MAX_ACP_RESOURCE_BYTES) {
        Ok((bytes, size)) => {
            if let Some(text) = super::decode_text_bytes(&bytes, mime) {
                let note = (size > super::MAX_ACP_RESOURCE_BYTES).then(|| {
                    format!(
                        "truncated to {} of {} bytes",
                        super::MAX_ACP_RESOURCE_BYTES,
                        size
                    )
                });
                vec![super::json_text_part(super::format_resource_text(
                    uri,
                    &text,
                    name,
                    title,
                    note.as_deref(),
                ))]
            } else {
                let label = super::canonical_mime(mime).unwrap_or_else(|| "unknown".to_string());
                resource_note_parts(
                    uri,
                    &format!("[Binary file omitted: {size} bytes, mime={label}]"),
                    name,
                    title,
                )
            }
        }
        Err(err) => resource_note_parts(
            uri,
            &format!("[Could not read attached file: {err}]"),
            name,
            title,
        ),
    }
}

fn embedded_image_parts(uri: &str, mime: Option<&str>, bytes: &[u8]) -> Vec<Value> {
    if bytes.len() > super::MAX_ACP_RESOURCE_BYTES {
        return resource_note_parts(
            uri,
            &format!(
                "[Embedded image too large to inline: {} bytes, cap={}]",
                bytes.len(),
                super::MAX_ACP_RESOURCE_BYTES
            ),
            None,
            None,
        );
    }
    let image_mime = super::canonical_mime(mime).unwrap_or_else(|| "image/png".to_string());
    let caption = if uri.is_empty() {
        format!(
            "[Attached image: {}]",
            super::resource_display_name("", None, None)
        )
    } else {
        format!(
            "[Attached image: {}]\nURI: {}",
            super::resource_display_name(uri, None, None),
            uri
        )
    };
    vec![
        super::json_text_part(caption),
        super::json_image_part(super::build_image_data_url(&image_mime, bytes)),
    ]
}

fn embedded_text_or_binary_parts(uri: &str, mime: Option<&str>, bytes: &[u8]) -> Vec<Value> {
    if let Some(mut text) = super::decode_text_bytes(
        &bytes[..bytes.len().min(super::MAX_ACP_RESOURCE_BYTES)],
        mime,
    ) {
        if bytes.len() > super::MAX_ACP_RESOURCE_BYTES {
            text.push_str(&format!(
                "\n\n[Truncated to {} of {} bytes]",
                super::MAX_ACP_RESOURCE_BYTES,
                bytes.len()
            ));
        }
        return resource_note_parts(uri, &text, None, None);
    }
    let label = super::canonical_mime(mime).unwrap_or_else(|| "unknown".to_string());
    resource_note_parts(
        uri,
        &format!(
            "[Binary embedded file omitted: {} bytes, mime={label}]",
            bytes.len()
        ),
        None,
        None,
    )
}

pub(super) fn embedded_blob_to_parts(uri: &str, mime: Option<&str>, blob: &str) -> Vec<Value> {
    let bytes = match decode_bounded_embedded_blob(blob, super::MAX_ACP_RESOURCE_BYTES) {
        Ok(bytes) => bytes,
        Err(err) => {
            let kind = if super::is_image_resource_mime(mime) {
                "Embedded image"
            } else {
                "Embedded resource"
            };
            return resource_note_parts(
                uri,
                &format!(
                    "[{kind} too large to inline: {} bytes, cap={}]",
                    err.estimated_bytes, err.limit
                ),
                None,
                None,
            );
        }
    };
    if super::is_image_resource_mime(mime) {
        return embedded_image_parts(uri, mime, &bytes);
    }
    embedded_text_or_binary_parts(uri, mime, &bytes)
}
