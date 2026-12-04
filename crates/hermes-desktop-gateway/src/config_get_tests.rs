//! How each setting reads values the file may hold, as upstream normalises them.

use serde_json::{json, Map, Value};

use super::*;

fn display(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap()
}

#[test]
fn truth_follows_python() {
    for (value, want) in [
        (json!(null), false),
        (json!(false), false),
        (json!(true), true),
        (json!(0), false),
        (json!(0.5), true),
        (json!(""), false),
        (json!("x"), true),
        (json!([]), false),
        (json!([1]), true),
        (json!({}), false),
        (json!({"a": 1}), true),
    ] {
        assert_eq!(truthy(&value), want, "{value}");
    }
}

#[test]
fn reasoning_effort_forms() {
    for (raw, want) in [
        (None, "medium"),
        (Some(json!(null)), "medium"),
        (Some(json!("")), "medium"),
        (Some(json!(false)), "none"),
        (Some(json!(0)), "medium"),
        (Some(json!(3)), "3"),
        (Some(json!("low")), "low"),
        (Some(json!({"enabled": false, "effort": "high"})), "none"),
        (Some(json!({"enabled": true, "effort": " xhigh "})), "xhigh"),
        (Some(json!({"effort": "  "})), "medium"),
        (Some(json!({"effort": 2})), "2"),
        (Some(json!({})), "medium"),
    ] {
        assert_eq!(effort(raw.as_ref()), want, "{raw:?}");
    }
}

#[test]
fn display_words_fall_back_to_their_defaults() {
    let shown = display(json!({"details_mode": "Shouty", "thinking_mode": "truncated"}));
    assert_eq!(details_mode(&shown), "collapsed");
    assert_eq!(thinking_mode(&shown), "truncated");
    let shown = display(json!({"details_mode": 7, "thinking_mode": "nope"}));
    assert_eq!(thinking_mode(&shown), "collapsed");
}

#[test]
fn statusbar_positions() {
    for (raw, want) in [
        (None, "top"),
        (Some(json!(false)), "off"),
        (Some(json!(true)), "top"),
        (Some(json!(" OFF ")), "off"),
        (Some(json!("middle")), "top"),
    ] {
        assert_eq!(statusbar(raw.as_ref()), want, "{raw:?}");
    }
}

#[test]
fn mouse_tracking_aliases() {
    assert_eq!(mouse(None), "all");
    assert_eq!(mouse(Some(&json!("on"))), "all");
    for (shown, want) in [
        (json!({}), "all"),
        (json!({"tui_mouse": false}), "off"),
        (json!({"mouse_tracking": "all", "tui_mouse": false}), "all"),
        (json!({"mouse_tracking": "No"}), "off"),
        (json!({"mouse_tracking": "0"}), "off"),
        (json!({"mouse_tracking": "click"}), "buttons"),
        (json!({"mouse_tracking": "wheel"}), "wheel"),
        (json!({"mouse_tracking": "whatever"}), "all"),
        (json!({"mouse_tracking": 0}), "off"),
        (json!({"mouse_tracking": 1}), "all"),
    ] {
        assert_eq!(mouse(Some(&shown)), want, "{shown}");
    }
}

#[test]
fn a_config_that_is_not_a_mapping_reads_as_empty() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.yaml"), "- a\n- b\n").unwrap();
    let params = Map::from_iter([("key".to_string(), json!("full"))]);
    assert_eq!(value(home.path(), &params), Ok(json!({"config": {}})));
    let params = Map::from_iter([("key".to_string(), json!("busy"))]);
    assert_eq!(
        value(home.path(), &params),
        Ok(json!({"value": "interrupt"}))
    );
}

/// A request answered busy is dropped after its handler's first poll (`serve_socket`), so
/// that poll must not have started a read or a git probe, which would outlive it. A task a
/// handler spawns to block runs on a pool thread, which this runtime counts as it starts.
#[test]
fn a_request_dropped_at_its_first_poll_has_started_no_task() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use futures::FutureExt;

    let threads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&threads);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .on_thread_start(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        })
        .build()
        .unwrap();
    runtime.block_on(async {
        let home = tempfile::tempdir().unwrap();
        let config = hermes_config::load_config(home.path().to_str()).unwrap();
        let chat = Arc::new(crate::chat::Chat::new(config));
        let (outbox, _events) = tokio::sync::mpsc::unbounded_channel();
        let conn = crate::chat::Conn::new(1, outbox, false);
        let before = threads.load(Ordering::SeqCst);
        for key in ["project", "full", "mtime"] {
            let params = Map::from_iter([("key".to_string(), json!(key))]);
            let request = Request {
                chat: Arc::clone(&chat),
                conn: conn.clone(),
                params,
            };
            assert!(get(request).now_or_never().is_none(), "{key} waits");
        }
        // A pool thread starts on its own thread: give one time to be counted.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(threads.load(Ordering::SeqCst), before);
    });
}
