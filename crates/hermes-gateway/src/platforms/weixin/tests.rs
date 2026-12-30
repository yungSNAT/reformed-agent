// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[cfg(test)]
mod weixin_crypto_tests {
    use super::*;

    #[test]
    fn parse_aes_key_raw_16_bytes() {
        let key: [u8; 16] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let b64 = base64::engine::general_purpose::STANDARD.encode(key);
        let out = parse_aes_key(&b64).unwrap();
        assert_eq!(out, key);
    }

    #[test]
    fn parse_aes_key_hex_payload_after_b64_decode() {
        let hex = "0123456789abcdef0123456789abcdef";
        let b64 = base64::engine::general_purpose::STANDARD.encode(hex.as_bytes());
        let out = parse_aes_key(&b64).unwrap();
        let expected: [u8; 16] = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
            0xcd, 0xef,
        ];
        assert_eq!(out, expected);
    }

    #[test]
    fn parse_aes_key_rejects_bad_input() {
        assert!(parse_aes_key("not-valid-base64!!!").is_err());
        assert!(parse_aes_key("Zg==").is_err());
    }

    #[test]
    fn aes128_ecb_roundtrip_short_plaintext() {
        let key: [u8; 16] = rand::random();
        let plain = b"hello-weixin-ilink";
        let ct = aes128_ecb_encrypt(plain, &key);
        assert_eq!(ct.len() % 16, 0);
        let back = aes128_ecb_decrypt(&ct, &key).unwrap();
        assert_eq!(back, plain);
    }

    #[test]
    fn aes128_ecb_roundtrip_block_aligned_plaintext() {
        let key: [u8; 16] = rand::random();
        let plain = [0xabu8; 32];
        let ct = aes128_ecb_encrypt(&plain, &key);
        let back = aes128_ecb_decrypt(&ct, &key).unwrap();
        assert_eq!(back, plain.as_slice());
    }

    #[test]
    fn aes128_ecb_decrypt_rejects_non_block_length() {
        let key: [u8; 16] = rand::random();
        assert!(aes128_ecb_decrypt(&[1u8; 15], &key).is_err());
    }
}

#[cfg(test)]
mod weixin_send_file_tests {
    use super::*;
    use std::io::Write;

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn sample_cfg(base: &str) -> WeixinConfig {
        WeixinConfig {
            account_id: "acc_test".into(),
            token: "tok_test".into(),
            base_url: base.into(),
            cdn_base_url: base.into(),
            dm_policy: "open".into(),
            group_policy: "disabled".into(),
            allow_from: vec![],
            group_allow_from: vec![],
            proxy: AdapterProxyConfig::default(),
        }
    }

    #[tokio::test]
    async fn a_local_image_is_sent_and_a_credential_file_is_not() {
        crate::platforms::helpers::file_image_check::check_file_images("/upload", |url, proxy| {
            WeChatAdapter::new(WeixinConfig {
                proxy,
                ..sample_cfg(&url)
            })
            .unwrap()
        })
        .await;
    }

    #[tokio::test]
    async fn only_a_successful_upload_can_supply_a_media_reference() {
        let mut file = tempfile::Builder::new()
            .suffix(".txt")
            .tempfile()
            .expect("file");
        file.write_all(b"attachment").expect("write");
        for (verb, status, header) in [
            ("POST", 403, true),
            ("POST", 200, false),
            ("PUT", 502, true),
            ("PUT", 500, false),
            ("PUT", 201, false),
        ] {
            let server = MockServer::start().await;
            let upload = if verb == "POST" {
                json!({"upload_param": "param"})
            } else {
                json!({"upload_full_url": format!("{}/upload", server.uri())})
            };
            Mock::given(path("/ilink/bot/getuploadurl"))
                .respond_with(ResponseTemplate::new(200).set_body_json(upload))
                .mount(&server)
                .await;
            let mut reply = ResponseTemplate::new(status);
            if header {
                reply = reply.insert_header("x-encrypted-param", "rejected");
            }
            Mock::given(method(verb))
                .and(path("/upload"))
                .respond_with(reply)
                .mount(&server)
                .await;
            Mock::given(path("/ilink/bot/sendmessage"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ret": 0})))
                .mount(&server)
                .await;
            let adapter = WeChatAdapter::new(sample_cfg(&server.uri())).expect("adapter");
            let result = adapter.send_ilink_file("target", file.path(), None).await;
            let requests = server.received_requests().await.expect("requests");
            assert_eq!(requests[1].url.path(), "/upload");
            if status == 201 {
                result.expect("a successful PUT can fall back to the file key");
                let upload: Value = serde_json::from_slice(&requests[0].body).expect("upload");
                let sent: Value = serde_json::from_slice(&requests[2].body).expect("send");
                let key = upload["filekey"].as_str().expect("file key");
                assert_eq!(
                    sent.pointer("/msg/item_list/0/file_item/media/encrypt_query_param")
                        .and_then(Value::as_str),
                    Some(key)
                );
            } else {
                assert!(
                    matches!(result, Err(GatewayError::ConnectionFailed(_))),
                    "{verb} {status}"
                );
                assert_eq!(
                    requests.len(),
                    2,
                    "{verb} {status} must stop before sending"
                );
            }
        }
    }

    #[tokio::test]
    async fn send_ilink_file_upload_param_path_end_to_end() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/ilink/bot/getuploadurl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ret": 0,
                "upload_param": "up_param_1"
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/upload"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-encrypted-param", "enc_param_2")
                    .set_body_string("ok"),
            )
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/ilink/bot/sendmessage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ret":0})))
            .mount(&server)
            .await;

        let mut tf = tempfile::Builder::new()
            .suffix(".txt")
            .tempfile()
            .expect("temp file");
        let plain = b"hello weixin send_file mock flow";
        tf.write_all(plain).expect("write plain");
        tf.flush().expect("flush");

        let adapter = WeChatAdapter::new(sample_cfg(&server.uri())).expect("adapter");
        adapter
            .send_ilink_file("wxid_target", tf.path(), None)
            .await
            .expect("send file");

        let requests = server.received_requests().await.expect("requests");

        let up_req = requests
            .iter()
            .find(|r| r.url.path() == "/ilink/bot/getuploadurl")
            .expect("getuploadurl request");
        let up_json: Value = serde_json::from_slice(&up_req.body).expect("upload json");
        assert_eq!(
            up_json.pointer("/to_user_id").and_then(|v| v.as_str()),
            Some("wxid_target")
        );
        assert_eq!(
            up_json.pointer("/media_type").and_then(|v| v.as_i64()),
            Some(MEDIA_FILE as i64)
        );
        assert_eq!(
            up_json.pointer("/rawsize").and_then(|v| v.as_u64()),
            Some(plain.len() as u64)
        );
        assert_eq!(
            up_json.pointer("/filesize").and_then(|v| v.as_u64()),
            Some(aes_padded_size(plain.len()) as u64)
        );
        let expected_md5 = WeChatAdapter::md5_hex(plain);
        assert_eq!(
            up_json.pointer("/rawfilemd5").and_then(|v| v.as_str()),
            Some(expected_md5.as_str())
        );
        let aes_hex = up_json
            .pointer("/aeskey")
            .and_then(|v| v.as_str())
            .expect("aeskey");
        assert_eq!(aes_hex.len(), 32);

        let cdn_req = requests
            .iter()
            .find(|r| r.url.path() == "/upload")
            .expect("cdn upload request");
        assert_eq!(
            cdn_req
                .url
                .query_pairs()
                .find(|(k, _)| k == "encrypted_query_param")
                .map(|(_, v)| v.to_string())
                .as_deref(),
            Some("up_param_1")
        );
        assert!(cdn_req
            .url
            .query_pairs()
            .any(|(k, v)| k == "filekey" && !v.is_empty()));
        assert_eq!(cdn_req.body.len() % 16, 0);
        assert_ne!(cdn_req.body, plain);

        let send_req = requests
            .iter()
            .find(|r| r.url.path() == "/ilink/bot/sendmessage")
            .expect("sendmessage request");
        let send_json: Value = serde_json::from_slice(&send_req.body).expect("send json");
        assert_eq!(
            send_json
                .pointer("/msg/to_user_id")
                .and_then(|v| v.as_str()),
            Some("wxid_target")
        );
        assert_eq!(
            send_json
                .pointer("/msg/item_list/0/type")
                .and_then(|v| v.as_i64()),
            Some(ITEM_FILE as i64)
        );
        assert_eq!(
            send_json
                .pointer("/msg/item_list/0/file_item/media/encrypt_query_param")
                .and_then(|v| v.as_str()),
            Some("enc_param_2")
        );
        let aes_b64 = send_json
            .pointer("/msg/item_list/0/file_item/media/aes_key")
            .and_then(|v| v.as_str())
            .expect("aes b64");
        let aes_raw = base64::engine::general_purpose::STANDARD
            .decode(aes_b64)
            .expect("decode aes key");
        assert_eq!(aes_raw.len(), 16);
    }
}

#[cfg(test)]
mod weixin_image_url_tests {
    use super::*;

    #[test]
    fn remote_image_file_name_keeps_extension() {
        let file_name = remote_image_file_name(
            "https://cdn.example.com/path/diagram.png?token=abc",
            Some("image/png"),
        );
        assert_eq!(file_name, "diagram.png");
    }

    #[test]
    fn remote_image_file_name_adds_extension_from_content_type() {
        let file_name =
            remote_image_file_name("https://cdn.example.com/path/diagram", Some("image/jpeg"));
        assert_eq!(file_name, "diagram.jpg");
    }

    #[test]
    fn image_fallback_text_with_caption() {
        let text = image_fallback_text("https://cdn.example.com/path/diagram", Some("Figure 1"));
        assert_eq!(text, "Figure 1\nhttps://cdn.example.com/path/diagram");
    }

    #[test]
    fn poll_errors_back_off_until_application_success() {
        let mut failures = 0;
        let mut delay = |response| {
            WeChatAdapter::poll_retry_delay(&response, &mut failures).map(|d| d.as_secs())
        };
        assert_eq!(delay(json!({"ret": 1})), Some(2));
        assert_eq!(delay(json!({"errcode": 1})), Some(2));
        assert_eq!(delay(json!({"ret": 1})), Some(30));
        assert_eq!(delay(json!({"errcode": SESSION_EXPIRED})), Some(600));
        assert_eq!(delay(json!({"ret": 0, "errcode": 0})), None);
        assert_eq!(delay(json!({"ret": 1})), Some(2));
    }

    #[tokio::test(start_paused = true)]
    async fn poll_loop_session_expired_sleep_and_missing_msgs_field() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let adapter = WeChatAdapter::new(WeixinConfig {
            account_id: "poll-edge-acct".into(),
            token: "tok".into(),
            base_url: base.clone(),
            cdn_base_url: base,
            dm_policy: "open".into(),
            group_policy: "disabled".into(),
            allow_from: vec![],
            group_allow_from: vec![],
            proxy: AdapterProxyConfig::default(),
        })
        .expect("adapter");
        let inner = adapter.inner.clone();
        inner.base.mark_running();
        let stopper = inner.clone();

        let server = tokio::spawn(async move {
            let mut times = Vec::with_capacity(2);
            for (idx, body) in [r#"{"ret":-14}"#, r#"{"ret":0}"#].into_iter().enumerate() {
                let (mut stream, _) = listener.accept().await.unwrap();
                times.push(tokio::time::Instant::now());
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                if idx == 1 {
                    stopper.base.mark_stopped();
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
                let _ = stream.shutdown().await;
            }
            times
        });

        tokio::time::timeout(
            std::time::Duration::from_secs(700),
            WeChatAdapter::poll_loop(inner),
        )
        .await
        .expect("poll_loop timed out");
        let times = tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .expect("mock server timed out")
            .unwrap();
        assert_eq!(times.len(), 2);
        let elapsed = times[1].duration_since(times[0]);
        assert!(
            elapsed >= std::time::Duration::from_secs(600),
            "expected >= 600s session-expired retry delay, got {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn media_response_is_read_up_to_the_cap() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let declared = |size: usize| {
            let body = "a".repeat(size);
            format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n{body}")
        };
        // 2 chunks, so that the cap has to count what came before.
        let chunked = |size: usize| {
            let (first, second) = ("a".repeat(40), "a".repeat(size - 40));
            format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n28\r\n{first}\r\n{:x}\r\n{second}\r\n0\r\n\r\n",
                second.len()
            )
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (reply, expected) in [
            (declared(64), Ok(64)),
            (
                declared(65),
                Err("weixin media Content-Length 65 exceeds cap 64"),
            ),
            (chunked(64), Ok(64)),
            (chunked(65), Err("weixin media body exceeds cap 64")),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/media", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let _ = stream.read(&mut [0u8; 1024]).await;
                let _ = stream.write_all(reply.as_bytes()).await;
                stream
            });
            let response = client.get(&url).send().await.unwrap();
            let read = WeChatAdapter::read_bounded_media_response(response, 64).await;
            match (read, expected) {
                (Ok(bytes), Ok(size)) => assert_eq!(bytes, "a".repeat(size).into_bytes()),
                (Err(GatewayError::ConnectionFailed(message)), Err(expected)) => {
                    assert_eq!(message, expected);
                }
                (read, expected) => panic!("{read:?} instead of {expected:?}"),
            }
            drop(server.await.unwrap());
        }
    }

    /// The proxy has a name that resolves to loopback, which only the configured proxy may.
    #[tokio::test]
    async fn a_download_through_the_configured_proxy_stops_at_the_shared_cap() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let cap = crate::media::DEFAULT_INBOUND_MEDIA_MAX_BYTES;
        for (size, expected) in [
            (cap, "weixin read body: ".to_string()),
            (
                cap + 1,
                format!("weixin media Content-Length {} exceeds cap {cap}", cap + 1),
            ),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let _ = stream.read(&mut [0u8; 4096]).await;
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n");
                stream.write_all(head.as_bytes()).await.unwrap();
                let _ = stream.shutdown().await;
                stream
            });
            let adapter = WeChatAdapter::new(WeixinConfig {
                account_id: "media-cap-acct".into(),
                token: "tok".into(),
                base_url: "http://127.0.0.1:1".into(),
                cdn_base_url: "http://127.0.0.1:1".into(),
                dm_policy: "open".into(),
                group_policy: "disabled".into(),
                allow_from: vec![],
                group_allow_from: vec![],
                proxy: AdapterProxyConfig {
                    http_proxy: Some(format!("http://localhost:{port}")),
                    socks_proxy: None,
                },
            })
            .expect("adapter");
            // A public address, so that the URL check passes. The proxy answers for it.
            let url = "http://93.184.216.34/media";
            let timeout = std::time::Duration::from_secs(30);
            let error = WeChatAdapter::download_bytes_http(&adapter.inner, url, timeout)
                .await
                .unwrap_err();
            assert!(
                matches!(&error, GatewayError::ConnectionFailed(m) if m.starts_with(&expected)),
                "{size}: {error}"
            );
            drop(server.await.unwrap());
        }
    }

    #[tokio::test]
    async fn media_client_refuses_a_name_that_resolves_to_loopback() {
        if crate::test_child::run_isolated_in_module(
            module_path!(),
            "media_client_refuses_a_name_that_resolves_to_loopback",
        ) {
            return;
        }
        for key in crate::media::MEDIA_PROXY_ENV_KEYS {
            std::env::remove_var(key);
        }
        std::env::set_var("HERMES_ALLOW_PRIVATE_URLS", "false");

        let server = wiremock::MockServer::start().await;
        let adapter = WeChatAdapter::new(WeixinConfig {
            account_id: "media-client-acct".into(),
            token: "tok".into(),
            base_url: server.uri(),
            cdn_base_url: server.uri(),
            dm_policy: "open".into(),
            group_policy: "disabled".into(),
            allow_from: vec![],
            group_allow_from: vec![],
            proxy: AdapterProxyConfig::default(),
        })
        .expect("adapter");
        let url = format!("http://localhost:{}/media", server.address().port());
        let error = adapter.inner.media.get(url).send().await.unwrap_err();
        assert!(
            format!("{error:?}").contains("BlockedDnsError"),
            "{error:?}"
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
