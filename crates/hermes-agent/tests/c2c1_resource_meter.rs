//! C2C-1 TurnResourceMeter accounting and formatting tests.

use std::time::Duration;

use hermes_agent::resource_meter::TurnResourceMeter;

#[test]
fn turn_resource_meter_tracks_tokens_tools_duration_and_formats_cleanly() {
    let mut meter = TurnResourceMeter::new();
    assert_eq!(meter.format_if_enabled(false), None);
    assert_eq!(meter.total_tokens(), 0);

    meter.record_tokens(1200, 350, 0);
    meter.record_tool_call();
    meter.set_elapsed(Duration::from_millis(1400));
    assert_eq!(meter.total_tokens(), 1550);
    assert_eq!(
        meter.format_if_enabled(true).as_deref(),
        Some("[meter] 1200 in / 350 out | 1 tool | 1.4s")
    );

    meter.record_tokens(100, 50, 800);
    meter.record_tool_call();
    assert_eq!(
        meter.format_if_enabled(true).as_deref(),
        Some("[meter] 1300 in / 400 out (800 cached) | 2 tools | 1.4s")
    );
}
