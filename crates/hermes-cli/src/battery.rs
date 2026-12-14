//! The battery level `/battery` puts in the TUI status bar: read from sysfs on Linux and
//! `GetSystemPowerStatus` on Windows. Other platforms have no reader here.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Whether this platform has a battery reader.
pub const SUPPORTED: bool = cfg!(any(target_os = "linux", windows));

/// One reading: `percent` within 0 to 100, `plugged` when on mains power.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub percent: u8,
    pub plugged: bool,
}

/// The status bar asks at each repaint, so a reading is kept this long.
const CACHE_TTL: Duration = Duration::from_secs(8);
/// [`VISIBLE`] before `display.battery` has been read.
const UNREAD: u8 = 2;
static VISIBLE: AtomicU8 = AtomicU8::new(UNREAD);
static CACHE: Mutex<Option<(Instant, Option<Reading>)>> = Mutex::new(None);

/// Whether the status bar shows the battery: `display.battery` until `/battery` sets it.
pub fn visible() -> bool {
    match VISIBLE.load(Ordering::Relaxed) {
        UNREAD => {
            let on = hermes_config::load_effective_config_yaml_value(
                &hermes_config::paths::config_path(),
            )
            .as_ref()
            .and_then(|root| root.pointer("/display/battery"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
            set_visible(on);
            on
        }
        state => state == 1,
    }
}

/// Shows or hides the battery in the status bar for this process.
pub fn set_visible(on: bool) {
    VISIBLE.store(u8::from(on), Ordering::Relaxed);
}

/// A fresh reading, or `None` with no battery.
#[cfg(target_os = "linux")]
pub fn read() -> Option<Reading> {
    read_sysfs(std::path::Path::new("/sys/class/power_supply"))
}

/// A fresh reading, or `None` with no battery.
#[cfg(windows)]
pub fn read() -> Option<Reading> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    // SAFETY: an all-zero SYSTEM_POWER_STATUS is a valid value of this plain C struct.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: `status` is a live, writable SYSTEM_POWER_STATUS for the call's duration.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe { GetSystemPowerStatus(&mut status) } != 0;
    windows_reading(
        ok,
        status.ACLineStatus,
        status.BatteryFlag,
        status.BatteryLifePercent,
    )
}

/// No reader on this platform.
#[cfg(not(any(target_os = "linux", windows)))]
pub fn read() -> Option<Reading> {
    None
}

/// `🔋 82%`, or `⚡ 82%` on mains power.
pub fn format(reading: Reading) -> String {
    let glyph = if reading.plugged {
        '\u{26a1}'
    } else {
        '\u{1f50b}'
    };
    format!("{glyph} {}%", reading.percent)
}

/// The status bar's battery label: `None` while hidden or with nothing to read.
pub fn status_label() -> Option<String> {
    if !visible() {
        return None;
    }
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let reading = match *cache {
        Some((at, reading)) if at.elapsed() < CACHE_TTL => reading,
        _ => {
            let reading = read();
            *cache = Some((Instant::now(), reading));
            reading
        }
    };
    reading.map(format)
}

/// `line` with the battery label in front while `/battery` is on.
pub fn in_status_line(line: String) -> String {
    match status_label() {
        Some(label) => format!("{label} | {line}"),
        None => line,
    }
}

/// The first system battery under `root` (`/sys/class/power_supply`), skipping the batteries
/// of devices such as mice.
#[cfg(any(target_os = "linux", test))]
fn read_sysfs(root: &std::path::Path) -> Option<Reading> {
    let field = |dir: &std::path::Path, name: &str| {
        std::fs::read_to_string(dir.join(name))
            .ok()
            .map(|text| text.trim().to_ascii_lowercase())
    };
    let mut supplies: Vec<_> = std::fs::read_dir(root)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    supplies.sort();
    supplies.iter().find_map(|dir| {
        if field(dir, "type")? != "battery" || field(dir, "scope").as_deref() == Some("device") {
            return None;
        }
        let percent = field(dir, "capacity")?.parse::<u16>().ok()?.min(100) as u8;
        let status = field(dir, "status").unwrap_or_default();
        let plugged = matches!(status.as_str(), "charging" | "full" | "not charging");
        Some(Reading { percent, plugged })
    })
}

/// A `SYSTEM_POWER_STATUS` as a reading: flag 128 is no battery, 255 and a percentage of 255
/// are unknown, and AC line status 1 is mains power.
#[cfg(any(windows, test))]
fn windows_reading(ok: bool, ac_line: u8, flag: u8, percent: u8) -> Option<Reading> {
    if !ok || flag == 128 || flag == 255 || percent > 100 {
        return None;
    }
    Some(Reading {
        percent,
        plugged: ac_line == 1,
    })
}

#[cfg(test)]
#[path = "battery_tests.rs"]
mod tests;
