//! A stand-in for the engine, used only by the supervisor's tests. It is started as
//! `engine_fixture <mode> [values...] desktop-gateway --private` (or `... --version`), reads the
//! token line like the real gateway, and then behaves as its mode says.

use std::io::{BufRead, Write};
use std::net::TcpListener;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use reformed_desktop::engine::{Config, EngineState, Supervisor};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).unwrap_or("ready");
    if args.iter().any(|a| a == "--version") {
        return version(mode, &args);
    }
    let value = |at: usize| args.get(at).cloned().unwrap_or_default();
    match mode {
        "exit-at-once" => std::process::exit(4),
        "hang" => forever(),
        "parent" => return parent(&value(1), &value(2), &value(3)),
        _ => {}
    }
    let mut input = std::io::stdin().lock();
    let mut token = String::new();
    input.read_line(&mut token).unwrap();
    let token = token.trim_end();
    let mut out = std::io::stdout().lock();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let ready = format!("HERMES_BACKEND_READY port={port}\n");
    match mode {
        "exit" => std::process::exit(3),
        "silent" => forever(),
        "rubbish" => {
            writeln!(out, "not a ready line").unwrap();
            writeln!(out, "HERMES_BACKEND_READY port=0").unwrap();
            writeln!(out, "HERMES_BACKEND_READY port=70000").unwrap();
            out.flush().unwrap();
            forever();
        }
        "burst" => {
            // The ready line and later lines reach the supervisor in one read.
            write!(out, "{ready}after one\nafter two\n").unwrap();
        }
        "noisy" => {
            let mut err = std::io::stderr().lock();
            writeln!(err, "token is {token} here").unwrap();
            writeln!(err, "key {} end", "ab".repeat(30)).unwrap();
            for n in 0..2000 {
                writeln!(err, "noise line {n} {}", "x ".repeat(50)).unwrap();
            }
            writeln!(err, "{}", "y".repeat(10_000)).unwrap();
            write!(out, "{ready}").unwrap();
        }
        "report" => {
            let mut file = String::from("ARGV\n");
            for arg in std::env::args() {
                file += &format!("{arg}\n");
            }
            file += "ENV\n";
            for (name, value) in std::env::vars() {
                file += &format!("{name}={value}\n");
            }
            file += &format!("TOKEN\n{token}\n");
            std::fs::write(value(1), file).unwrap();
            write!(out, "{ready}").unwrap();
        }
        "tokens" => {
            // One token per run, so a test can see each start used a new one.
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(value(1))
                .unwrap();
            writeln!(file, "{token}").unwrap();
            write!(out, "{ready}").unwrap();
            out.flush().unwrap();
            std::thread::sleep(Duration::from_millis(50));
            std::process::exit(1);
        }
        "beat" => {
            write!(out, "{ready}").unwrap();
            out.flush().unwrap();
            // Like the real gateway: the pipe closing ends it.
            drop(input);
            std::thread::spawn(|| {
                let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
                std::process::exit(0);
            });
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(value(1))
                .unwrap();
            loop {
                file.write_all(b".").unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        // `ready` and `wrong-version`: serve until the pipe closes, then say so.
        _ => write!(out, "{ready}").unwrap(),
    }
    out.flush().unwrap();
    drop(out);
    let _ = std::io::copy(&mut input, &mut std::io::sink());
    if mode == "ready" && !value(1).is_empty() {
        std::fs::write(value(1), "eof").unwrap();
    }
}

fn version(mode: &str, args: &[String]) {
    let own = env!("CARGO_PKG_VERSION");
    match mode {
        "wrong-version" => println!("hermes-agent-ultra {}", args[1]),
        "bad-version" => println!("no number here"),
        "hang" => forever(),
        _ => println!("hermes-agent-ultra {own}"),
    }
}

fn forever() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// `parent <engine fixture> <beat file> <home>`: supervises a fixture engine that beats into a
/// file, says `up` once it runs, and waits to be killed.
fn parent(engine: &str, beat: &str, home: &str) {
    let mut config = Config::new(engine.into(), home.into());
    config.prefix_args = vec!["beat".into(), beat.into()];
    let (tx, rx) = channel();
    let supervisor = Supervisor::start(
        config,
        std::sync::Arc::new(move |state: &EngineState| {
            let _ = tx.send(matches!(state, EngineState::Running(_)));
        }),
    );
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(60) {
        if rx.recv_timeout(Duration::from_secs(1)).unwrap_or(false) {
            println!("up");
            std::io::stdout().flush().unwrap();
            forever();
        }
    }
    drop(supervisor);
    std::process::exit(1);
}
