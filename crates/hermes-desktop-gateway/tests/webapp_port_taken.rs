//! A Webapp port another process takes before the runtime binds it: the collision behind the
//! `webapp-launch` failures on CI, forced by holding the port.
#![cfg(unix)]

mod webapp_support;

use serde_json::json;
use webapp_support::{control, free_port, private_home, serving_on};

#[test]
#[should_panic(expected = "another process took each port before the Webapp bound it")]
fn a_taken_port_leaves_the_webapp_unavailable() {
    let (_dir, home) = private_home();
    let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    serving_on(&home, [taken.local_addr().unwrap().port()]);
}

#[test]
fn a_taken_port_is_replaced_by_the_next() {
    let (_dir, home) = private_home();
    let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let free = free_port();
    let (_runtime, origin) = serving_on(&home, [taken.local_addr().unwrap().port(), free]);
    assert_eq!(origin, format!("http://127.0.0.1:{free}"));
    let launch = control(&home, "webapp-launch", json!({}));
    assert!(launch["result"]["url"].is_string(), "{launch}");
}
