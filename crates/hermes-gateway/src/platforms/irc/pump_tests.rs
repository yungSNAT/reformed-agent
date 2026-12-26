// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Socket pump tests over in-memory streams: ordering, pacing, keepalive and shutdown.

use std::io::{self, Cursor, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use super::pacing::LinkTiming;
use super::protocol::IrcMessage;
use super::transport::{IrcPump, OutboundLine};

fn drive_irc_io<S: Read + Write>(
    stream: S,
    outbound: mpsc::Receiver<OutboundLine>,
    inbound: mpsc::Sender<IrcMessage>,
    stop: Arc<AtomicBool>,
) {
    // A pump that wrongly keeps running soon ends as a dead link.
    let timing = LinkTiming {
        idle_before_ping: Duration::from_secs(1),
        ping_reply_limit: Duration::from_secs(1),
        ..LinkTiming::default()
    };
    IrcPump::new(stream, outbound, inbound, stop, timing).run();
}

#[test]
fn full_line_buffer_accepts_a_terminating_newline() {
    let (_tx, rx) = mpsc::channel(1);
    let (lines, mut input) = mpsc::channel(1);
    let mut payload = vec![b'x'; 65535];
    payload.push(b'\n');
    drive_irc_io(
        Cursor::new(payload),
        rx,
        lines,
        Arc::new(AtomicBool::new(false)),
    );
    assert_eq!(input.try_recv().expect("line at cap").command.len(), 65535);
}

#[test]
fn ping_bypasses_both_busy_queues_between_outbound_lines() {
    struct Wire {
        input: &'static [u8],
        output: Vec<u8>,
    }
    impl Read for Wire {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }
    impl Write for Wire {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut wire = Wire {
        input: b"NOTICE :first\r\n:srv pInG :al\0ive\r\n",
        output: Vec::new(),
    };
    let (tx, rx) = mpsc::channel(2);
    tx.try_send("PRIVMSG #test :one".to_owned().into())
        .expect("one");
    tx.try_send("PRIVMSG #test :two".to_owned().into())
        .expect("two");
    let (lines, _full) = mpsc::channel(1);
    drive_irc_io(&mut wire, rx, lines, Arc::new(AtomicBool::new(false)));
    assert_eq!(
        wire.output,
        b"PRIVMSG #test :one\r\nPONG :alive\r\nPRIVMSG #test :two\r\n"
    );
}

#[test]
fn shutdown_flushes_queued_messages_before_quit() {
    let (tx, rx) = mpsc::channel(2);
    tx.try_send("first".to_owned().into()).expect("first");
    tx.try_send("second".to_owned().into()).expect("second");
    let (lines, _input) = mpsc::channel(1);
    let mut stream = Cursor::new(Vec::new());
    drive_irc_io(&mut stream, rx, lines, Arc::new(AtomicBool::new(true)));
    assert_eq!(
        stream.into_inner(),
        b"first\r\nsecond\r\nQUIT :Hermes Agent disconnecting\r\n"
    );
}

#[test]
fn a_failed_write_during_shutdown_skips_quit() {
    let (tx, rx) = mpsc::channel(1);
    tx.try_send("bad\nline".to_owned().into()).expect("queue");
    let (lines, _input) = mpsc::channel(1);
    let mut stream = Cursor::new(Vec::new());
    drive_irc_io(&mut stream, rx, lines, Arc::new(AtomicBool::new(true)));
    assert_eq!(stream.into_inner(), b"");
}

#[test]
fn invalid_pong_ends_the_connection_before_dispatching_more_messages() {
    let (_tx, rx) = mpsc::channel(1);
    let (lines, mut input) = mpsc::channel(1);
    let bytes = format!("PING :{}\r\nNOTICE :later\r\n", "a".repeat(505));
    let mut stream = Cursor::new(bytes.into_bytes());
    drive_irc_io(&mut stream, rx, lines, Arc::new(AtomicBool::new(false)));
    assert!(input.try_recv().is_err());
}

#[test]
fn oversized_input_queue_pressure_and_bad_output_end_the_pump() {
    let (tx, rx) = mpsc::channel(1);
    let (lines, mut input) = mpsc::channel(1);
    let run = Arc::new(AtomicBool::new(false));
    drive_irc_io(
        Cursor::new(b"one\ntwo\n".to_vec()),
        rx,
        lines,
        Arc::clone(&run),
    );
    assert_eq!(input.try_recv().expect("first line").command, "ONE");
    assert!(input.is_closed() && tx.is_closed());

    let (tx, rx) = mpsc::channel(1);
    let (lines, input) = mpsc::channel(1);
    drop(input);
    let mut stream = Cursor::new(vec![b'\n'; 8192]);
    drive_irc_io(&mut stream, rx, lines, Arc::clone(&run));
    assert!(tx.is_closed());
    assert!(stream.position() < 8192, "read past the closed receiver");

    let (_tx, rx) = mpsc::channel(1);
    let (lines, mut input) = mpsc::channel(1);
    let mut oversized = vec![b'x'; 65537];
    oversized.push(b'\n');
    drive_irc_io(Cursor::new(oversized), rx, lines, Arc::clone(&run));
    assert!(input.try_recv().is_err());

    let (tx, rx) = mpsc::channel(1);
    tx.try_send("bad\nline".to_owned().into())
        .expect("outbound");
    let (lines, mut input) = mpsc::channel(1);
    drive_irc_io(Cursor::new(b"unused\n".to_vec()), rx, lines, run);
    assert!(input.try_recv().is_err());
}

#[test]
fn io_retries_interrupts_but_stops_on_connection_reset() {
    struct Interrupted(usize);
    impl Read for Interrupted {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.0 += 1;
            match self.0 {
                1 => Err(io::ErrorKind::Interrupted.into()),
                2 => Err(io::ErrorKind::ConnectionReset.into()),
                _ => panic!("retried a permanent error"),
            }
        }
    }
    impl Write for Interrupted {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("unexpected write")
        }
        fn flush(&mut self) -> io::Result<()> {
            panic!("unexpected flush")
        }
    }
    let (_tx, rx) = mpsc::channel(1);
    let (lines, _input) = mpsc::channel(1);
    let mut stream = Interrupted(0);
    drive_irc_io(&mut stream, rx, lines, Arc::new(AtomicBool::new(false)));
    assert_eq!(stream.0, 2);
}

/// Delivers one line as shutdown begins, then reports no further input.
struct ShutdownRace {
    stop: Arc<AtomicBool>,
    output: Vec<u8>,
}

impl Read for ShutdownRace {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.stop.swap(true, Ordering::AcqRel) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        (&b"NOTICE :late\r\n"[..]).read(buf)
    }
}

impl Write for ShutdownRace {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.output.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_line_arriving_during_shutdown_does_not_skip_the_drain_and_quit() {
    let stop = Arc::new(AtomicBool::new(false));
    let mut stream = ShutdownRace {
        stop: Arc::clone(&stop),
        output: Vec::new(),
    };
    let (tx, rx) = mpsc::channel(2);
    tx.try_send("first".to_owned().into()).expect("first");
    tx.try_send("second".to_owned().into()).expect("second");
    let (lines, reader_gone) = mpsc::channel(1);
    drop(reader_gone);
    drive_irc_io(&mut stream, rx, lines, stop);
    assert_eq!(
        String::from_utf8_lossy(&stream.output),
        "first\r\nsecond\r\nQUIT :Hermes Agent disconnecting\r\n"
    );
}

#[test]
fn a_silent_server_is_pinged_and_then_dropped() {
    struct Silent(Vec<u8>, usize);
    impl Read for Silent {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.1 += 1;
            assert!(self.1 < 2_000, "kept a dead link open");
            std::thread::sleep(Duration::from_millis(1));
            Err(io::ErrorKind::WouldBlock.into())
        }
    }
    impl Write for Silent {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let (_tx, rx) = mpsc::channel(1);
    let (lines, input) = mpsc::channel(1);
    let mut stream = Silent(Vec::new(), 0);
    let timing = LinkTiming {
        idle_before_ping: Duration::from_millis(20),
        ping_reply_limit: Duration::from_millis(20),
        ..LinkTiming::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    IrcPump::new(&mut stream, rx, lines, stop, timing).run();
    assert_eq!(stream.0, b"PING :keepalive\r\n");
    assert!(input.is_closed());
}

#[test]
fn shutdown_does_not_flood_the_server_and_fails_what_is_left() {
    let (tx, rx) = mpsc::channel(8);
    let mut confirmations = Vec::new();
    for text in ["1", "2", "3", "4", "5", "6"] {
        let (written, confirmed) = tokio::sync::oneshot::channel();
        let text = text.to_owned();
        let written = Some(written);
        tx.try_send(OutboundLine { text, written }).expect("queue");
        confirmations.push(confirmed);
    }
    let (lines, _input) = mpsc::channel(1);
    let mut stream = Cursor::new(Vec::new());
    drive_irc_io(&mut stream, rx, lines, Arc::new(AtomicBool::new(true)));
    assert_eq!(
        stream.into_inner(),
        b"1\r\n2\r\n3\r\n4\r\n5\r\nQUIT :Hermes Agent disconnecting\r\n"
    );
    let sent: Vec<bool> = confirmations
        .iter_mut()
        .map(|confirmed| confirmed.try_recv().is_ok())
        .collect();
    assert_eq!(sent, [true, true, true, true, true, false]);
}
