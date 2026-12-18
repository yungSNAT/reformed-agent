use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use hermes_core::AgentError;

use super::tests::MockBackend;
use super::{temp_sync_error, FileSync};

async fn setup_watched_workspace(root: &Path) -> PathBuf {
    tokio::fs::create_dir(root)
        .await
        .expect("create watched root");
    for name in ["nested", ".cache", "target", "node_modules"] {
        tokio::fs::create_dir(root.join(name))
            .await
            .expect("create workspace subdir");
    }
    for name in [".cache", "target", "node_modules"] {
        tokio::fs::write(root.join(name).join("ignored.txt"), "ignored")
            .await
            .expect("write ignored fixture");
    }
    let relative = PathBuf::from("nested").join("file.txt");
    tokio::fs::write(root.join(&relative), "first café")
        .await
        .expect("write initial watched file");
    relative
}

async fn recv_upload(
    received: &mut tokio::sync::mpsc::UnboundedReceiver<(String, String)>,
    label: &str,
) -> (String, String) {
    tokio::time::timeout(Duration::from_secs(5), received.recv())
        .await
        .expect(label)
        .expect("upload channel stayed open")
}

fn set_file_mtime(path: &Path, mtime: SystemTime) {
    let file = std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open replacement for mtime");
    file.set_modified(mtime).expect("bump modified timestamp");
}

async fn write_with_later_mtime(path: &Path, content: &str, mtime: SystemTime) {
    tokio::fs::write(path, content)
        .await
        .expect("write replacement file");
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || set_file_mtime(&owned, mtime))
        .await
        .expect("mtime helper task completed");
}

async fn list_dir_paths(dir: &Path) -> Vec<PathBuf> {
    let mut entries = tokio::fs::read_dir(dir).await.expect("read directory");
    let mut paths = Vec::new();
    while let Some(entry) = entries.next_entry().await.expect("read dir entry") {
        paths.push(entry.path());
    }
    paths
}

async fn replace_watched_file(
    replacement: &Path,
    target: &Path,
    content: &str,
    mtime: Option<SystemTime>,
) {
    match mtime {
        Some(ts) => write_with_later_mtime(replacement, content, ts).await,
        None => tokio::fs::write(replacement, content)
            .await
            .expect("write replacement file"),
    }
    tokio::fs::rename(replacement, target)
        .await
        .expect("rename replacement file");
}

async fn assert_upload_eq(
    received: &mut tokio::sync::mpsc::UnboundedReceiver<(String, String)>,
    label: &str,
    expected_path: &Path,
    expected_text: &str,
) {
    let (path, text) = recv_upload(received, label).await;
    assert_eq!(Path::new(&path), expected_path);
    assert_eq!(text, expected_text);
}

#[tokio::test]
async fn file_watcher_transfers_new_and_changed_files_and_skips_build_directories() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("watched");
    let replacement = temp.path().join("replacement");
    let relative = setup_watched_workspace(&root).await;
    let original = root.join(&relative);

    let (sender, mut received) = tokio::sync::mpsc::unbounded_channel();
    let sync = FileSync::new(
        root.clone(),
        Arc::new(MockBackend {
            files: HashMap::new(),
            writes: Some(sender),
        }),
    );
    assert_eq!(sync.local_root(), root);
    let watcher = tokio::spawn(async move { sync.watch_and_sync().await });

    assert_upload_eq(&mut received, "initial upload", &relative, "first café").await;

    replace_watched_file(&replacement, &root.join("new.txt"), "new file", None).await;
    assert_upload_eq(&mut received, "new file", Path::new("new.txt"), "new file").await;

    let before = tokio::fs::metadata(&original)
        .await
        .expect("stat original")
        .modified()
        .expect("original mtime");
    let later = before + Duration::from_secs(30);
    replace_watched_file(&replacement, &original, "updated café", Some(later)).await;
    assert_upload_eq(&mut received, "edited file", &relative, "updated café").await;

    watcher.abort();
    assert!(watcher.await.expect_err("watcher aborted").is_cancelled());
    assert!(received.try_recv().is_err());
}

#[tokio::test]
async fn file_watcher_reports_an_unavailable_local_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("missing-workspace");
    let (writes, mut received) = tokio::sync::mpsc::unbounded_channel();
    let sync = FileSync::new(
        root.clone(),
        Arc::new(MockBackend {
            files: HashMap::new(),
            writes: Some(writes),
        }),
    );
    let result = tokio::time::timeout(Duration::from_secs(5), sync.watch_and_sync())
        .await
        .expect("watcher reports the missing directory");
    assert!(matches!(
        result,
        Err(AgentError::Io(message))
            if message.starts_with("Failed to read directory")
                && message.contains("missing-workspace")
    ));
    assert_eq!(sync.local_root(), root);
    assert!(matches!(
        received.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn failed_download_preserves_destination_and_removes_temporary_file() {
    let root = tempfile::tempdir().expect("tempdir");
    let occupied = root.path().join("occupied");
    tokio::fs::create_dir(&occupied)
        .await
        .expect("create occupied dir");
    tokio::fs::write(occupied.join("keep.txt"), "keep")
        .await
        .expect("seed keep file");
    let sync = FileSync::new(
        root.path().to_path_buf(),
        Arc::new(MockBackend {
            files: HashMap::from([("occupied".to_string(), "synthetic download".to_string())]),
            writes: None,
        }),
    );
    let error = sync
        .sync_from_remote(&[PathBuf::from("occupied")])
        .await
        .expect_err("replace occupied directory fails");
    assert!(error.to_string().contains("Failed to replace local file"));
    assert_eq!(
        tokio::fs::read_to_string(occupied.join("keep.txt"))
            .await
            .expect("read preserved keep file"),
        "keep"
    );
    assert_eq!(list_dir_paths(root.path()).await, [occupied]);
    let error = sync
        .sync_to_remote(&[PathBuf::from("missing.txt")])
        .await
        .expect_err("a missing source cannot upload");
    assert!(error.to_string().contains("Failed to read local file"));
}

#[tokio::test]
async fn download_fails_cleanly_when_a_local_parent_is_a_file() {
    let root = tempfile::tempdir().expect("tempdir");
    let blocked = root.path().join("notes");
    tokio::fs::write(&blocked, "existing notes")
        .await
        .expect("seed blocking file");
    let relative = PathBuf::from("notes").join("summary.txt");
    let remote_name = relative.to_string_lossy().into_owned();
    let sync = FileSync::new(
        root.path().to_path_buf(),
        Arc::new(MockBackend {
            files: HashMap::from([(remote_name, "synthetic summary".to_string())]),
            writes: None,
        }),
    );

    let error = sync
        .sync_from_remote(&[relative])
        .await
        .expect_err("mkdir under file fails");
    assert!(matches!(
        error,
        AgentError::Io(message)
            if message.starts_with("Failed to create directory") && message.contains("notes")
    ));
    assert_eq!(
        tokio::fs::read_to_string(&blocked)
            .await
            .expect("read blocking file"),
        "existing notes"
    );
    assert_eq!(list_dir_paths(root.path()).await.len(), 1);
    for op in ["create", "write", "sync"] {
        let err = temp_sync_error(op, Path::new("sync.tmp"), std::io::Error::other("io"));
        assert!(matches!(
            err,
            AgentError::Io(msg)
                if msg.starts_with(&format!("Failed to {op} temporary sync file 'sync.tmp':"))
        ));
    }
}

#[tokio::test]
async fn file_watcher_handles_idle_dir_and_stat_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sync = FileSync::new(
        dir.path().to_path_buf(),
        Arc::new(MockBackend {
            files: HashMap::new(),
            writes: None,
        }),
    );
    let watcher = tokio::spawn(async move { sync.watch_and_sync().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    watcher.abort();
    assert!(watcher
        .await
        .expect_err("idle watcher aborted")
        .is_cancelled());

    #[cfg(unix)]
    {
        tokio::fs::symlink("missing-target", dir.path().join("dangling"))
            .await
            .expect("create dangling symlink");
        let sync = FileSync::new(
            dir.path().to_path_buf(),
            Arc::new(MockBackend {
                files: HashMap::new(),
                writes: None,
            }),
        );
        let err = sync
            .watch_and_sync()
            .await
            .expect_err("dangling symlink stat fails");
        assert!(err.to_string().contains("Failed to stat"));
    }
}
