//! One reader for the terminal's input, shared by every prompt that reads a
//! line, so a prompt that stops waiting leaves no lock held and its late
//! answer is not taken as the answer to the next prompt.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::Duration;

/// How often a waiting prompt checks whether its request has ended.
const POLL: Duration = Duration::from_millis(50);

/// Shown when an earlier prompt ended whilst a line was being read for it,
/// so the line typed next is discarded rather than taken as an answer.
pub(crate) const STALE: &str =
    "\n[input] An earlier question has closed. Press Enter to clear anything typed for it.\n";

/// Reads lines on a thread of its own, one each time a prompt asks.
pub(crate) struct LineReader(Mutex<Reading>);

type Line = io::Result<String>;

pub(crate) struct Reading {
    want: Sender<()>,
    lines: Receiver<Line>,
    /// A line was asked for and has not been received. Between calls, it
    /// was asked for by a call that has since ended.
    pending: bool,
}

/// Fails once `ended` is set, so a prompt for a request that has ended
/// neither prints nor reads.
fn check_open(ended: &AtomicBool) -> io::Result<()> {
    if ended.load(Ordering::SeqCst) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the request has ended",
        ));
    }
    Ok(())
}

/// Write `text` unless the request has ended.
pub(crate) fn say(output: &mut dyn Write, ended: &AtomicBool, text: &str) -> io::Result<()> {
    check_open(ended)?;
    output.write_all(text.as_bytes())?;
    output.flush()
}

impl Reading {
    /// The line asked for; an empty line means the input has ended.
    fn wait(&mut self, ended: &AtomicBool) -> io::Result<String> {
        loop {
            let received = self.lines.recv_timeout(POLL);
            self.pending = matches!(received, Err(RecvTimeoutError::Timeout));
            check_open(ended)?;
            match received {
                Ok(line) => return line,
                Err(RecvTimeoutError::Disconnected) => return Ok(String::new()),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

impl LineReader {
    pub(crate) fn spawn(mut read_line: impl FnMut() -> Line + Send + 'static) -> Self {
        let (want, wanted) = channel();
        let (send, lines) = channel();
        std::thread::spawn(move || {
            for () in wanted {
                let _ = send.send(read_line());
            }
        });
        Self(Mutex::new(Reading {
            want,
            lines,
            pending: false,
        }))
    }

    /// The process's standard input. The thread is never joined, so a read
    /// still waiting does not keep the process from exiting.
    pub(crate) fn stdin() -> &'static Self {
        static STDIN: OnceLock<LineReader> = OnceLock::new();
        STDIN.get_or_init(|| Self::spawn(read_stdin_line))
    }

    /// Show `prompt` on `output`, then read the line typed for it; an empty
    /// line means the input has ended. A line still being read for an
    /// earlier prompt that has ended is discarded first, after saying so.
    /// Fails once `ended` is set, and then shows nothing more.
    pub(crate) fn next_line(
        &self,
        ended: &AtomicBool,
        output: &mut dyn Write,
        prompt: &str,
    ) -> io::Result<String> {
        self.prompt(ended)?.next_line(ended, output, prompt)
    }

    pub(crate) fn prompt(
        &self,
        ended: &AtomicBool,
    ) -> io::Result<std::sync::MutexGuard<'_, Reading>> {
        loop {
            check_open(ended)?;
            match self.0.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(err)) => return Ok(err.into_inner()),
                Err(TryLockError::WouldBlock) => std::thread::sleep(POLL),
            }
        }
    }
}

impl Reading {
    pub(crate) fn next_line(
        &mut self,
        ended: &AtomicBool,
        output: &mut dyn Write,
        prompt: &str,
    ) -> io::Result<String> {
        if self.pending {
            self.pending = matches!(self.lines.try_recv(), Err(TryRecvError::Empty));
            if self.pending {
                say(output, ended, STALE)?;
                let _ = self.wait(ended);
            }
        }
        say(output, ended, prompt)?;
        self.pending = self.want.send(()).is_ok();
        self.wait(ended)
    }
}

fn read_stdin_line() -> Line {
    let mut line = String::new();
    io::stdin().read_line(&mut line).map(|_| line)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A reader whose lines the test types, and a signal each time a line
    /// is asked for.
    pub(crate) fn typed() -> (LineReader, Sender<&'static str>, Receiver<()>) {
        let (typing, typed) = channel::<&'static str>();
        let (ask, asks) = channel();
        let reader = LineReader::spawn(move || {
            let _ = ask.send(());
            Ok(typed.recv().unwrap_or_default().to_string())
        });
        (reader, typing, asks)
    }

    /// Output that hands each write to the test as it happens.
    pub(crate) struct Shown(pub(crate) Sender<String>);

    impl Write for Shown {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let _ = self.0.send(String::from_utf8_lossy(bytes).into_owned());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    pub(crate) const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn a_line_asked_for_by_an_ended_prompt_never_answers_a_later_one() {
        let (reader, typing, asks) = typed();
        let ended = AtomicBool::new(false);
        let (shows, shown) = channel();
        let reader = &reader;
        std::thread::scope(|scope| {
            // Owned here, so a failed check ends the input and the prompt
            // threads instead of leaving them waiting.
            let typing = typing;
            let first = scope.spawn(|| reader.next_line(&ended, &mut io::sink(), "a> "));
            asks.recv_timeout(WAIT).unwrap();
            ended.store(true, Ordering::SeqCst);
            let err = first.join().unwrap().unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
            assert!(reader.0.lock().unwrap().pending);
            let open = AtomicBool::new(false);
            let second = scope.spawn(move || reader.next_line(&open, &mut Shown(shows), "b> "));
            assert_eq!(shown.recv_timeout(WAIT).unwrap(), STALE);
            typing.send("typed for a\n").unwrap();
            assert_eq!(shown.recv_timeout(WAIT).unwrap(), "b> ");
            asks.recv_timeout(WAIT).unwrap();
            assert_eq!(
                shown.recv_timeout(POLL * 2),
                Err(RecvTimeoutError::Timeout),
                "a slow answer should leave the prompt open without repeating it"
            );
            typing.send("fresh\n").unwrap();
            assert_eq!(second.join().unwrap().unwrap(), "fresh\n");
            assert!(!reader.0.lock().unwrap().pending);
        });
        let mut output = Vec::new();
        assert_eq!(
            reader
                .next_line(&ended, &mut output, "c> ")
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert!(output.is_empty());
        assert!(
            asks.recv_timeout(POLL).is_err(),
            "an ended prompt reads nothing"
        );
        let open = AtomicBool::new(false);
        assert_eq!(reader.next_line(&open, &mut io::sink(), "").unwrap(), "");
    }

    #[test]
    fn a_reader_that_stops_reads_as_the_end_of_input() {
        let reader = LineReader::spawn(|| panic!("input gone"));
        let open = AtomicBool::new(false);
        for _ in 0..2 {
            let mut output = Vec::new();
            assert_eq!(reader.next_line(&open, &mut output, "> ").unwrap(), "");
            assert_eq!(output, b"> ", "no stale-line notice once input is gone");
        }
    }

    #[test]
    fn stdin_reads_a_line_then_eof_in_an_isolated_profile() {
        if !crate::isolated_test_profile::enter_with_input(
            "terminal_input::tests::stdin_reads_a_line_then_eof_in_an_isolated_profile",
            b"answer\n",
        ) {
            return;
        }
        let open = AtomicBool::new(false);
        let next = || {
            LineReader::stdin()
                .next_line(&open, &mut io::sink(), "> ")
                .unwrap()
        };
        assert_eq!(next(), "answer\n");
        assert_eq!(next(), "");
    }

    #[test]
    fn an_already_arrived_answer_is_discarded_without_an_extra_prompt() {
        let (want, wanted) = channel();
        let (send, lines) = channel();
        send.send(Ok("late\n".into())).unwrap();
        let reader = LineReader(Mutex::new(Reading {
            want,
            lines,
            pending: true,
        }));
        let next = std::thread::spawn(move || {
            wanted.recv_timeout(WAIT).unwrap();
            send.send(Ok("new\n".into())).unwrap();
        });
        let mut output = Vec::new();
        let line = reader
            .next_line(&AtomicBool::new(false), &mut output, "> ")
            .unwrap();
        next.join().unwrap();
        assert_eq!(line, "new\n");
        assert_eq!(output, b"> ");
    }

    #[test]
    fn waiting_for_another_prompt_stops_when_the_request_ends() {
        let (reader, _typing, _asks) = typed();
        let ended = AtomicBool::new(false);
        let active = reader.0.lock().unwrap();
        let (starting, started) = channel();
        let (done, result) = channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                starting.send(()).unwrap();
                let mut output = Vec::new();
                let error = reader.next_line(&ended, &mut output, "> ").unwrap_err();
                done.send((error.kind(), output)).unwrap();
            });
            started.recv_timeout(WAIT).unwrap();
            let waiting = result.recv_timeout(POLL);
            ended.store(true, Ordering::SeqCst);
            let received = result.recv_timeout(WAIT);
            drop(active);
            assert_eq!(waiting, Err(RecvTimeoutError::Timeout));
            assert_eq!(received.unwrap(), (io::ErrorKind::TimedOut, Vec::new()));
        });
    }
    #[test]
    fn the_next_prompt_can_read_after_a_panic_with_the_lock_held() {
        let reader = LineReader::spawn(|| Ok("fresh\n".into()));
        let panic = std::panic::catch_unwind(|| {
            let _guard = reader.0.lock().unwrap();
            panic!("interrupted prompt");
        });
        assert!(panic.is_err());
        assert_eq!(
            reader
                .next_line(&AtomicBool::new(false), &mut io::sink(), "> ")
                .unwrap(),
            "fresh\n"
        );
    }

    #[test]
    fn standard_input_has_one_shared_reader() {
        assert!(std::ptr::eq(LineReader::stdin(), LineReader::stdin()));
    }
}
