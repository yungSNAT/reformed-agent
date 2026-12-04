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
