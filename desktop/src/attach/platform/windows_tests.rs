// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Windows named pipe discovery through the shared verified pipe client.

use std::path::Path;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::thread::JoinHandle;

use hermes_config::owner_only::local_pipe;
use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;

use super::resolve;
use crate::attach::OTHER_VERSION;
use crate::attach::health::tests as health_server;
use crate::rpc::GatewayToken;

const TICKET: &str = "abcdefghijklmnopqrstuvwxyz0123456789-_AB";

/// Serves the profile's pipe, answering one request per raw reply line in order.
fn serve(home: PathBuf, replies: Vec<String>) -> JoinHandle<Vec<Value>> {
    let (ready, bound) = mpsc::channel();
    let server = thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async move {
            let mut listener = local_pipe::bind(&home).expect("bind pipe");
            ready.send(()).expect("ready");
            let mut requests = Vec::new();
            for reply in replies {
                let pipe = listener.accept().await.expect("accept");
                let (read, mut write) = tokio::io::split(pipe);
                let mut line = String::new();
                BufReader::new(read)
                    .read_line(&mut line)
                    .await
                    .expect("read request");
                requests.push(serde_json::from_str(&line).expect("json request"));
                write.write_all(reply.as_bytes()).await.expect("reply");
                write.flush().await.expect("flush");
            }
            requests
        })
    });
    bound.recv().expect("pipe bound");
    server
}

fn canonical(temp: &TempDir) -> PathBuf {
    local_pipe::canonical_home(temp.path()).expect("canonical home")
}

fn identify(home: &Path, pid: u32, origin: &str) -> String {
    let reply = json!({"protocol": 1, "ok": true, "id": 1, "result": {
        "runtime_protocol": 1, "state": "ready", "api_origin": origin,
        "instance_id": "ours", "hermes_home": home.to_str().expect("utf-8 home"), "pid": pid
    }});
    format!("{reply}\n")
}

fn ticket(home: &Path) -> String {
    let reply = json!({"protocol": 1, "ok": true, "id": 2, "result": {
        "runtime_protocol": 1, "ticket": TICKET,
        "profile_id": home.to_str().expect("utf-8 home"), "instance_id": "ours"
    }});
    format!("{reply}\n")
}

#[test]
fn resolves_the_profile_gateway_and_its_ticket() {
    let temp = TempDir::new().expect("tempdir");
    let home = canonical(&temp);
    let version = json!({"version": env!("CARGO_PKG_VERSION")});
    let (web, _health) = health_server::serve(health_server::ok(&version));
    let status = identify(&home, std::process::id(), &format!("http://{web}"));
    let server = serve(home.clone(), vec![status, ticket(&home)]);
    let (addr, token) = resolve(temp.path()).expect("attach target");
    assert_eq!(addr, web);
    assert_eq!(
        token,
        GatewayToken::ticket(TICKET.to_owned()).expect("valid")
    );
    let verbs: Vec<Value> = server
        .join()
        .expect("server")
        .into_iter()
        .map(|request| request["verb"].clone())
        .collect();
    assert_eq!(verbs, [json!("identify"), json!("session-ticket")]);
}

#[test]
fn a_gateway_of_another_version_is_refused_before_any_ticket() {
    let temp = TempDir::new().expect("tempdir");
    let home = canonical(&temp);
    let (web, _health) = health_server::serve(health_server::ok(&json!({"version": "0.0.1"})));
    let status = identify(&home, std::process::id(), &format!("http://{web}"));
    let server = serve(home.clone(), vec![status]);
    let err = resolve(temp.path()).expect_err("another version");
    assert!(err.starts_with(OTHER_VERSION), "{err}");
    assert_eq!(server.join().expect("server").len(), 1);
}

#[test]
fn a_gateway_naming_another_process_is_refused_before_any_ticket() {
    let temp = TempDir::new().expect("tempdir");
    let home = canonical(&temp);
    let status = identify(&home, std::process::id() + 1, "http://127.0.0.1:9191");
    let server = serve(home.clone(), vec![status]);
    assert_eq!(
        resolve(temp.path()).map(|_| ()),
        Err("permanent: The program that answered is not the shared gateway, so the app did not connect".to_owned())
    );
    assert_eq!(server.join().expect("server").len(), 1);
}

#[test]
fn no_gateway_missing_home_and_malformed_replies_are_errors() {
    let temp = TempDir::new().expect("tempdir");
    let err = resolve(temp.path()).expect_err("no gateway");
    assert!(
        err.starts_with("The app could not connect to the shared gateway: "),
        "{err}"
    );

    let err = resolve(&temp.path().join("absent")).expect_err("missing home");
    assert!(
        err.starts_with("The app could not open the profile folder: "),
        "{err}"
    );

    let home = canonical(&temp);
    let server = serve(home, vec!["not json\n".to_owned()]);
    assert_eq!(
        resolve(temp.path()).map(|_| ()),
        Err("The shared gateway sent an answer that this app cannot read".to_owned())
    );
    assert_eq!(server.join().expect("server").len(), 1);
}
