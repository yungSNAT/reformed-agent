//! Pure-Rust IRC platform adapter (RFC 1459/2812 over TCP or TLS).
//!
//! Uses `std::net::TcpStream` + workspace `rustls` with platform CA verification
//! (no new external crate dependencies). Verified on recorded loopback TCP
//! fixtures (not live-tested against a hosted IRC network).

mod config;
pub mod protocol;
mod transport;

use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot, RwLock};
use tracing::{info, warn};

use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};

use crate::adapter::BasePlatformAdapter;
use crate::gateway::IncomingMessage;

use config::validate_config;
pub use config::IrcConfig;
use protocol::{
    extract_nick, is_valid_irc_token, next_collision_nick, parse_inbound_privmsg,
    parse_irc_message, prepare_privmsg_lines, strip_irc_control_chars, MAX_IRC_LINE_BYTES,
};
use transport::{connect_tcp, drive_irc_io, handshake_and_set_poll};

const REGISTRATION_TIMEOUT: Duration = Duration::from_secs(10);
const INBOUND_LINE_CAPACITY: usize = 256;
const OUTBOUND_LINE_CAPACITY: usize = 256;

struct IrcSession {
    outbound_tx: mpsc::Sender<String>,
    stop_flag: Arc<AtomicBool>,
    reader_task: tokio::task::JoinHandle<()>,
    io_task: tokio::task::JoinHandle<()>,
}

impl Drop for IrcSession {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        self.reader_task.abort();
    }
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

    /// Return the adapter configuration.
    #[must_use]
    pub fn config(&self) -> &IrcConfig {
        &self.config
    }

    /// Attach the inbound gateway channel sender.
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
                let raw_tok = msg.params.first().map(String::as_str).unwrap_or_default();
                let token = strip_irc_control_chars(raw_tok);
                let _ = outbound_tx.try_send(format!("PONG :{token}"));
            }
            "001" => {
                if let Some(confirmed) = msg.params.first().filter(|n| is_valid_irc_token(n)) {
                    *current_nick.write().await = confirmed.clone();
                }
                if let Some(tx) = reg_tx.take() {
                    let _ = tx.send(());
                }
            }
            "433" if reg_tx.is_some() => {
                let mut guard = current_nick.write().await;
                let next = next_collision_nick(&cfg.nickname, &guard);
                *guard = next.clone();
                drop(guard);
                let _ = outbound_tx.try_send(format!("NICK {next}"));
            }
            "NICK" => Self::maybe_update_nick(&msg, current_nick).await,
            "PRIVMSG" if msg.params.len() >= 2 => {
                Self::dispatch_privmsg(&msg, cfg, allowed_lower, current_nick, inbound_tx).await;
            }
            _ => {}
        }
    }

    async fn maybe_update_nick(msg: &protocol::IrcMessage, current_nick: &RwLock<String>) {
        if let Some(new_nick) = msg.params.first().filter(|n| is_valid_irc_token(n)) {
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
        if !incoming.is_dm
            && !cfg
                .parsed_channels()
                .any(|channel| channel.eq_ignore_ascii_case(&incoming.chat_id))
        {
            return;
        }
        if let Some(tx) = inbound_tx.read().await.clone() {
            if let Err(err) = tx.try_send(incoming) {
                warn!("IRC inbound message not queued: {err}");
            }
        }
    }

    async fn send_registration_handshake(
        &self,
        outbound_tx: &mpsc::Sender<String>,
    ) -> Result<(), GatewayError> {
        if let Some(pass) = self.config.server_password.as_deref() {
            outbound_tx
                .send(format!("PASS :{pass}"))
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
        line_tx: mpsc::Sender<String>,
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
        let (outbound_tx, outbound_rx) = mpsc::channel::<String>(OUTBOUND_LINE_CAPACITY);
        let (line_tx, mut line_rx) = mpsc::channel::<String>(INBOUND_LINE_CAPACITY);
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

    async fn terminate_session(mut session: IrcSession) {
        session.stop_flag.store(true, Ordering::Release);
        session.reader_task.abort();
        let _ = (&mut session.reader_task).await;
        let _ = (&mut session.io_task).await;
    }

    async fn shutdown_session(&self, current: &mut Option<IrcSession>) {
        self.base.mark_stopped();
        if let Some(session) = current.take() {
            Self::terminate_session(session).await;
        }
    }
}

#[async_trait]
impl PlatformAdapter for IrcAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        let mut current = self.session.write().await;
        self.shutdown_session(&mut current).await;
        *self.current_nick.write().await = self.config.nickname.clone();
        let (server, port, use_tls) = (
            self.config.server.clone(),
            self.config.port,
            self.config.use_tls,
        );
        let setup = tokio::task::spawn_blocking(move || {
            let tcp = connect_tcp(&server, port)?;
            handshake_and_set_poll(tcp, use_tls, &server)
        });
        let (tcp, tls_conn) = transport::wait_for_connection(setup).await?;
        let (session, reg_rx) = self.spawn_io_and_reader(tcp, tls_conn);
        if let Err(err) = self.send_registration_handshake(&session.outbound_tx).await {
            Self::terminate_session(session).await;
            return Err(err);
        }
        if !matches!(
            tokio::time::timeout(REGISTRATION_TIMEOUT, reg_rx).await,
            Ok(Ok(()))
        ) {
            Self::terminate_session(session).await;
            return Err(GatewayError::ConnectionFailed(
                "IRC registration failed before 001 RPL_WELCOME".into(),
            ));
        }
        if let Err(err) = self.finish_post_welcome(&session.outbound_tx).await {
            Self::terminate_session(session).await;
            return Err(err);
        }
        *current = Some(session);
        self.base.mark_running();
        info!(
            "IRC adapter connected to {}:{} ({})",
            self.config.server, self.config.port, self.config.channel
        );
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        let mut current = self.session.write().await;
        self.shutdown_session(&mut current).await;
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
        let lines = prepare_privmsg_lines(text, chat_id, self.config.max_message_length, plain);
        let prefix = format!("PRIVMSG {chat_id} :");
        if lines
            .iter()
            .any(|line| prefix.len() + line.len() > MAX_IRC_LINE_BYTES)
        {
            return Err(GatewayError::SendFailed(
                "IRC target leaves too little room for text".into(),
            ));
        }
        for line in lines {
            tx.send(format!("{prefix}{line}"))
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
        _chat_id: &str,
        _file_path: &str,
        _caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        Err(GatewayError::Platform(
            "IRC file transfers are unavailable".into(),
        ))
    }

    fn splits_long_messages(&self) -> bool {
        true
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

#[cfg(test)]
#[path = "irc/transport_tests.rs"]
mod transport_tests;
