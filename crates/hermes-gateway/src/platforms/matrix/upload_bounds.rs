//! Bounded, non-symlink file reader for Matrix media uploads.

use hermes_core::errors::GatewayError;
use tokio::io::AsyncReadExt;

pub(super) const MAX_MATRIX_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;

fn ensure_regular_upload_file(meta: &std::fs::Metadata, msg: &str) -> Result<(), GatewayError> {
    if meta.file_type().is_file() {
        Ok(())
    } else {
        Err(GatewayError::SendFailed(msg.to_string()))
    }
}

fn ensure_upload_size(len: u64, max_bytes: u64) -> Result<(), GatewayError> {
    if len <= max_bytes {
        Ok(())
    } else {
        Err(GatewayError::SendFailed(
            "Refusing to upload file exceeding size limit".to_string(),
        ))
    }
}

async fn read_open_upload_bounded(
    file: tokio::fs::File,
    max_bytes: u64,
) -> Result<Vec<u8>, GatewayError> {
    let open_meta = file
        .metadata()
        .await
        .map_err(|e| GatewayError::SendFailed(format!("Failed to inspect open file: {e}")))?;
    ensure_regular_upload_file(&open_meta, "Refusing to upload non-regular file")?;
    ensure_upload_size(open_meta.len(), max_bytes)?;
    let mut file_bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut file_bytes)
        .await
        .map_err(|e| GatewayError::SendFailed(format!("Failed to read file: {e}")))?;
    ensure_upload_size(file_bytes.len() as u64, max_bytes)?;
    Ok(file_bytes)
}

pub(super) async fn read_matrix_upload_bounded(
    path: &std::path::Path,
    max_bytes: u64,
) -> Result<Vec<u8>, GatewayError> {
    let meta = tokio::fs::symlink_metadata(path)
        .await
        .map_err(|e| GatewayError::SendFailed(format!("Failed to stat file: {e}")))?;
    ensure_regular_upload_file(&meta, "Refusing to upload non-regular file or symlink")?;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| GatewayError::SendFailed(format!("Failed to open file: {e}")))?;
    read_open_upload_bounded(file, max_bytes).await
}

#[cfg(test)]
mod tests {
    use super::{read_matrix_upload_bounded, MAX_MATRIX_UPLOAD_BYTES};

    #[tokio::test]
    async fn read_matrix_upload_bounded_enforces_size_and_file_type() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ok_path = dir.path().join("ok.txt");
        tokio::fs::write(&ok_path, b"hello").await.expect("write");
        let bytes = read_matrix_upload_bounded(&ok_path, 16).await.expect("ok");
        assert_eq!(bytes, b"hello");
        let exact = read_matrix_upload_bounded(&ok_path, 5)
            .await
            .expect("file of exactly the limit");
        assert_eq!(exact, b"hello");

        let large_path = dir.path().join("large.bin");
        tokio::fs::write(&large_path, vec![0u8; 2_000_000])
            .await
            .expect("write");
        let large = read_matrix_upload_bounded(&large_path, MAX_MATRIX_UPLOAD_BYTES)
            .await
            .expect("file well under the upload limit");
        assert_eq!(large.len(), 2_000_000);

        let big_path = dir.path().join("big.bin");
        tokio::fs::write(&big_path, vec![0u8; 32])
            .await
            .expect("write");
        let err = read_matrix_upload_bounded(&big_path, 16)
            .await
            .expect_err("too big");
        assert!(err.to_string().contains("size limit"), "{err}");

        let err_dir = read_matrix_upload_bounded(dir.path(), 16)
            .await
            .expect_err("dir");
        assert!(err_dir.to_string().contains("non-regular"), "{err_dir}");

        #[cfg(unix)]
        {
            let link_path = dir.path().join("link.txt");
            std::os::unix::fs::symlink(&ok_path, &link_path).expect("symlink");
            let err_link = read_matrix_upload_bounded(&link_path, 16)
                .await
                .expect_err("symlink");
            assert!(err_link.to_string().contains("non-regular"), "{err_link}");
        }
    }
}
