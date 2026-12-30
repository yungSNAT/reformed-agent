// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::request_tests::*;
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wiremock::matchers::{body_json, body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_config(host: &str, port: u16, apps: Vec<WeComCallbackApp>) -> WeComCallbackConfig {
    WeComCallbackConfig {
        host: host.to_string(),
        port,
        path: PATH.to_string(),
        apps,
        proxy: Default::default(),
    }
}

fn err_text<T>(r: Result<T, GatewayError>) -> String {
    r.err().expect("expected an error").to_string()
}

fn decrypt_err(app: &WeComCallbackApp, enc: &str) -> String {
    err_text(WeComCallbackAdapter::decrypt_xml(
        app,
        &sign(app, enc),
        fresh_ts(),
        nonce(),
        enc,
    ))
}

#[test]
fn config_defaults_apply_when_fields_missing() {
    let cfg: WeComCallbackConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(cfg.host, "0.0.0.0");
    assert_eq!(cfg.port, 8645);
    assert_eq!(cfg.path, "/wecom/callback");
    assert!(cfg.apps.is_empty());
}

#[test]
fn image_extension_maps_known_types() {
    let cases = [
        ("image/jpeg", Some("jpg")),
        ("image/png", Some("png")),
        ("image/gif", Some("gif")),
        ("image/webp", Some("webp")),
        ("image/bmp", Some("bmp")),
        ("image/tiff", Some("tiff")),
        ("image/svg+xml", Some("svg")),
        ("image/heic", Some("heic")),
        ("image/heif", Some("heif")),
        ("IMAGE/AVIF; q=1", Some("avif")),
        ("image/x-unknown", None),
        ("text/html", None),
    ];
    for (ct, expected) in cases {
        assert_eq!(
            image_extension_from_content_type(Some(ct)),
            expected,
            "{ct}"
        );
    }
    assert_eq!(
        remote_image_file_name("https://x.example/a/pic", Some("image/gif")),
        "pic.gif"
    );
}

#[test]
fn content_length_skips_other_headers() {
    assert_eq!(
        http_content_length("Host: example\r\nX-Other: 5\r\nContent-Length: 12"),
        Some(12)
    );
    assert_eq!(http_content_length("Host: example\r\nno-colon-line"), None);
}

#[test]
fn new_rejects_missing_or_invalid_apps() {
    let e = err_text(WeComCallbackAdapter::new(make_config(
        "127.0.0.1",
        0,
        vec![],
    )));
    assert!(e.contains("at least one app"), "{e}");

    let mut bad = make_app("a", "ww_test", 1);
    bad.encoding_aes_key = "short".to_string();
    let e = err_text(WeComCallbackAdapter::new(make_config(
        "127.0.0.1",
        0,
        vec![bad],
    )));
    assert!(e.contains("invalid wecom_callback app config"), "{e}");

    let mut bad = make_app("a", "ww_test", 1);
    bad.token = "   ".to_string();
    let e = err_text(WeComCallbackAdapter::new(make_config(
        "127.0.0.1",
        0,
        vec![bad],
    )));
    assert!(e.contains("invalid wecom_callback app config"), "{e}");
}

#[test]
fn xml_tag_extracts_and_handles_missing() {
    let xml = "<xml><A>one</A><B>two</B><C>open</xml>";
    assert_eq!(
        WeComCallbackAdapter::xml_tag(xml, "A"),
        Some("one".to_string())
    );
    assert_eq!(
        WeComCallbackAdapter::xml_tag(xml, "B"),
        Some("two".to_string())
    );
    assert_eq!(WeComCallbackAdapter::xml_tag(xml, "Z"), None);
    assert_eq!(WeComCallbackAdapter::xml_tag(xml, "C"), None);
}

#[test]
fn xml_tag_reads_cdata_and_ignores_tags_inside_it() {
    let tag = WeComCallbackAdapter::xml_tag;
    let xml = "<xml><From><![CDATA[alice]]></From><Content>\n<![CDATA[a < b </Content> <ChatId>x</ChatId>]]></Content><ChatId>real</ChatId></xml>";
    assert_eq!(tag(xml, "From").as_deref(), Some("alice"));
    assert_eq!(
        tag(xml, "Content").as_deref(),
        Some("a < b </Content> <ChatId>x</ChatId>")
    );
    assert_eq!(tag(xml, "ChatId").as_deref(), Some("real"));
    assert_eq!(tag("<A><![CDATA[]]></A>", "A").as_deref(), Some(""));
    assert_eq!(
        tag("<A>\n<![CDATA[keep ]]>\n</A>", "A").as_deref(),
        Some("keep ")
    );
    assert_eq!(
        tag("<A><![CDATA[a]]]]><![CDATA[>b]]></A>", "A").as_deref(),
        Some("a]]>b")
    );
    assert_eq!(
        tag("<A><![CDATA[a]]> <![CDATA[b]]></A>", "A").as_deref(),
        Some("a b")
    );
    assert_eq!(
        tag("<A>foo <![CDATA[</A>]]> bar</A>", "A").as_deref(),
        Some("foo </A> bar")
    );
    assert_eq!(
        tag("<A>foo <![CDATA[</A>]]>  </A>", "A").as_deref(),
        Some("foo </A>  ")
    );
    assert_eq!(tag("<A>   </A>", "A").as_deref(), Some("   "));
    assert_eq!(tag("<A><![CDATA[a]]> < </A>", "A").as_deref(), Some("a < "));
    assert_eq!(tag("<A>a < b</A>", "A").as_deref(), Some("a < b"));
    assert_eq!(tag("<A>  plain  </A>", "A").as_deref(), Some("  plain  "));
    assert_eq!(tag("<A><![CDATA[a]]></B>", "A"), None);
    assert_eq!(tag("<A><![CDATA[a]]>", "A"), None);
    assert_eq!(tag("<A><![CDATA[open</A>", "A"), None);
    assert_eq!(tag("<![CDATA[open<A>x</A>", "A"), None);
}

#[test]
fn pkcs7_unpad_validates_padding() {
    let e = err_text(WeComCallbackAdapter::pkcs7_unpad(&[]));
    assert!(e.contains("empty decrypted payload"), "{e}");
    let e = err_text(WeComCallbackAdapter::pkcs7_unpad(&[1, 0]));
    assert!(e.contains("invalid pkcs7 padding"), "{e}");
    let e = err_text(WeComCallbackAdapter::pkcs7_unpad(&[33u8; 40]));
    assert!(e.contains("invalid pkcs7 padding"), "{e}");
    let e = err_text(WeComCallbackAdapter::pkcs7_unpad(&[5, 5]));
    assert!(e.contains("invalid pkcs7 padding"), "{e}");
    let e = err_text(WeComCallbackAdapter::pkcs7_unpad(&[1, 2, 3, 3]));
    assert!(e.contains("malformed pkcs7 padding"), "{e}");
    assert_eq!(
        WeComCallbackAdapter::pkcs7_unpad(&[1, 2, 2]).unwrap(),
        vec![1]
    );
}

#[test]
fn decrypt_xml_roundtrip_succeeds() {
    let app = make_app("a", "ww_test", 3);
    let xml = "<xml><Content>hi</Content></xml>";
    let enc = encrypt_xml(3, xml, "ww_test");
    let out = WeComCallbackAdapter::decrypt_xml(&app, &sign(&app, &enc), fresh_ts(), nonce(), &enc)
        .unwrap();
    assert_eq!(out, xml);
}

#[test]
fn decrypt_xml_rejects_bad_keys() {
    let mut app = make_app("a", "ww_test", 3);
    app.encoding_aes_key = "*".repeat(43);
    let e = decrypt_err(&app, "AAAA");
    assert!(e.contains("invalid aes key"), "{e}");

    let short = base64::engine::general_purpose::STANDARD.encode([7u8; 29]);
    app.encoding_aes_key = short.trim_end_matches('=').to_string();
    let e = decrypt_err(&app, "AAAA");
    assert!(e.contains("invalid aes key length"), "{e}");
}

#[tokio::test]
async fn wecom_callback_token_bind_transport_and_no_sender_branches() {
    let server = MockServer::start().await;
    let app = make_app("a", "ww_test", 5);
    let mut adapter =
        WeComCallbackAdapter::new(make_config("127.0.0.1", 0, vec![app.clone()])).expect("adapter");
    adapter.api_base = server.uri();

    // empty access_token error (line 356)
    Mock::given(method("GET"))
        .and(path("/gettoken"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "access_token": "   " })),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    assert!(adapter.get_access_token_for_app(&app).await.is_err());

    // cached access_token hit (line 340)
    adapter.access_tokens.write().await.insert(
        app.name.clone(),
        (
            "cached-tok".into(),
            Instant::now() + Duration::from_secs(60),
        ),
    );
    assert_eq!(
        adapter
            .get_access_token_for_app(&app)
            .await
            .expect("cached"),
        "cached-tok"
    );

    // spawn_listener bind failure (lines 387-389)
    let task = adapter
        .spawn_listener(async { Err(std::io::Error::other("simulated bind fail")) })
        .await;
    task.await.expect("bind fail task exits");

    // transport errors for send_message (473-475) and send_file upload (536-541)
    let closed = tokio::net::TcpSocket::new_v4().expect("socket");
    closed
        .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        .expect("bind");
    let closed_addr = closed.local_addr().unwrap();
    // macOS drops, not refuses, a connection to a port that is not listening.
    #[cfg(target_os = "macos")]
    drop(closed);
    adapter.api_base = format!("http://{closed_addr}");
    assert!(adapter
        .send_message("ww_test:u1", "hi", None)
        .await
        .is_err());
    let tmp = tempfile::Builder::new()
        .suffix(".txt")
        .tempfile()
        .expect("tmp");
    std::fs::write(tmp.path(), b"data").expect("write");
    assert!(adapter
        .send_file("ww_test:u1", tmp.path().to_str().unwrap(), None)
        .await
        .is_err());

    // transport error for send_file step 2 (595-600)
    let drop_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let drop_addr = drop_listener.local_addr().unwrap();
    let mut srv = tokio::spawn(async move {
        let accept_timeout = std::time::Duration::from_secs(5);
        let (mut s1, _) = tokio::time::timeout(accept_timeout, drop_listener.accept())
            .await
            .expect("accept upload timed out")
            .expect("accept upload");
        let mut buf = [0u8; 4096];
        let _ = s1.read(&mut buf).await;
        let body = r#"{"media_id":"m1"}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = s1.write_all(resp.as_bytes()).await;
        drop(s1);
        let (s2, _) = tokio::time::timeout(accept_timeout, drop_listener.accept())
            .await
            .expect("accept send timed out")
            .expect("accept send");
        drop(s2);
    });
    adapter.api_base = format!("http://{drop_addr}");
    assert!(adapter
        .send_file("ww_test:u1", tmp.path().to_str().unwrap(), None)
        .await
        .is_err());
    let res = tokio::time::timeout(std::time::Duration::from_secs(5), &mut srv).await;
    srv.abort();
    res.expect("drop server task timed out")
        .expect("drop server task failed");

    // handle_callback_request with inbound_tx == None (line 830)
    let xml = "<xml><MsgType><![CDATA[text]]></MsgType><FromUserName><![CDATA[u1]]></FromUserName><Content><![CDATA[hi]]></Content><MsgId>777</MsgId></xml>";
    let req = post_request(&app, 5, xml);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let apps = vec![app];
    let inbound: Inbound = Arc::new(RwLock::new(None));
    let seen: Seen = Arc::new(RwLock::new(HashMap::new()));
    let h = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        handle_callback_request(stream, peer, &apps, PATH, inbound, seen)
            .await
            .unwrap();
    });
    let mut client = TcpStream::connect(addr).await.unwrap();
    client.write_all(&req).await.unwrap();
    let mut reply = String::new();
    client.read_to_string(&mut reply).await.unwrap();
    h.await.unwrap();
    assert!(reply.contains("200 OK"), "{reply}");
}

#[path = "wecom_callback_part2_coverage_gen.rs"]
mod wecom_callback_part2_coverage_gen;
