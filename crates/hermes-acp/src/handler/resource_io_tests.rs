use std::fs;
use std::io;
use std::path::PathBuf;

use base64::Engine as _;
use serde_json::json;
use serde_json::Map;
use serde_json::Value;

use super::embedded_resource_to_parts;
use super::extract_prompt_payload;
use super::path_from_file_uri;
use super::resource_io::decode_bounded_embedded_blob;
use super::resource_io::ensure_regular_file;
use super::resource_io::estimated_blob_decoded_len;
use super::resource_io::max_base64_encoded_len;
use super::resource_io::open_regular_file;
use super::resource_io::read_bounded_reader;
use super::resource_io::read_bounded_regular_file;
use super::resource_io::read_prefix_from_reader;
use super::resource_io::read_resource_prefix;
use super::resource_io::BoundedBlobTooLarge;
use super::resource_io::BoundedReadError;
use super::resource_link_to_parts;
use super::BASE64_STANDARD;
use super::MAX_ACP_RESOURCE_BYTES;

struct TempResourceDir(PathBuf);

impl TempResourceDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            // nosemgrep: rust.lang.security.temp-dir.temp-dir
            "hermes-acp-resource-io-{}",
            uuid::Uuid::new_v4()
        ));
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).expect("create resource test dir");
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempResourceDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct FailingReader;

impl io::Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("simulated read failure"))
    }
}

fn object(value: &Value) -> &Map<String, Value> {
    value.as_object().expect("expected json object")
}

fn only_text(parts: &[Value]) -> &str {
    assert_eq!(parts.len(), 1, "expected single text part");
    assert_eq!(parts[0]["type"], "text");
    parts[0]["text"].as_str().expect("text string")
}

#[test]
fn base64_length_helpers_handle_padding_and_non_multiples() {
    assert_eq!(max_base64_encoded_len(0), 0);
    assert_eq!(max_base64_encoded_len(1), 4);
    assert_eq!(max_base64_encoded_len(3), 4);
    assert_eq!(max_base64_encoded_len(4), 8);
    assert_eq!(max_base64_encoded_len(MAX_ACP_RESOURCE_BYTES), 699_052);

    assert_eq!(estimated_blob_decoded_len("raw text!"), 9);
    assert_eq!(estimated_blob_decoded_len("AAAA"), 3);
    assert_eq!(estimated_blob_decoded_len("AAA="), 2);
    assert_eq!(estimated_blob_decoded_len("AA=="), 1);
}

#[test]
fn decode_bounded_embedded_blob_rejects_oversized_before_decoding() {
    assert_eq!(
        decode_bounded_embedded_blob("AP8=", 4).expect("valid base64"),
        vec![0x00, 0xff]
    );
    assert_eq!(
        decode_bounded_embedded_blob("raw!", 4).expect("raw fallback"),
        b"raw!".to_vec()
    );

    let err = decode_bounded_embedded_blob("AAAAAAAA", 3)
        .expect_err("oversized base64 should fail before decode");
    assert_eq!(
        err,
        BoundedBlobTooLarge {
            estimated_bytes: 6,
            limit: 3,
        }
    );
}

#[test]
fn regular_file_checks_accept_files_and_reject_non_regular_entries() {
    ensure_regular_file(true).expect("regular file allowed");
    let err = ensure_regular_file(false).expect_err("non-regular file rejected");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    let dir = TempResourceDir::new();
    let file_path = dir.path("sample.txt");
    fs::write(&file_path, b"hello").expect("write sample file");
    let (_file, len) = open_regular_file(&file_path).expect("open regular file");
    assert_eq!(len, 5);

    let dir_err = open_regular_file(&dir.0).expect_err("directory rejected");
    #[cfg(unix)]
    assert_eq!(dir_err.kind(), io::ErrorKind::InvalidInput);
    #[cfg(not(unix))]
    assert!(dir_err.kind() != io::ErrorKind::NotFound);

    let missing_err = open_regular_file(&dir.path("missing.txt")).expect_err("missing rejected");
    assert_eq!(missing_err.kind(), io::ErrorKind::NotFound);
}

#[test]
fn read_bounded_regular_file_prechecks_size_and_catches_growing_streams() {
    let dir = TempResourceDir::new();
    let exact_path = dir.path("exact.bin");
    fs::write(&exact_path, b"123456").expect("write exact file");
    assert_eq!(
        read_bounded_regular_file(&exact_path, 6).expect("exact fit"),
        b"123456"
    );

    let sparse_path = dir.path("sparse.png");
    let sparse_len = 16 * 1024 * 1024_u64;
    fs::File::create(&sparse_path)
        .expect("create sparse file")
        .set_len(sparse_len)
        .expect("set sparse length");
    let err = read_bounded_regular_file(&sparse_path, 64)
        .expect_err("metadata pre-check rejects sparse oversized file");
    assert!(
        matches!(err, BoundedReadError::TooLarge { size, limit: 64 } if size == sparse_len),
        "unexpected error: {err:?}"
    );

    let growing_err = read_bounded_reader(io::Cursor::new(vec![b'a'; 32]), 0, 16)
        .expect_err("growing stream rejected by take limit");
    assert!(
        matches!(
            growing_err,
            BoundedReadError::TooLarge {
                size: 17,
                limit: 16
            }
        ),
        "unexpected growing error: {growing_err:?}"
    );

    let io_err = read_bounded_reader(FailingReader, 4, 16).expect_err("reader io failure");
    assert!(matches!(io_err, BoundedReadError::Io(_)));

    let missing_err =
        read_bounded_regular_file(&dir.path("absent.png"), 64).expect_err("missing file error");
    assert!(matches!(
        missing_err,
        BoundedReadError::Io(ref e) if e.kind() == io::ErrorKind::NotFound
    ));
}

#[test]
fn read_resource_prefix_bounds_prefix_and_reports_understated_lengths() {
    let dir = TempResourceDir::new();
    let small = dir.path("small.txt");
    fs::write(&small, b"abc").expect("write small file");
    assert_eq!(
        read_resource_prefix(&small, 16).expect("read small prefix"),
        (b"abc".to_vec(), 3)
    );

    let big = dir.path("big.txt");
    fs::write(&big, b"0123456789").expect("write big file");
    assert_eq!(
        read_resource_prefix(&big, 4).expect("read truncated prefix"),
        (b"0123".to_vec(), 10)
    );

    assert_eq!(
        read_prefix_from_reader(io::Cursor::new(b"abcdefghij"), 0, 4)
            .expect("understated length guarded"),
        (b"abcd".to_vec(), 5)
    );
    assert_eq!(
        read_prefix_from_reader(io::Cursor::new(b"ab"), u64::MAX, 4).expect("u64 max clamped"),
        (b"ab".to_vec(), usize::MAX)
    );

    assert!(read_resource_prefix(&dir.0, 16).is_err());
}

#[cfg(unix)]
#[test]
fn unix_fifo_is_rejected_without_blocking() {
    let dir = TempResourceDir::new();
    let fifo = dir.path("hang.pipe");
    let status = std::process::Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(&fifo)
        .status()
        .expect("spawn mkfifo");
    assert!(status.success(), "mkfifo failed with {status}");

    let bounded_err =
        read_bounded_regular_file(&fifo, 64).expect_err("fifo rejected by bounded reader");
    assert!(matches!(
        bounded_err,
        BoundedReadError::Io(ref e) if e.kind() == io::ErrorKind::InvalidInput
    ));

    let prefix_err = read_resource_prefix(&fifo, 64).expect_err("fifo rejected by prefix reader");
    assert_eq!(prefix_err.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn resource_link_to_parts_handles_bounded_images_and_dir_errors() {
    let dir = TempResourceDir::new();

    let small_png = dir.path("ok.png");
    fs::write(&small_png, b"\x00\x01\xff").expect("write png");
    let small_uri = small_png.to_str().expect("utf8 path");
    let image_parts = resource_link_to_parts(object(&json!({"uri": small_uri})));
    assert_eq!(image_parts.len(), 2);
    assert_eq!(
        image_parts[1]["image_url"]["url"],
        "data:image/png;base64,AAH/"
    );

    let big_png = dir.path("huge.png");
    let huge_size = MAX_ACP_RESOURCE_BYTES as u64 + 1024;
    fs::File::create(&big_png)
        .expect("create huge png")
        .set_len(huge_size)
        .expect("set huge len");
    let big_uri = big_png.to_str().expect("utf8 path");
    let big_parts = resource_link_to_parts(object(&json!({"uri": big_uri})));
    assert!(only_text(&big_parts).contains(&format!(
        "[Image too large to inline: {huge_size} bytes, cap={MAX_ACP_RESOURCE_BYTES}]"
    )));

    let dir_uri = dir.0.to_str().expect("utf8 dir");
    let dir_img = resource_link_to_parts(object(&json!({"uri": dir_uri, "mimeType": "image/png"})));
    assert!(only_text(&dir_img).contains("[Could not read attached image:"));
    let dir_txt =
        resource_link_to_parts(object(&json!({"uri": dir_uri, "mimeType": "text/plain"})));
    assert!(only_text(&dir_txt).contains("[Could not read attached file:"));
}

#[test]
fn resource_link_to_parts_handles_text_binary_and_uri_parsing() {
    let dir = TempResourceDir::new();

    let truncated_txt = dir.path("trunc.txt");
    let mut text_data = vec![b'x'; MAX_ACP_RESOURCE_BYTES + 8];
    text_data[0] = b'a';
    fs::write(&truncated_txt, &text_data).expect("write truncated text");
    let trunc_uri = truncated_txt.to_str().expect("utf8 path");
    let trunc_parts = resource_link_to_parts(object(&json!({"uri": trunc_uri})));
    assert!(only_text(&trunc_parts).contains("truncated to"));

    let exact_txt = dir.path("exact.txt");
    fs::write(&exact_txt, vec![b'x'; MAX_ACP_RESOURCE_BYTES]).expect("write exact text");
    let exact_uri = exact_txt.to_str().expect("utf8 path");
    let exact_parts = resource_link_to_parts(object(&json!({"uri": exact_uri})));
    assert!(!only_text(&exact_parts).contains("truncated to"));

    let bin_file = dir.path("blob.bin");
    fs::write(&bin_file, b"\x00\x01\x02").expect("write binary");
    let bin_uri = bin_file.to_str().expect("utf8 path");
    let bin_parts = resource_link_to_parts(object(&json!({"uri": bin_uri})));
    assert!(only_text(&bin_parts).contains("[Binary file omitted: 3 bytes, mime=unknown]"));

    let non_file = resource_link_to_parts(object(&json!({"uri": "https://example.invalid/a"})));
    assert!(only_text(&non_file).contains("cannot read non-file ACP resource URIs"));
    assert!(resource_link_to_parts(object(&json!({"uri": "  "}))).is_empty());

    assert_eq!(path_from_file_uri(" "), None);
    assert_eq!(path_from_file_uri("file://remote/share/a.txt"), None);
    assert_eq!(
        path_from_file_uri("file:///D:/Work/a.txt"),
        Some(PathBuf::from("/mnt/d/Work/a.txt"))
    );
    assert_eq!(
        path_from_file_uri("file:///%3Aflag.txt"),
        Some(PathBuf::from(":flag.txt"))
    );
}

#[test]
fn embedded_resource_to_parts_refuses_oversized_images_before_decode() {
    let over_encoded = "A".repeat(max_base64_encoded_len(MAX_ACP_RESOURCE_BYTES) + 4);
    let over_img = embedded_resource_to_parts(object(&json!({
        "resource": {"uri": "big.png", "mimeType": "image/png", "blob": over_encoded}
    })));
    assert!(only_text(&over_img).contains("[Embedded image too large to inline:"));

    let exact_blob = BASE64_STANDARD.encode(vec![0_u8; MAX_ACP_RESOURCE_BYTES]);
    let exact_img = embedded_resource_to_parts(object(&json!({
        "resource": {"uri": "exact.png", "mimeType": "image/png", "blob": exact_blob}
    })));
    assert_eq!(exact_img.len(), 2, "an image of exactly the cap is inlined");
    assert_eq!(exact_img[1]["type"], "image_url");

    let boundary_blob = BASE64_STANDARD.encode(vec![0_u8; MAX_ACP_RESOURCE_BYTES + 1]);
    let boundary_img = embedded_resource_to_parts(object(&json!({
        "resource": {"uri": "edge.png", "mimeType": "image/png", "blob": boundary_blob}
    })));
    assert!(only_text(&boundary_img).contains(&format!(
        "[Embedded image too large to inline: {} bytes, cap={MAX_ACP_RESOURCE_BYTES}]",
        MAX_ACP_RESOURCE_BYTES + 1
    )));
}

/// A text blob over the cap keeps its first `MAX_ACP_RESOURCE_BYTES` bytes,
/// whether it is base64 or raw text, and a binary blob reports its full size.
#[test]
fn embedded_resource_to_parts_truncates_large_text_blobs_at_the_cap() {
    let one_mib = 1024 * 1024;
    let kept = "y".repeat(MAX_ACP_RESOURCE_BYTES);
    let note = format!("[Truncated to {MAX_ACP_RESOURCE_BYTES} of {one_mib} bytes]");

    let encoded = BASE64_STANDARD.encode(vec![b'y'; one_mib]);
    let base64_txt = embedded_resource_to_parts(object(&json!({
        "resource": {"uri": "big.txt", "mimeType": "text/plain", "blob": encoded}
    })));
    let text = only_text(&base64_txt);
    assert!(
        text.contains(&format!("{kept}\n\n{note}")),
        "base64 text kept"
    );
    assert!(!text.contains(&format!("{kept}y")));

    // '-' is outside the base64 alphabet, so this blob is taken as raw text.
    let raw_kept = "-".repeat(MAX_ACP_RESOURCE_BYTES);
    let raw_txt = embedded_resource_to_parts(object(&json!({
        "resource": {"uri": "big.log", "mimeType": "text/plain", "blob": "-".repeat(one_mib)}
    })));
    let text = only_text(&raw_txt);
    assert!(
        text.contains(&format!("{raw_kept}\n\n{note}")),
        "raw text kept"
    );
    assert!(!text.contains(&format!("{raw_kept}-")));

    let exact = BASE64_STANDARD.encode(vec![b'y'; MAX_ACP_RESOURCE_BYTES]);
    let exact_txt = embedded_resource_to_parts(object(&json!({
        "resource": {"uri": "exact.txt", "mimeType": "text/plain", "blob": exact}
    })));
    let text = only_text(&exact_txt);
    assert!(text.ends_with(&kept));
    assert!(!text.contains("[Truncated to"));

    let binary = BASE64_STANDARD.encode(vec![0_u8; one_mib]);
    let bin_embedded = embedded_resource_to_parts(object(&json!({
        "resource": {"uri": "big.bin", "blob": binary}
    })));
    assert!(only_text(&bin_embedded).contains(&format!(
        "[Binary embedded file omitted: {one_mib} bytes, mime=unknown]"
    )));
}

#[test]
fn embedded_resource_to_parts_handles_inline_images_text_and_binary() {
    let inline_img = embedded_resource_to_parts(object(&json!({
        "resource": {"mimeType": "image/png", "blob": "AP8="}
    })));
    assert_eq!(inline_img.len(), 2);
    assert_eq!(inline_img[0]["text"], "[Attached image: ]");

    let named_img = embedded_resource_to_parts(object(&json!({
        "resource": {"uri": "pic.png", "mimeType": "image/png", "blob": "AP8="}
    })));
    assert_eq!(
        named_img[0]["text"],
        "[Attached image: pic.png]\nURI: pic.png"
    );

    let mut raw_over = "x".repeat(MAX_ACP_RESOURCE_BYTES);
    raw_over.push('!');
    let trunc_text = embedded_resource_to_parts(object(&json!({
        "resource": {"uri": "notes.txt", "mimeType": "text/plain", "blob": raw_over}
    })));
    assert!(only_text(&trunc_text).contains("[Truncated to"));

    let bin_embedded = embedded_resource_to_parts(object(&json!({
        "resource": {"uri": "a.bin", "blob": "AAEC"}
    })));
    assert!(
        only_text(&bin_embedded).contains("[Binary embedded file omitted: 3 bytes, mime=unknown]")
    );
    assert!(embedded_resource_to_parts(object(&json!({"resource": {}}))).is_empty());
    assert!(embedded_resource_to_parts(object(&json!({"resource": {"uri": "x"}}))).is_empty());
}

#[test]
fn extract_prompt_payload_covers_strings_blocks_and_fallback() {
    let dir = TempResourceDir::new();
    let note = dir.path("note.txt");
    fs::write(&note, "attached note").expect("write note");
    let note_uri = note.to_str().expect("utf8 path");

    let str_prompt = extract_prompt_payload(object(&json!({"prompt": "plain text"})));
    assert_eq!(str_prompt.user_text, "plain text");
    assert!(str_prompt.text_only_prompt);

    let mixed = extract_prompt_payload(object(&json!({
        "prompt": [
            "raw",
            7,
            {"type": "text", "text": "hello"},
            {"type": "image", "data": "AP8=", "mimeType": "image/png"},
            {"type": "resource_link", "uri": note_uri},
            {"type": "resource", "resource": {"uri": "inline.txt", "text": "inline body"}},
            {"type": "custom", "text": "tail"}
        ]
    })));
    assert!(mixed.has_content);
    assert!(!mixed.text_only_prompt);
    assert!(mixed.user_text.contains("raw"));
    assert!(mixed.user_text.contains("hello"));
    assert!(mixed.user_text.contains("attached note"));
    assert!(mixed.user_text.contains("inline body"));
    assert!(mixed.user_text.contains("tail"));

    let empty_arr = extract_prompt_payload(object(&json!({"prompt": []})));
    assert!(!empty_arr.has_content);
    assert_eq!(empty_arr.user_content, json!(""));

    let fallback = extract_prompt_payload(object(&json!({"text": "fallback"})));
    assert_eq!(fallback.user_text, "fallback");
    assert!(fallback.has_content);
}
