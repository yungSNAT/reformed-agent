// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Pure-Rust IRC platform adapter (RFC 1459/2812 over TCP or TLS).
//!
//! Uses `std::net::TcpStream` + workspace `rustls` with platform CA verification
//! (no new external crate dependencies). Verified on recorded loopback TCP
//! fixtures (not live-tested against a hosted IRC network).

mod access;
mod config;
mod markdown;
mod pacing;
pub mod protocol;
mod reader;
mod transport;

use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot, watch, RwLock};
use tracing::{info, warn};

use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};

use crate::adapter::BasePlatformAdapter;
use crate::gateway::IncomingMessage;

use access::SenderFilter;
use config::validate_config;
pub use config::IrcConfig;
use pacing::LinkTiming;
use protocol::{
    is_channel, is_valid_irc_token, join_lines, prepare_privmsg_lines, privmsg_wire_room,
    IrcMessage,
};
use reader::{ServerReader, SessionStatus};
use transport::{connect_tcp, handshake_and_set_poll, poll_tls, IrcPump, OutboundLine};

const REGISTRATION_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for a NickServ answer before joining without one.
const IDENTIFY_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest wait for the server to confirm or refuse the configured channels.
const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
const INBOUND_LINE_CAPACITY: usize = 256;
const OUTBOUND_LINE_CAPACITY: usize = 256;

struct IrcSession {
    outbound_tx: mpsc::Sender<OutboundLine>,
    status: watch::Receiver<SessionStatus>,
    /// Closes when the I/O thread ends for any reason.
    io_alive: watch::Receiver<()>,
    stop_flag: Arc<AtomicBool>,
    reader_task: tokio::task::JoinHandle<()>,
    io_task: tokio::task::JoinHandle<()>,
}

impl IrcSession {
    async fn queue(&self, text: String) -> Result<(), GatewayError> {
        self.outbound_tx
            .send(text.into())
            .await
            .map_err(|_| GatewayError::ConnectionFailed("IRC outbound closed".into()))
    }

    /// Wait until the server has confirmed `condition`, or return `false` after `limit`.
    async fn wait_until(
        &self,
        limit: Duration,
        condition: impl FnMut(&SessionStatus) -> bool,
    ) -> Result<bool, GatewayError> {
        let mut status = self.status.clone();
        let outcome = tokio::time::timeout(limit, status.wait_for(condition)).await;
        match outcome {
            Ok(Ok(_)) => Ok(true),
            Ok(Err(_)) => Err(GatewayError::ConnectionFailed(
                "IRC server closed the session during startup".into(),
            )),
            Err(_) => Ok(false),
        }
    }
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
    filter: Arc<SenderFilter>,
    current_nick: Arc<RwLock<String>>,
    inbound_tx: Arc<RwLock<Option<mpsc::Sender<IncomingMessage>>>>,
    session: RwLock<Option<IrcSession>>,
}

fn render_lines(
    config: &IrcConfig,
    nick: &str,
    target: &str,
    text: &str,
    parse_mode: Option<&ParseMode>,
) -> Vec<String> {
    let room = privmsg_wire_room(nick, target);
    let byte_limit = config.max_message_length.min(room).max(1);
    let markdown = matches!(parse_mode, Some(ParseMode::Markdown));
    prepare_privmsg_lines(text, byte_limit, markdown)
}

/// Queue the lines in order and wait until the last one has been written.
async fn deliver(
    outbound: &mpsc::Sender<OutboundLine>,
    mut io_alive: watch::Receiver<()>,
    mut lines: Vec<String>,
) -> Result<(), GatewayError> {
    let ended = || {
        GatewayError::SendFailed("IRC session ended before the whole message was written".into())
    };
    let Some(last) = lines.pop() else {
        return Ok(());
    };
    for text in lines {
        outbound.send(text.into()).await.map_err(|_| ended())?;
    }
    let (written, mut confirmed) = oneshot::channel();
    let last = OutboundLine {
        text: last,
        written: Some(written),
    };
    outbound.send(last).await.map_err(|_| ended())?;
    tokio::select! {
        biased;
        result = &mut confirmed => result.map_err(|_| ended()),
        // A line queued as the I/O thread exits may never be dropped, so watch the thread too.
        _ = io_alive.changed() => confirmed.try_recv().map_err(|_| ended()),
    }
}

impl IrcAdapter {
    /// Construct a validated IRC adapter (does not open a socket until `start()`).
    pub fn new(config: IrcConfig) -> Result<Self, GatewayError> {
        validate_config(&config)?;
        let nick = config.nickname.clone();
        Ok(Self {
            base: BasePlatformAdapter::new("irc"),
            reader_done: Arc::new(AtomicBool::new(false)),
            filter: Arc::new(SenderFilter::from_config(&config)),
            config,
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

    fn warn_about_ignored_entries(&self) {
        let ignored = self.filter.ignored();
        if ignored > 0 {
            warn!(
                ignored,
                "IRC allowed_users entries without a nick!user@host mask match nobody"
            );
        }
    }

    async fn register(&self, session: &IrcSession) -> Result<(), GatewayError> {
        if let Some(pass) = self.config.server_password.as_deref() {
            session.queue(format!("PASS :{pass}")).await?;
        }
        let nick = &self.config.nickname;
        session.queue(format!("NICK {nick}")).await?;
        session
            .queue(format!("USER {nick} 0 * :Hermes Agent"))
            .await?;
        let answered = session
            .wait_until(REGISTRATION_TIMEOUT, |s| {
                s.registered || s.registration_refusal.is_some()
            })
            .await?;
        if let Some(code) = &session.status.borrow().registration_refusal {
            return Err(GatewayError::ConnectionFailed(format!(
                "IRC server refused registration ({code})"
            )));
        }
        if answered {
            return Ok(());
        }
        Err(GatewayError::ConnectionFailed(
            "IRC registration failed before 001 RPL_WELCOME".into(),
        ))
    }

    /// Identify before joining, because some channels admit only identified users.
    async fn identify(&self, session: &IrcSession) -> Result<(), GatewayError> {
        let Some(password) = self.config.nickserv_password.as_deref() else {
            return Ok(());
        };
        let nick = self.current_nick.read().await.clone();
        if !nick.eq_ignore_ascii_case(&self.config.nickname) {
            warn!("IRC nickname is taken; not sending the NickServ password from another nick");
            return Ok(());
        }
        session
            .queue(format!("PRIVMSG NickServ :IDENTIFY {password}"))
            .await?;
        if !session
            .wait_until(IDENTIFY_TIMEOUT, |s| s.identify_answered)
            .await?
        {
            warn!("NickServ did not answer; joining IRC channels anyway");
        }
        Ok(())
    }

    async fn join_channels(&self, session: &IrcSession) -> Result<(), GatewayError> {
        for line in join_lines(self.config.parsed_channels()) {
            session.queue(line).await?;
        }
        let settled = |s: &SessionStatus| self.config.parsed_channels().all(|c| s.is_settled(c));
        if !session.wait_until(JOIN_TIMEOUT, settled).await? {
            warn!("IRC server has not confirmed every channel yet");
        }
        Ok(())
    }

    async fn open_session(&self, session: &IrcSession) -> Result<(), GatewayError> {
        self.register(session).await?;
        self.identify(session).await?;
        self.join_channels(session).await
    }

    fn spawn_io_task(
        tcp: TcpStream,
        tls_conn: Option<rustls::ClientConnection>,
        outbound_rx: mpsc::Receiver<OutboundLine>,
        line_tx: mpsc::Sender<IrcMessage>,
        stop_flag: Arc<AtomicBool>,
        io_guard: watch::Sender<()>,
    ) -> tokio::task::JoinHandle<()> {
        let timing = LinkTiming::default();
        tokio::task::spawn_blocking(move || {
            let _io_guard = io_guard;
            if let Some(conn) = tls_conn {
                let stream = rustls::StreamOwned::new(conn, tcp);
                IrcPump::new(stream, outbound_rx, line_tx, stop_flag, timing)
                    .reading_with(poll_tls)
                    .run();
            } else {
                IrcPump::new(tcp, outbound_rx, line_tx, stop_flag, timing).run();
            }
        })
    }

    fn spawn_io_and_reader(
        &self,
        tcp: TcpStream,
        tls_conn: Option<rustls::ClientConnection>,
    ) -> IrcSession {
        let (outbound_tx, outbound_rx) = mpsc::channel(OUTBOUND_LINE_CAPACITY);
        let (line_tx, line_rx) = mpsc::channel(INBOUND_LINE_CAPACITY);
        let (status_tx, status) = watch::channel(SessionStatus::default());
        let (io_guard, io_alive) = watch::channel(());
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stop_flag);
        let io_task = Self::spawn_io_task(tcp, tls_conn, outbound_rx, line_tx, stop, io_guard);
        let reader = ServerReader {
            config: self.config.clone(),
            filter: Arc::clone(&self.filter),
            nick: Arc::clone(&self.current_nick),
            outbound: outbound_tx.clone(),
            inbound: Arc::clone(&self.inbound_tx),
            status: status_tx,
        };
        let done_flag = Arc::clone(&self.reader_done);
        done_flag.store(false, Ordering::Release);
        let reader_task = tokio::spawn(async move {
            reader.run(line_rx).await;
            done_flag.store(true, Ordering::Release);
        });
        IrcSession {
            outbound_tx,
            status,
            io_alive,
            stop_flag,
            reader_task,
            io_task,
        }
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
        self.warn_about_ignored_entries();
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
        let session = self.spawn_io_and_reader(tcp, tls_conn);
        if let Err(err) = self.open_session(&session).await {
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

    /// Returns `Ok` once the last line is on the wire. Flood control allows 5 lines at
    /// once and then one every 2 seconds, so a long reply takes a while.
    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        if !is_valid_irc_token(chat_id) {
            return Err(GatewayError::SendFailed("Invalid IRC target".into()));
        }
        let (outbound, io_alive) = {
            // `start` and `stop` hold the lock whilst no session is usable, so fail at once.
            let guard = self.session.try_read().ok();
            let session = guard
                .as_deref()
                .and_then(Option::as_ref)
                .ok_or_else(|| GatewayError::SendFailed("IRC adapter is not connected".into()))?;
            if is_channel(chat_id) && !session.status.borrow().is_joined(chat_id) {
                return Err(GatewayError::SendFailed("IRC channel is not joined".into()));
            }
            (session.outbound_tx.clone(), session.io_alive.clone())
        };
        let nick = self.current_nick.read().await.clone();
        let lines = render_lines(&self.config, &nick, chat_id, text, parse_mode.as_ref());
        let room = privmsg_wire_room(&nick, chat_id);
        if lines.iter().any(|line| line.len() > room) {
            return Err(GatewayError::SendFailed(
                "IRC target leaves too little room for text".into(),
            ));
        }
        let commands = lines
            .into_iter()
            .map(|line| format!("PRIVMSG {chat_id} :{line}"))
            .collect();
        deliver(&outbound, io_alive, commands).await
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

#[cfg(test)]
#[path = "irc/session_tests.rs"]
mod session_tests;

#[cfg(test)]
#[path = "irc/tls_tests.rs"]
mod tls_tests;

#[cfg(test)]
#[path = "irc/pump_tests.rs"]
mod pump_tests;
