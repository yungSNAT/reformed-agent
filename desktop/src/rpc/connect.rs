//! Loopback WebSocket connection, subprotocol verification, and `gateway.ready` handshake.

use std::future::Future;
use std::time::Duration;

use futures_util::StreamExt;
use tokio::net::TcpStream;
use tokio::time;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::handshake::client::Response;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::Request;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use zeroize::Zeroizing;

use crate::gateway::GATEWAY_PROTOCOL;
use crate::rpc::error::RpcError;
use crate::rpc::token::GatewayToken;
use crate::rpc::wire;
use crate::rpc::wire::LoopbackTarget;

/// Established loopback WebSocket stream.
pub type WsStream = WebSocketStream<TcpStream>;

/// Bounds and timeouts governing one loopback gateway RPC connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RpcConfig {
    pub max_frame_bytes: usize,
    pub max_pending: usize,
    pub handshake_timeout: Duration,
    pub write_timeout: Duration,
    pub request_timeout: Duration,
    pub close_timeout: Duration,
    pub event_capacity: usize,
}

impl Default for RpcConfig {
    fn default() -> Self {
        Self {
            max_frame_bytes: 16 << 20,
            max_pending: 64,
            handshake_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(30),
            close_timeout: Duration::from_secs(1),
            event_capacity: 1024,
        }
    }
}

/// Dials a strictly loopback gateway, negotiates `hermes-gateway-v1`, and validates the
/// initial `gateway.ready` announcement.
pub async fn open_websocket(
    target: &LoopbackTarget,
    token: Option<&GatewayToken>,
    config: &RpcConfig,
) -> Result<(WsStream, String), RpcError> {
    if !target.addr.ip().is_loopback() {
        return Err(RpcError::InvalidEndpoint(
            "gateway address must be loopback".to_owned(),
        ));
    }
    let request = build_upgrade_request(target, token);
    let ws_config = WebSocketConfig::default()
        .max_message_size(Some(config.max_frame_bytes))
        .max_frame_size(Some(config.max_frame_bytes));
    let addr = target.addr;

    let (mut socket, response) = within(config.handshake_timeout, async move {
        let stream = TcpStream::connect(addr)
            .await
            .map_err(|err| RpcError::Connect(err.kind().to_string()))?;
        tokio_tungstenite::client_async_with_config(request, stream, Some(ws_config))
            .await
            .map_err(map_ws_error)
    })
    .await?;

    verify_negotiated_protocol(&response)?;
    let replay_epoch = read_ready_frame(&mut socket, config.handshake_timeout).await?;
    Ok((socket, replay_epoch))
}

fn build_upgrade_request(target: &LoopbackTarget, token: Option<&GatewayToken>) -> Request<()> {
    let (url, protocol, bearer) = match token {
        Some(tok) => {
            let auth = tok.prepare_ws_headers(target);
            (auth.url, auth.protocol, auth.bearer)
        }
        None => (
            Zeroizing::new(target.ws_url()),
            Zeroizing::new(GATEWAY_PROTOCOL.to_owned()),
            None,
        ),
    };

    let mut request = url
        .as_str()
        .into_client_request()
        .expect("validated loopback target produces a valid WebSocket URI");
    let proto_hdr = HeaderValue::from_str(protocol.as_str())
        .expect("validated protocol header contains ASCII bytes");
    request
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", proto_hdr);

    if let Some(secret) = bearer {
        let auth_val = Zeroizing::new(format!("Bearer {}", secret.as_str()));
        let auth_hdr = HeaderValue::from_str(auth_val.as_str())
            .expect("validated bearer token contains ASCII bytes");
        let token_hdr = HeaderValue::from_str(secret.as_str())
            .expect("validated session token contains ASCII bytes");
        request.headers_mut().insert("Authorization", auth_hdr);
        request
            .headers_mut()
            .insert("X-Hermes-Session-Token", token_hdr);
    }
    request
}

pub(super) fn verify_negotiated_protocol(response: &Response) -> Result<(), RpcError> {
    let negotiated = response
        .headers()
        .get("Sec-WebSocket-Protocol")
        .and_then(|val| val.to_str().ok());
    if negotiated == Some(GATEWAY_PROTOCOL) {
        Ok(())
    } else {
        Err(RpcError::Protocol("subprotocol not negotiated"))
    }
}

async fn read_ready_frame(socket: &mut WsStream, limit: Duration) -> Result<String, RpcError> {
    let first = within(limit, async { socket.next().await.ok_or(RpcError::Closed) }).await?;
    match first.map_err(map_ws_error)? {
        Message::Text(text) => wire::parse_ready_epoch(text.as_str())
            .ok_or(RpcError::Protocol("missing gateway.ready announcement")),
        _ => Err(RpcError::Protocol("expected text gateway.ready frame")),
    }
}

pub(super) async fn within<T>(
    limit: Duration,
    work: impl Future<Output = Result<T, RpcError>>,
) -> Result<T, RpcError> {
    time::timeout(limit, work)
        .await
        .map_err(|_| RpcError::Timeout)?
}

/// Maps WebSocket library errors without leaking URLs, query parameters, or tokens.
pub fn map_ws_error(err: WsError) -> RpcError {
    match err {
        WsError::Http(resp) => RpcError::Connect(format!("HTTP {}", resp.status().as_u16())),
        WsError::Capacity(_) => RpcError::Protocol("frame exceeds maximum size"),
        WsError::Protocol(ProtocolError::SecWebSocketSubProtocolError(_)) => {
            RpcError::Protocol("subprotocol not negotiated")
        }
        _ => RpcError::Closed,
    }
}
