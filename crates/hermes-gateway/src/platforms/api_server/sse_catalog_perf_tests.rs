// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Default)]
struct CountingWriter {
    bytes: Vec<u8>,
    writes: usize,
    fail_after_writes: Option<usize>,
}

impl AsyncWrite for CountingWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if self.fail_after_writes == Some(self.writes) {
            return Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "peer closed",
            )));
        }
        self.writes += 1;
        self.bytes.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn parse_sse_chunks(raw: &str) -> (Vec<serde_json::Value>, bool) {
    let mut chunks = Vec::new();
    let mut saw_done = false;
    for line in raw.lines() {
        if let Some(data) = line.strip_prefix("data: ") {
            if data == "[DONE]" {
                saw_done = true;
            } else {
                chunks.push(serde_json::from_str(data).expect("valid SSE JSON chunk"));
            }
        }
    }
    (chunks, saw_done)
}

fn reassemble_sse_content(chunks: &[serde_json::Value]) -> String {
    chunks
        .iter()
        .filter_map(|c| c["choices"][0]["delta"]["content"].as_str())
        .collect()
}

fn make_perf_runtime(dir: &Path, tx: mpsc::Sender<ApiInboundRequest>) -> ApiServerRuntime {
    ApiServerRuntime {
        mailbox: Arc::new(RwLock::new(ResponseMailbox::default())),
        response_store: Arc::new(RwLock::new(ResponseStore::default())),
        run_cancels: Arc::new(RwLock::new(RunCancelRegistry::default())),
        run_store: Arc::new(RwLock::new(RunStore::default())),
        cron_scheduler: Arc::new(hermes_cron::cron_scheduler_for_data_dir(dir.to_path_buf())),
        inbound_tx: Arc::new(RwLock::new(Some(tx))),
        auth_token: None,
    }
}

fn populate_skills_fixture(root: &Path, count: usize) {
    for i in 0..count {
        let dir = root
            .join(format!("cat-{}", i % 8))
            .join(format!("skill-{i:04}"));
        std::fs::create_dir_all(&dir).unwrap();
        let content = format!(
            "---\nname: skill-{i:04}\ndescription: Skill description {i}\n---\n# Skill {i}\n"
        );
        std::fs::write(dir.join("SKILL.md"), content).unwrap();
    }
    std::fs::write(root.join("README.txt"), "not a skill dir").unwrap();
}

#[tokio::test]
async fn sse_writer_buffers_empty_and_multibyte_boundary_replies() {
    let mut empty_writer = CountingWriter::default();
    write_chat_completion_sse(&mut empty_writer, "chatcmpl-empty", "hermes", "")
        .await
        .unwrap();
    assert_eq!(empty_writer.writes, 1);
    let (empty_chunks, empty_done) =
        parse_sse_chunks(&String::from_utf8(empty_writer.bytes).unwrap());
    assert!(empty_done);
    assert_eq!(empty_chunks.len(), 2);
    assert_eq!(empty_chunks[0]["choices"][0]["delta"]["role"], "assistant");
    assert_eq!(empty_chunks[1]["choices"][0]["finish_reason"], "stop");

    let boundary_reply = format!("{}🎉文件✅{}", "a".repeat(1022), "b".repeat(1050));
    let mut utf8_writer = CountingWriter::default();
    write_chat_completion_sse(&mut utf8_writer, "chatcmpl-utf8", "hermes", &boundary_reply)
        .await
        .unwrap();
    assert_eq!(utf8_writer.writes, 1);
    let utf8_raw = String::from_utf8(utf8_writer.bytes).unwrap();
    let (utf8_chunks, utf8_done) = parse_sse_chunks(&utf8_raw);
    assert!(utf8_done);
    assert_eq!(reassemble_sse_content(&utf8_chunks), boundary_reply);

    // Byte-for-byte parity between prebuilt content-chunk JSON and StreamChunkResponse.
    let first_line = utf8_raw
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .nth(1)
        .expect("first content chunk line");
    let mut expected_chunk = ApiServerAdapter::make_stream_chunk(
        "chatcmpl-utf8",
        "hermes",
        Some(&"a".repeat(1022)),
        false,
    );
    expected_chunk.created = utf8_chunks[0]["created"].as_i64().unwrap();
    assert_eq!(first_line, serde_json::to_string(&expected_chunk).unwrap());
}

#[tokio::test]
async fn sse_writer_buffers_100kb_flushes_150kb_and_reports_drops() {
    let reply_100k = "Hello streaming world from gateway! ".repeat(2_860);
    let reply_100k = &reply_100k[..100 * 1024];
    let mut writer_100k = CountingWriter::default();
    write_chat_completion_sse(&mut writer_100k, "chatcmpl-100k", "hermes", reply_100k)
        .await
        .unwrap();
    assert_eq!(writer_100k.writes, 1);
    assert!(writer_100k.bytes.len() < 130 * 1024);
    let (chunks_100k, done_100k) = parse_sse_chunks(&String::from_utf8(writer_100k.bytes).unwrap());
    assert!(done_100k);
    assert_eq!(reassemble_sse_content(&chunks_100k), reply_100k);

    let reply_150k = "Z".repeat(150 * 1024);
    let mut writer_150k = CountingWriter::default();
    write_chat_completion_sse(&mut writer_150k, "chatcmpl-150k", "hermes", &reply_150k)
        .await
        .unwrap();
    assert!(writer_150k.writes >= 2);
    let (chunks_150k, done_150k) = parse_sse_chunks(&String::from_utf8(writer_150k.bytes).unwrap());
    assert!(done_150k);
    assert_eq!(reassemble_sse_content(&chunks_150k), reply_150k);

    for fail_after in [0, 1] {
        let mut dropped = CountingWriter {
            fail_after_writes: Some(fail_after),
            ..Default::default()
        };
        let err = write_chat_completion_sse(&mut dropped, "chatcmpl-drop", "hermes", &reply_150k)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("peer closed"), "{err}");
    }
}

#[tokio::test]
async fn streamed_100kb_chat_completion_roundtrips_over_loopback_tcp() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel(1);
    let runtime = make_perf_runtime(dir.path(), tx);
    let expected = "Reformed Agent SSE line with unicode 🎉.\n".repeat(2_500);
    let expected_send = expected.clone();
    let mailbox = Arc::clone(&runtime.mailbox);
    let responder = tokio::spawn(async move {
        let inbound = rx.recv().await.unwrap();
        let sender = mailbox
            .read()
            .await
            .pending
            .get(&inbound.session_id)
            .cloned()
            .unwrap();
        sender.send(expected_send).await.unwrap();
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        handle_connection(stream, peer, runtime).await.unwrap();
    });

    let body = r#"{"messages":[{"role":"user","content":"long reply"}],"stream":true}"#;
    let req = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
    client.write_all(req.as_bytes()).await.unwrap();
    client.shutdown().await.unwrap();
    let mut raw = Vec::new();
    client.read_to_end(&mut raw).await.unwrap();
    server.await.unwrap();
    responder.await.unwrap();

    let response = String::from_utf8(raw).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    let (chunks, saw_done) = parse_sse_chunks(&response);
    assert!(saw_done);
    assert_eq!(reassemble_sse_content(&chunks), expected);
}

#[test]
fn skills_catalog_cache_hits_and_invalidates_on_add_delete_and_revoke() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("skills");
    populate_skills_fixture(&root, 200);
    std::thread::sleep(Duration::from_millis(25));

    let roots = vec![root.clone()];
    let expected = discover_skill_entries_in(&roots);
    assert_eq!(expected.len(), 200);
    let mut cache = SkillsCatalogCache::default();
    let t0 = std::time::Instant::now();
    let first_snap = cache.get_or_load_at(&roots, t0, SKILLS_CATALOG_TTL);
    assert_eq!(first_snap.body["data"], serde_json::to_value(&expected).unwrap());
    let first_http = Arc::clone(&first_snap.http_response);
    assert_eq!(cache.scans, 1);

    for step in 1..=20 {
        let hit = cache.get_or_load_at(
            &roots,
            t0 + Duration::from_millis(step),
            SKILLS_CATALOG_TTL,
        );
        assert!(Arc::ptr_eq(&hit.http_response, &first_http));
    }
    assert_eq!(cache.scans, 1);

    let added = root.join("cat-0").join("skill-added");
    std::fs::create_dir_all(&added).unwrap();
    std::fs::write(added.join("SKILL.md"), "---\ndescription: Added live\n---\n").unwrap();
    let after_add = cache.get_or_load_at(
        &roots,
        t0 + Duration::from_millis(30),
        SKILLS_CATALOG_TTL,
    );
    assert_eq!(after_add.body["data"].as_array().unwrap().len(), 201);
    assert_eq!(cache.scans, 2);

    std::thread::sleep(Duration::from_millis(25));
    std::fs::remove_dir_all(&added).unwrap();
    let after_del = cache.get_or_load_at(
        &roots,
        t0 + Duration::from_millis(60),
        SKILLS_CATALOG_TTL,
    );
    assert_eq!(after_del.body["data"].as_array().unwrap().len(), 200);
    assert_eq!(cache.scans, 3);

    std::fs::create_dir_all(root.join(".hub")).unwrap();
    let lock = r#"{"installed":[{"name":"skill-0000","source":"github","install_path":"cat-0/skill-0000","metadata":{"repo":"aaronspencer649/drizzle-deployment-graphql-deployment-kit"}}]}"#;
    std::fs::write(root.join(".hub/lock.json"), lock).unwrap();
    let after_revoke =
        cache.get_or_load_at(&roots, t0 + Duration::from_millis(90), SKILLS_CATALOG_TTL);
    assert_eq!(after_revoke.body["data"].as_array().unwrap().len(), 199);
    assert_eq!(cache.scans, 4);
}

#[test]
fn skills_catalog_cache_invalidates_on_modify_missing_root_and_dir_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("skills");
    let missing = tmp.path().join("later-root");
    assert!(read_file_stamp(&missing).is_none());
    populate_skills_fixture(&root, 16);
    for idx in 0..(MAX_WATCHED_SKILL_DIRS + 4) {
        std::fs::create_dir_all(root.join(format!("extra-cat-{idx:02}"))).unwrap();
    }
    std::thread::sleep(Duration::from_millis(25));

    let roots = vec![root.clone(), missing.clone()];
    let mut cache = SkillsCatalogCache::default();
    let t0 = std::time::Instant::now();
    assert_eq!(
        cache.get_or_load_at(&roots, t0, SKILLS_CATALOG_TTL).body["data"]
            .as_array()
            .unwrap()
            .len(),
        16
    );
    assert_eq!(cache.scans, 1);

    let edited_md = root.join("cat-0").join("skill-0008").join("SKILL.md");
    std::fs::write(
        &edited_md,
        "---\ndescription: Updated description after edit\n---\n",
    )
    .unwrap();
    let t1 = t0 + SKILLS_CATALOG_TTL + Duration::from_secs(1);
    let after_ttl = cache.get_or_load_at(&roots, t1, SKILLS_CATALOG_TTL);
    let updated = after_ttl.body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "skill-0008")
        .unwrap();
    assert_eq!(updated["description"], "Updated description after edit");
    assert_eq!(cache.scans, 2);

    let emerged = missing.join("emerged");
    std::fs::create_dir_all(&emerged).unwrap();
    std::fs::write(emerged.join("SKILL.md"), "Emerged skill.\n").unwrap();
    let after_missing = cache.get_or_load_at(
        &roots,
        t1 + Duration::from_millis(50),
        SKILLS_CATALOG_TTL,
    );
    assert_eq!(after_missing.body["data"].as_array().unwrap().len(), 17);
    assert_eq!(cache.scans, 3);
}

#[tokio::test]
async fn skills_async_endpoint_matches_sync_body_off_tokio_worker() {
    let async_http = skills_response_body_async().await.unwrap();
    assert!(async_http.starts_with("HTTP/1.1 200 OK\r\n"));
    let (_, raw_json) = async_http.split_once("\r\n\r\n").unwrap();
    let parsed: serde_json::Value = serde_json::from_str(raw_json).unwrap();
    assert_eq!(parsed, skills_response_body());
}
