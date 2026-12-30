// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Signed requests sent to the callback handler.

use super::*;
use aes::cipher::BlockEncrypt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub(super) fn fresh_ts() -> &'static str {
    static TS_VAL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TS_VAL.get_or_init(|| jiff::Timestamp::now().as_second().to_string())
}

pub(super) struct ProcessTimestamp;

impl std::fmt::Display for ProcessTimestamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(fresh_ts())
    }
}

pub(super) const TS: ProcessTimestamp = ProcessTimestamp;
pub(super) const PATH: &str = "/wecom/callback";

pub(super) type Inbound = Arc<RwLock<Option<mpsc::Sender<IncomingMessage>>>>;
pub(super) type Seen = Arc<RwLock<HashMap<String, Instant>>>;

/// A nonce generated once per test process, so no cryptographic value is hard-coded.
pub(super) fn nonce() -> &'static str {
    static NONCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NONCE.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

/// Formats as the per-process nonce, so format strings can name it inline.
pub(super) struct ProcessNonce;

impl std::fmt::Display for ProcessNonce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(nonce())
    }
}

pub(super) const NONCE: ProcessNonce = ProcessNonce;

/// A key per seed, salted once per test process: stable within a run, never hard-coded.
pub(super) fn key_bytes(seed: u8) -> [u8; 32] {
    static SALT: std::sync::OnceLock<[u8; 16]> = std::sync::OnceLock::new();
    let salt = SALT.get_or_init(|| uuid::Uuid::new_v4().into_bytes());
    std::array::from_fn(|i| seed.wrapping_add(i as u8) ^ salt[i % 16])
}

pub(super) fn encoding_key(key: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD
        .encode(key)
        .trim_end_matches('=')
        .to_string()
}

pub(super) fn make_app(name: &str, corp_id: &str, seed: u8) -> WeComCallbackApp {
    WeComCallbackApp {
        name: name.to_string(),
        corp_id: corp_id.to_string(),
        corp_secret: "secret".to_string(),
        agent_id: "100001".to_string(),
        token: "token-abc".to_string(),
        encoding_aes_key: encoding_key(&key_bytes(seed)),
    }
}

pub(super) fn pad32(mut data: Vec<u8>) -> Vec<u8> {
    let pad = 32 - data.len() % 32;
    let new_len = data.len() + pad;
    data.resize(new_len, pad as u8);
    data
}

pub(super) fn build_plain(xml: &[u8], xml_len: u32, receive_id: &[u8]) -> Vec<u8> {
    let mut v = vec![9u8; 16];
    v.extend_from_slice(&xml_len.to_be_bytes());
    v.extend_from_slice(xml);
    v.extend_from_slice(receive_id);
    pad32(v)
}

pub(super) fn cbc_encrypt(key: &[u8; 32], plain: &[u8]) -> String {
    assert_eq!(plain.len() % 16, 0);
    let aes = Aes256::new(GenericArray::from_slice(key));
    let mut prev = key[..16].to_vec();
    let mut out = Vec::with_capacity(plain.len());
    for block in plain.chunks(16) {
        let mut b = GenericArray::clone_from_slice(block);
        for (x, p) in b.iter_mut().zip(prev.iter()) {
            *x ^= *p;
        }
        aes.encrypt_block(&mut b);
        prev.copy_from_slice(&b);
        out.extend_from_slice(&b);
    }
    base64::engine::general_purpose::STANDARD.encode(out)
}

pub(super) fn encrypt_xml(seed: u8, xml: &str, receive_id: &str) -> String {
    let plain = build_plain(xml.as_bytes(), xml.len() as u32, receive_id.as_bytes());
    cbc_encrypt(&key_bytes(seed), &plain)
}

pub(super) fn sign(app: &WeComCallbackApp, enc: &str) -> String {
    WeComCallbackAdapter::sha1_signature(&app.token, fresh_ts(), nonce(), enc)
}

pub(super) fn new_state() -> (Inbound, mpsc::Receiver<IncomingMessage>, Seen) {
    let (tx, rx) = mpsc::channel(8);
    (
        Arc::new(RwLock::new(Some(tx))),
        rx,
        Arc::new(RwLock::new(HashMap::new())),
    )
}

pub(super) async fn exchange(
    apps: &[WeComCallbackApp],
    request: &[u8],
    inbound: Inbound,
    seen: Seen,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(addr).await.unwrap();
    let (server, peer) = listener.accept().await.unwrap();
    client.write_all(request).await.unwrap();
    handle_callback_request(server, peer, apps, PATH, inbound, seen)
        .await
        .expect("handler should succeed");
    let mut out = Vec::new();
    client.read_to_end(&mut out).await.unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn post_request(app: &WeComCallbackApp, seed: u8, xml: &str) -> Vec<u8> {
    let enc = encrypt_xml(seed, xml, &app.corp_id);
    let sig = sign(app, &enc);
    let body = format!(
        "<xml><ToUserName>{}</ToUserName><Encrypt>{enc}</Encrypt></xml>",
        app.corp_id
    );
    format!(
        "POST {PATH}?msg_signature={sig}&timestamp={TS}&nonce={NONCE} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[tokio::test]
async fn a_signed_request_with_a_stale_timestamp_is_refused() {
    let app = make_app("a", "ww_test", 1);
    let xml = "<xml><FromUserName>alice</FromUserName><MsgType>text</MsgType><Content>hi</Content><MsgId>m-1</MsgId></xml>";
    let enc = encrypt_xml(1, xml, &app.corp_id);
    let now = jiff::Timestamp::now().as_second();
    let (inbound, mut rx, seen) = new_state();
    for method in ["GET", "POST"] {
        for (skew, status) in [(0, "200"), (-400, "403"), (400, "403")] {
            let ts = (now + skew).to_string();
            let sig = WeComCallbackAdapter::sha1_signature(&app.token, &ts, nonce(), &enc);
            let body = format!("<xml><Encrypt>{enc}</Encrypt></xml>");
            let request = format!(
                "{method} {PATH}?msg_signature={sig}&timestamp={ts}&nonce={NONCE}&echostr={} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
                urlencoding::encode(&enc),
                body.len()
            );
            let apps = std::slice::from_ref(&app);
            let r = exchange(apps, request.as_bytes(), inbound.clone(), seen.clone()).await;
            assert_eq!(r.split(' ').nth(1), Some(status), "{method} {skew}: {r}");
        }
    }
    assert_eq!(rx.try_recv().expect("the fresh message").text, "hi");
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn new_messages_are_put_off_while_too_many_are_remembered() {
    let app = make_app("a", "ww_test", 1);
    let (inbound, mut rx, seen) = new_state();
    let now = Instant::now();
    let earlier = (1..200_000).map(|idx| (format!("earlier-{idx}"), now));
    seen.write().await.extend(earlier);
    let (logged, _guard) = crate::test_support::capture_logs();
    for (id, status) in [("m-1", "200"), ("m-2", "503"), ("m-1", "200")] {
        let xml = format!("<xml><FromUserName>alice</FromUserName><MsgType>text</MsgType><Content>hi</Content><MsgId>{id}</MsgId></xml>");
        let request = post_request(&app, 1, &xml);
        let apps = std::slice::from_ref(&app);
        let r = exchange(apps, &request, inbound.clone(), seen.clone()).await;
        assert_eq!(r.split(' ').nth(1), Some(status), "{id}: {r}");
    }
    let message = rx.try_recv().expect("the message that fitted");
    assert_eq!(message.message_id.as_deref(), Some("m-1"));
    assert!(rx.try_recv().is_err());
    assert_eq!(seen.read().await.len(), 200_000);
    let warning = "Refusing a WeCom callback: too many arrived in the last 11 minutes";
    let warnings = logged.lock().unwrap().clone();
    assert_eq!(warnings.iter().filter(|m| *m == warning).count(), 1);
}

#[tokio::test]
async fn a_chunked_message_is_accepted_with_or_without_a_trailer() {
    let app = make_app("a", "ww_test", 1);
    let (inbound, mut rx, seen) = new_state();
    for (id, trailer) in [("m-1", ""), ("m-2", "X-Trace: 1\r\n")] {
        let xml = format!("<xml><FromUserName>alice</FromUserName><MsgType>text</MsgType><Content>hi</Content><MsgId>{id}</MsgId></xml>");
        let enc = encrypt_xml(1, &xml, &app.corp_id);
        let sig = sign(&app, &enc);
        // The first chunk ends in a blank line, which must not end the read.
        let (first, second) = ("<xml>\r\n", format!("<Encrypt>{enc}</Encrypt></xml>"));
        let request = format!(
            "POST {PATH}?msg_signature={sig}&timestamp={TS}&nonce={NONCE} HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{first}\r\n{:x}\r\n{second}\r\n0\r\n{trailer}\r\n",
            first.len(),
            second.len()
        );
        let apps = std::slice::from_ref(&app);
        let r = exchange(apps, request.as_bytes(), inbound.clone(), seen.clone()).await;
        assert!(r.starts_with("HTTP/1.1 200 OK"), "{id}: {r}");
        let message = rx.try_recv().expect("the message");
        assert_eq!(message.message_id.as_deref(), Some(id));
    }
}
