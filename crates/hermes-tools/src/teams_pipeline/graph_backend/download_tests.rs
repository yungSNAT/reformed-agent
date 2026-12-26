// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::download::download_parent_dir;
use super::retry_tests::{direct_provider, fast_client, oauth_provider, spawn_raw_http_server};
use super::*;
use std::sync::atomic::Ordering;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sample_recording_response(payload: &[u8]) -> Vec<u8> {
    let mut good = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    )
    .into_bytes();
    good.extend_from_slice(payload);
    good
}

fn leftover_temp_parts(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".teams-graph-") && name.ends_with(".part"))
        })
        .collect()
}

fn sample_meeting_and_recording() -> (TeamsMeetingRef, MeetingArtifact) {
    let meeting = TeamsMeetingRef {
        meeting_id: "m-1".into(),
        organizer_user_id: None,
        join_web_url: None,
        calendar_event_id: None,
        thread_id: None,
        tenant_id: None,
        metadata: Map::new(),
    };
    let recording = MeetingArtifact {
        artifact_type: "recording".into(),
        artifact_id: "rec-1".into(),
        display_name: None,
        content_type: None,
        source_url: None,
        download_url: None,
        created_at: None,
        available_at: None,
        size_bytes: None,
        metadata: Map::new(),
    };
    (meeting, recording)
}

#[tokio::test]
async fn download_to_file_streams_retries_truncation_and_replaces_existing() {
    let truncated =
        b"HTTP/1.1 200 OK\r\nContent-Length: 40\r\nConnection: close\r\n\r\nshort".to_vec();
    let payload = b"\x00\x01recording-stream-body\xff";
    let good = sample_recording_response(payload);

    let (base_url, hits, handle) = spawn_raw_http_server(vec![Some(truncated), Some(good)]).await;
    let client = fast_client(direct_provider("direct"), base_url);

    let temp = tempfile::tempdir().unwrap();
    let nested = temp.path().join("nested");
    let destination = nested.join("meeting.mp4");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(&destination, b"stale-file").unwrap();
    // Pre-existing `<dest>.part` belongs to another caller and must not be touched.
    let unrelated_part = nested.join("meeting.mp4.part");
    std::fs::write(&unrelated_part, b"keep-me").unwrap();

    let result = client
        .download_to_file("/recordings/rec-1/content", &destination)
        .await
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    handle.await.unwrap();
    assert_eq!(result.path, destination);
    assert_eq!(result.size_bytes, payload.len() as u64);
    assert_eq!(result.content_type.as_deref(), Some("video/mp4"));
    assert_eq!(std::fs::read(&destination).unwrap(), payload);
    assert_eq!(std::fs::read(&unrelated_part).unwrap(), b"keep-me");
    assert!(leftover_temp_parts(&nested).is_empty());
}

#[tokio::test]
async fn download_exhausted_truncation_cleans_part_and_download_bytes_retries() {
    let truncated =
        b"HTTP/1.1 200 OK\r\nContent-Length: 40\r\nConnection: close\r\n\r\nshort".to_vec();
    let payload = b"\x00\x01recording-stream-body\xff";
    let good = sample_recording_response(payload);

    let temp = tempfile::tempdir().unwrap();
    let (trunc_url, trunc_hits, trunc_handle) =
        spawn_raw_http_server(vec![Some(truncated.clone()), Some(truncated.clone())]).await;
    let one_retry_client = MicrosoftGraphClient::new(direct_provider("direct"), trunc_url)
        .with_retry_policy(1, Duration::ZERO);
    let broken_dest = temp.path().join("broken.mp4");
    assert!(matches!(
        one_retry_client.download_to_file("/broken", &broken_dest).await,
        Err(TeamsPipelineError::Graph { status: 0, message })
            if message.starts_with("Graph download read failed:")
    ));
    assert_eq!(trunc_hits.load(Ordering::SeqCst), 2);
    trunc_handle.await.unwrap();
    assert!(!broken_dest.exists());
    assert!(leftover_temp_parts(temp.path()).is_empty());

    let (bytes_url, bytes_hits, bytes_handle) =
        spawn_raw_http_server(vec![Some(truncated), Some(good)]).await;
    let bytes_client = fast_client(direct_provider("direct"), bytes_url);
    assert_eq!(
        bytes_client.download_bytes("/bytes").await.unwrap(),
        payload
    );
    assert_eq!(bytes_hits.load(Ordering::SeqCst), 2);
    bytes_handle.await.unwrap();
}

#[tokio::test]
async fn download_to_file_validates_paths_urls_and_missing_tenant() {
    assert_eq!(download_parent_dir(Path::new("bare.mp4")), Path::new("."));
    assert_eq!(
        download_parent_dir(Path::new("sub/file.mp4")),
        Path::new("sub")
    );

    let server = MockServer::start().await;
    let temp = tempfile::tempdir().unwrap();
    let client = fast_client(direct_provider("direct"), format!("{}/v1.0", server.uri()));
    assert!(matches!(
        client.download_to_file("/any", Path::new("")).await,
        Err(TeamsPipelineError::Invalid(_))
    ));
    let uncreated = temp.path().join("must-not-exist").join("bare.mp4");
    assert!(matches!(
        client.download_to_file("https://[invalid", &uncreated).await,
        Err(TeamsPipelineError::Config(message)) if message.starts_with("invalid Graph URL:")
    ));
    assert!(!uncreated.parent().unwrap().exists());

    let mut missing_tenant = oauth_provider(server.uri());
    missing_tenant.config.tenant_id = None;
    let unconfigured = fast_client(missing_tenant, format!("{}/v1.0", server.uri()));
    assert!(matches!(
        unconfigured.get_json("/me", &[]).await,
        Err(TeamsPipelineError::Config(message)) if message == "MSGRAPH_TENANT_ID is missing."
    ));
}

#[tokio::test]
async fn backend_downloads_recording_to_file_and_cleans_up_promote_errors() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(
            "/v1.0/communications/onlineMeetings/m-1/recordings/rec-1/content",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "audio/mpeg")
                .set_body_bytes(b"audio-bytes".to_vec()),
        )
        .mount(&server)
        .await;

    let temp = tempfile::tempdir().unwrap();
    let client = fast_client(direct_provider("direct"), format!("{}/v1.0", server.uri()));
    let backend = MicrosoftGraphTeamsBackend::new(client);
    let (meeting, recording) = sample_meeting_and_recording();

    let nested_dest = temp.path().join("deep").join("dir").join("rec.mp3");
    let download = backend
        .download_recording_artifact_to_file(&meeting, &recording, &nested_dest)
        .await
        .unwrap();
    assert_eq!(download.size_bytes, 11);
    assert_eq!(download.content_type.as_deref(), Some("audio/mpeg"));
    assert_eq!(std::fs::read(&nested_dest).unwrap(), b"audio-bytes");
    assert!(leftover_temp_parts(nested_dest.parent().unwrap()).is_empty());

    let dir_dest = temp.path().join("existing-dir");
    std::fs::create_dir(&dir_dest).unwrap();
    assert!(matches!(
        backend
            .download_recording_artifact_to_file(&meeting, &recording, &dir_dest)
            .await,
        Err(TeamsPipelineError::Io(_))
    ));
    assert!(leftover_temp_parts(temp.path()).is_empty());
}

#[tokio::test]
async fn download_to_file_surfaces_temp_io_error_without_retrying() {
    let temp = tempfile::tempdir().unwrap();
    let vanishing_dir = temp.path().join("vanishing");
    let dest = vanishing_dir.join("clip.mp4");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let dir_for_server = vanishing_dir.clone();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0_u8; 1024];
        let _ = socket.read(&mut buf).await;
        // Remove parent directory after client's `create_dir_all` so `tempfile_in` fails with IO error.
        let _ = std::fs::remove_dir(&dir_for_server);
        let reply = sample_recording_response(b"audio");
        let _ = socket.write_all(&reply).await;
        let _ = socket.shutdown().await;
    });

    let client = fast_client(direct_provider("direct"), format!("http://{addr}"));
    assert!(matches!(
        client.download_to_file("/clip", &dest).await,
        Err(TeamsPipelineError::Io(_))
    ));
    server.await.unwrap();
}

#[test]
fn token_provider_from_env_rejects_partial_oauth_credentials() {
    struct RestoreEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            for (k, prev) in &self.0 {
                match prev {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    let _lock = crate::test_env::lock_env();
    let keys = [
        "MSGRAPH_ACCESS_TOKEN",
        "TEAMS_GRAPH_ACCESS_TOKEN",
        "MSGRAPH_TENANT_ID",
        "MSGRAPH_CLIENT_ID",
        "MSGRAPH_CLIENT_SECRET",
    ];
    let _restore = RestoreEnv(keys.iter().map(|k| (*k, std::env::var_os(k))).collect());

    for present in [
        &["MSGRAPH_TENANT_ID", "MSGRAPH_CLIENT_ID"][..],
        &["MSGRAPH_TENANT_ID", "MSGRAPH_CLIENT_SECRET"][..],
        &["MSGRAPH_CLIENT_ID", "MSGRAPH_CLIENT_SECRET"][..],
    ] {
        for k in keys {
            std::env::remove_var(k);
        }
        for k in present {
            std::env::set_var(k, "fixture-val");
        }
        assert!(matches!(
            MicrosoftGraphTokenProvider::from_env(),
            Err(TeamsPipelineError::Config(_))
        ));
    }
}
