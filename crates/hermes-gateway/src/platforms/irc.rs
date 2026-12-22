//! Pure-Rust IRC platform adapter (RFC 1459/2812 over TCP or TLS).
//!
//! Uses `std::net::TcpStream` + workspace `rustls` with platform CA verification
//! (no new external crate dependencies). Verified on recorded loopback TCP
//! fixtures (not live-tested against a hosted IRC network).

pub mod protocol;
mod transport;

use std::collections::HashMap;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, RwLock};
use tracing::{info, warn};

use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};

use crate::adapter::BasePlatformAdapter;
use crate::gateway::IncomingMessage;

use protocol::{
    extract_nick, is_valid_irc_token, next_collision_nick, parse_inbound_privmsg,
    parse_irc_message, prepare_privmsg_lines, DEFAULT_IRC_MAX_MESSAGE_LEN,
};
pub use transport::build_tls_connection;
use transport::{connect_tcp, drive_irc_io};

const DEFAULT_IRC_PORT: u16 = 6697;
const REGISTRATION_TIMEOUT: Duration = Duration::from_secs(10);

fn default_irc_port() -> u16 {
    DEFAULT_IRC_PORT
}

fn default_irc_nickname() -> String {
    "hermes-bot".to_owned()
}

fn default_use_tls() -> bool {
    true
}

fn default_max_message_len() -> usize {
    DEFAULT_IRC_MAX_MESSAGE_LEN
}

/// Configuration for the pure-Rust IRC platform adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IrcConfig {
    /// IRC server hostname or IP address.
    pub server: String,
    /// IRC server port (default `6697` for TLS, `6667` for plain TCP).
    #[serde(default = "default_irc_port")]
    pub port: u16,
    /// Bot nickname on IRC.
    #[serde(default = "default_irc_nickname")]
    pub nickname: String,
    /// Comma-separated channels to join (e.g. `#hermes` or `#a,#b`).
    pub channel: String,
    /// Wrap the TCP stream in TLS using the platform certificate verifier.
    #[serde(default = "default_use_tls")]
    pub use_tls: bool,
    /// Optional server `PASS` credential.
    #[serde(default)]
    pub server_password: Option<String>,
    /// Optional `NickServ IDENTIFY` credential.
    #[serde(default)]
    pub nickserv_password: Option<String>,
    /// Allowed IRC nicknames (case-insensitive; empty allows all when paired with `allow_all_users`).
    #[serde(default)]
    pub allowed_users: Vec<String>,
    /// Allow any nick to talk to the bot regardless of `allowed_users`.
    #[serde(default)]
    pub allow_all_users: bool,
    /// Maximum payload bytes per `PRIVMSG` line (clamped to RFC 1459 wire budget).
    #[serde(default = "default_max_message_len")]
    pub max_message_length: usize,
}

fn extra_str(extra: &HashMap<String, Value>, key: &str) -> Option<String> {
    extra
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extra_or_env(extra: &HashMap<String, Value>, key: &str, env: &str) -> Option<String> {
    std::env::var(env)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| extra_str(extra, key))
}

fn parse_bool_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes"
    )
}

impl IrcConfig {
    /// Build an `IrcConfig` from `config.yaml` (`platforms.irc`) with `IRC_*` env overrides.
    #[must_use]
    pub fn from_platform_config(platform: &hermes_config::PlatformConfig) -> Self {
        let extra = &platform.extra;
        let port = extra_or_env(extra, "port", "IRC_PORT")
            .and_then(|v| v.parse::<u16>().ok())
            .or_else(|| {
                extra
                    .get("port")
                    .and_then(Value::as_u64)
                    .and_then(|v| u16::try_from(v).ok())
            })
            .unwrap_or(DEFAULT_IRC_PORT);
        let use_tls = std::env::var("IRC_USE_TLS")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|s| parse_bool_flag(&s))
            .or_else(|| extra.get("use_tls").and_then(Value::as_bool))
            .unwrap_or(true);
        let max_message_length = extra
            .get("max_message_length")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_IRC_MAX_MESSAGE_LEN);
        Self {
            server: extra_or_env(extra, "server", "IRC_SERVER").unwrap_or_default(),
            port,
            nickname: extra_or_env(extra, "nickname", "IRC_NICKNAME")
                .unwrap_or_else(default_irc_nickname),
            channel: extra_or_env(extra, "channel", "IRC_CHANNEL").unwrap_or_default(),
            use_tls,
            server_password: extra_or_env(extra, "server_password", "IRC_SERVER_PASSWORD")
                .or_else(|| platform.token.clone().filter(|s| !s.trim().is_empty())),
            nickserv_password: extra_or_env(extra, "nickserv_password", "IRC_NICKSERV_PASSWORD"),
            allowed_users: platform
                .allowed_users
                .iter()
                .map(|u| u.trim().to_owned())
                .filter(|u| !u.is_empty())
                .collect(),
            allow_all_users: extra
                .get("allow_all_users")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            max_message_length,
        }
    }

    fn parsed_channels(&self) -> Vec<String> {
        self.channel
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }
}

fn validate_config(cfg: &IrcConfig) -> Result<(), GatewayError> {
    if !is_valid_irc_token(&cfg.server) {
        return Err(GatewayError::Platform("Invalid IRC server hostname".into()));
    }
    if cfg.port == 0 {
        return Err(GatewayError::Platform("IRC port must be non-zero".into()));
    }
    if !is_valid_irc_token(&cfg.nickname) {
        return Err(GatewayError::Platform("Invalid IRC nickname".into()));
    }
    let channels = cfg.parsed_channels();
    if channels.is_empty() || channels.iter().any(|c| !is_valid_irc_token(c)) {
        return Err(GatewayError::Platform("Invalid IRC channel list".into()));
    }
    for secret in [&cfg.server_password, &cfg.nickserv_password]
        .into_iter()
        .flatten()
    {
        if secret.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(GatewayError::Auth(
                "IRC password contains forbidden control characters".into(),
            ));
        }
    }
    Ok(())
}

struct IrcSession {
    outbound_tx: mpsc::Sender<String>,
    stop_flag: Arc<AtomicBool>,
    reader_task: tokio::task::JoinHandle<()>,
    io_task: tokio::task::JoinHandle<()>,
}

/// Pure-Rust IRC gateway adapter.
pub struct IrcAdapter {
    base: BasePlatformAdapter,
    reader_done: Arc<AtomicBool>,
    config: IrcConfig,
    allowed_users_lower: Vec<String>,
    current_nick: Arc<RwLock<String>>,
    inbound_tx: Arc<RwLock<Option<mpsc::Sender<IncomingMessage>>>>,
    session: RwLock<Option<IrcSession>>,
}

impl IrcAdapter {
    /// Construct a validated IRC adapter (does not open a socket until `start()`).
    pub fn new(config: IrcConfig) -> Result<Self, GatewayError> {
        validate_config(&config)?;
        let allowed_users_lower = config
            .allowed_users
            .iter()
            .map(|u| u.to_ascii_lowercase())
            .collect();
        let nick = config.nickname.clone();
        Ok(Self {
            base: BasePlatformAdapter::new("irc"),
            reader_done: Arc::new(AtomicBool::new(false)),
            config,
            allowed_users_lower,
            current_nick: Arc::new(RwLock::new(nick)),
            inbound_tx: Arc::new(RwLock::new(None)),
            session: RwLock::new(None),
        })
    }

    #[must_use]
    pub fn config(&self) -> &IrcConfig {
        &self.config
    }

    pub async fn set_inbound_sender(&self, tx: mpsc::Sender<IncomingMessage>) {
        *self.inbound_tx.write().await = Some(tx);
    }

    async fn handle_server_line(
        raw: &str,
        cfg: &IrcConfig,
        allowed_lower: &[String],
        current_nick: &RwLock<String>,
        outbound_tx: &mpsc::Sender<String>,
        inbound_tx: &RwLock<Option<mpsc::Sender<IncomingMessage>>>,
        reg_tx: &mut Option<oneshot::Sender<()>>,
    ) {
        let msg = parse_irc_message(raw);
        match msg.command.as_str() {
            "PING" => {
                let token = msg.params.first().map(String::as_str).unwrap_or_default();
                let _ = outbound_tx.send(format!("PONG :{token}")).await;
            }
            "001" => {
                if let Some(confirmed) = msg.params.first().filter(|n| !n.is_empty()) {
                    *current_nick.write().await = confirmed.clone();
                }
                if let Some(tx) = reg_tx.take() {
                    let _ = tx.send(());
                }
            }
            "433" => {
                let mut guard = current_nick.write().await;
                let next = next_collision_nick(&cfg.nickname, &guard);
                *guard = next.clone();
                drop(guard);
                let _ = outbound_tx.send(format!("NICK {next}")).await;
            }
            "NICK" => Self::maybe_update_nick(&msg, current_nick).await,
            "PRIVMSG" if msg.params.len() >= 2 => {
                Self::dispatch_privmsg(&msg, cfg, allowed_lower, current_nick, inbound_tx).await;
            }
            _ => {}
        }
    }

    async fn maybe_update_nick(msg: &protocol::IrcMessage, current_nick: &RwLock<String>) {
        if let Some(new_nick) = msg.params.first().filter(|n| !n.is_empty()) {
            let sender = extract_nick(&msg.prefix);
            let mut guard = current_nick.write().await;
            if sender.eq_ignore_ascii_case(&guard) {
                *guard = new_nick.clone();
            }
        }
    }

    async fn dispatch_privmsg(
        msg: &protocol::IrcMessage,
        cfg: &IrcConfig,
        allowed_lower: &[String],
        current_nick: &RwLock<String>,
        inbound_tx: &RwLock<Option<mpsc::Sender<IncomingMessage>>>,
    ) {
        let nick = current_nick.read().await.clone();
        let sender = extract_nick(&msg.prefix);
        let Some(incoming) = parse_inbound_privmsg(
            sender,
            &msg.params[0],
            &msg.params[1],
            &nick,
            allowed_lower,
            cfg.allow_all_users,
        ) else {
            return;
        };
        if let Some(tx) = inbound_tx.read().await.clone() {
            if tx.send(incoming).await.is_err() {
                warn!("IRC inbound channel closed");
            }
        }
    }

    async fn send_registration_handshake(
        &self,
        outbound_tx: &mpsc::Sender<String>,
    ) -> Result<(), GatewayError> {
        if let Some(pass) = self.config.server_password.as_deref() {
            outbound_tx
                .send(format!("PASS {pass}"))
                .await
                .map_err(|_| GatewayError::ConnectionFailed("IRC outbound closed".into()))?;
        }
        outbound_tx
            .send(format!("NICK {}", self.config.nickname))
            .await
            .map_err(|_| GatewayError::ConnectionFailed("IRC outbound closed".into()))?;
        outbound_tx
            .send(format!("USER {} 0 * :Hermes Agent", self.config.nickname))
            .await
            .map_err(|_| GatewayError::ConnectionFailed("IRC outbound closed".into()))?;
        Ok(())
    }

    async fn finish_post_welcome(
        &self,
        outbound_tx: &mpsc::Sender<String>,
    ) -> Result<(), GatewayError> {
        if let Some(ns_pw) = self.config.nickserv_password.as_deref() {
            outbound_tx
                .send(format!("PRIVMSG NickServ :IDENTIFY {ns_pw}"))
                .await
                .map_err(|_| GatewayError::ConnectionFailed("IRC outbound closed".into()))?;
        }
        for channel in self.config.parsed_channels() {
            outbound_tx
                .send(format!("JOIN {channel}"))
                .await
                .map_err(|_| GatewayError::ConnectionFailed("IRC outbound closed".into()))?;
        }
        Ok(())
    }
    fn spawn_io_task(
        tcp: TcpStream,
        tls_conn: Option<rustls::ClientConnection>,
        outbound_rx: mpsc::Receiver<String>,
        line_tx: mpsc::UnboundedSender<String>,
        stop_flag: Arc<AtomicBool>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::task::spawn_blocking(move || {
            if let Some(conn) = tls_conn {
                drive_irc_io(
                    rustls::StreamOwned::new(conn, tcp),
                    outbound_rx,
                    line_tx,
                    stop_flag,
                );
            } else {
                drive_irc_io(tcp, outbound_rx, line_tx, stop_flag);
            }
        })
    }

    fn spawn_io_and_reader(
        &self,
        tcp: TcpStream,
        tls_conn: Option<rustls::ClientConnection>,
    ) -> (IrcSession, oneshot::Receiver<()>) {
        let (outbound_tx, outbound_rx) = mpsc::channel::<String>(256);
        let (line_tx, mut line_rx) = mpsc::unbounded_channel::<String>();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let io_task =
            Self::spawn_io_task(tcp, tls_conn, outbound_rx, line_tx, Arc::clone(&stop_flag));
        let (reg_tx, reg_rx) = oneshot::channel::<()>();
        let (cfg, allowed) = (self.config.clone(), self.allowed_users_lower.clone());
        let (nick, out_clone, in_clone, done_flag) = (
            Arc::clone(&self.current_nick),
            outbound_tx.clone(),
            Arc::clone(&self.inbound_tx),
            Arc::clone(&self.reader_done),
        );
        done_flag.store(false, Ordering::Release);
        let reader_task = tokio::spawn(async move {
            let mut pending_reg = Some(reg_tx);
            while let Some(line) = line_rx.recv().await {
                Self::handle_server_line(
                    &line,
                    &cfg,
                    &allowed,
                    &nick,
                    &out_clone,
                    &in_clone,
                    &mut pending_reg,
                )
                .await;
            }
            done_flag.store(true, Ordering::Release);
        });
        (
            IrcSession {
                outbound_tx,
                stop_flag,
                reader_task,
                io_task,
            },
            reg_rx,
        )
    }
}

#[async_trait]
impl PlatformAdapter for IrcAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        let server = self.config.server.clone();
        let port = self.config.port;
        let tcp = tokio::task::spawn_blocking(move || connect_tcp(&server, port))
            .await
            .map_err(|_| GatewayError::ConnectionFailed("IRC connect task cancelled".into()))??;
        let tls_conn = if self.config.use_tls {
            Some(build_tls_connection(&self.config.server)?)
        } else {
            None
        };
        let (session, reg_rx) = self.spawn_io_and_reader(tcp, tls_conn);
        self.send_registration_handshake(&session.outbound_tx)
            .await?;
        if !matches!(
            tokio::time::timeout(REGISTRATION_TIMEOUT, reg_rx).await,
            Ok(Ok(()))
        ) {
            session.stop_flag.store(true, Ordering::Relaxed);
            session.reader_task.abort();
            let _ = session.io_task.await;
            return Err(GatewayError::ConnectionFailed(
                "IRC registration failed before 001 RPL_WELCOME".into(),
            ));
        }
        self.finish_post_welcome(&session.outbound_tx).await?;
        *self.session.write().await = Some(session);
        self.base.mark_running();
        info!(
            "IRC adapter connected to {}:{} ({})",
            self.config.server, self.config.port, self.config.channel
        );
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        self.base.mark_stopped();
        if let Some(session) = self.session.write().await.take() {
            session.stop_flag.store(true, Ordering::Relaxed);
            session.reader_task.abort();
            let _ = session.io_task.await;
        }
        Ok(())
    }

    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        if !is_valid_irc_token(chat_id) {
            return Err(GatewayError::SendFailed("Invalid IRC target".into()));
        }
        let tx = {
            let guard = self.session.read().await;
            guard
                .as_ref()
                .map(|s| s.outbound_tx.clone())
                .ok_or_else(|| GatewayError::SendFailed("IRC adapter is not connected".into()))?
        };
        let plain = matches!(parse_mode, Some(ParseMode::Plain));
        for line in prepare_privmsg_lines(text, chat_id, self.config.max_message_length, plain) {
            tx.send(format!("PRIVMSG {chat_id} :{line}"))
                .await
                .map_err(|_| GatewayError::SendFailed("IRC outbound channel closed".into()))?;
        }
        Ok(())
    }

    async fn edit_message(
        &self,
        _chat_id: &str,
        _message_id: &str,
        _text: &str,
    ) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn send_file(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        let text = match caption.map(str::trim).filter(|c| !c.is_empty()) {
            Some(c) => format!("{c}\n[Attachment: {file_path}]"),
            None => format!("[Attachment: {file_path}]"),
        };
        self.send_message(chat_id, &text, Some(ParseMode::Plain))
            .await
    }

    fn is_running(&self) -> bool {
        self.base.is_running() && !self.reader_done.load(Ordering::Acquire)
    }

    fn platform_name(&self) -> &str {
        "irc"
    }
}

#[cfg(test)]
#[path = "irc/tests.rs"]
mod tests;
