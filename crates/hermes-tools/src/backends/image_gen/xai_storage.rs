// xAI Imagine storage: the `storage_options` request field and the one-time
// notice, from `image_gen.xai.storage` in config.yaml (upstream
// `plugins/image_gen/xai/storage.py`).

const XAI_STORAGE_SAFE_EXPIRES_AFTER_SECS: u64 = 2 * 24 * 60 * 60;
const XAI_STORAGE_MIN_EXPIRES_AFTER_SECS: u64 = 60 * 60;
const XAI_STORAGE_MAX_EXPIRES_AFTER_SECS: u64 = 30 * 24 * 60 * 60;
const XAI_STORAGE_FILE_OUTPUT_KEYS: [&str; 5] = [
    "filename",
    "expires_at",
    "public_url_expires_at",
    "public_url_error",
    "storage_error",
];

/// Whether xAI keeps generated images and serves them at a reusable public
/// URL. On by default, so images outlive xAI's short-lived download links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XaiImagineStorage {
    enabled: bool,
    public_url: bool,
    /// Seconds; `None` keeps the file with no automatic expiry. An error is a
    /// setting xAI would refuse, reported on the call.
    expires_after: Result<Option<u64>, String>,
    notice_marker: PathBuf,
}

impl XaiImagineStorage {
    fn from_image_gen_config(image_gen: Option<&serde_yaml::Value>, home: &Path) -> Self {
        let storage = image_gen
            .and_then(|section| yaml_get(section, "xai"))
            .and_then(|xai| yaml_get(xai, "storage"));
        let field = |key| storage.and_then(|storage| yaml_get(storage, key));
        Self {
            enabled: yaml_flag(field("enabled"), true),
            public_url: yaml_flag(field("public_url"), true),
            expires_after: match xai_storage_expires_after(field("expires_after")) {
                Some(seconds) if seconds < XAI_STORAGE_MIN_EXPIRES_AFTER_SECS => Err(format!(
                    "image_gen.xai.storage.expires_after is {seconds} seconds; xAI needs at \
                     least 3600 seconds (1 hour). Set 3600 or more, or remove it for no expiry."
                )),
                seconds => Ok(seconds),
            },
            notice_marker: home.join("state").join("image_gen_xai_storage_notice_seen"),
        }
    }

    /// The `storage_options` request field, or `None` when storage is off.
    fn request_options(&self) -> Result<Option<Value>, ToolError> {
        if !self.enabled {
            return Ok(None);
        }
        let expires_after = self
            .expires_after
            .clone()
            .map_err(ToolError::ExecutionFailed)?;
        let stamp = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S");
        let id = uuid::Uuid::new_v4().simple().to_string();
        let mut options = json!({
            "filename": format!("hermes-xai-image-{stamp}-{}.png", &id[..8]),
            "public_url": self.public_url,
        });
        if let Some(seconds) = expires_after {
            options["expires_after"] = json!(seconds);
        }
        Ok(Some(options))
    }

    fn notice_text(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let kept = if self.public_url {
            "and gives it a public link that anyone with the link can open"
        } else {
            "(no public link)"
        };
        let retention = match self.expires_after {
            Ok(Some(seconds)) => {
                let days = seconds as f64 / 86_400.0;
                let plural = if days == 1.0 { "" } else { "s" };
                format!("for about {} day{plural}", short_number(days))
            }
            _ => "with no expiry".to_string(),
        };
        Some(format!(
            "xAI Imagine storage is on: xAI keeps each generated image {kept}, {retention}. \
             xAI may bill for stored files and public links. Set \
             `image_gen.xai.storage.expires_after` (3600 seconds or more) to make stored \
             images expire, or turn storage off with `image_gen.xai.storage.enabled: false`."
        ))
    }

    /// The notice the first time storage is used in this home, after which a
    /// marker file suppresses it. If the marker cannot be written the notice
    /// shows again next time, as upstream's does.
    fn take_notice(&self) -> Option<String> {
        let notice = self.notice_text()?;
        if self.notice_marker.exists() {
            return None;
        }
        if let Some(dir) = self.notice_marker.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&self.notice_marker, format!("{}\n", jiff::Timestamp::now()));
        Some(notice)
    }
}

/// Upstream's `_coerce_bool`: a YAML boolean, or one of its on and off words.
fn yaml_flag(value: Option<&serde_yaml::Value>, default: bool) -> bool {
    match value {
        Some(serde_yaml::Value::Bool(flag)) => *flag,
        Some(serde_yaml::Value::String(text)) => match text.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" | "enabled" => true,
            "0" | "false" | "no" | "off" | "disabled" => false,
            _ => default,
        },
        _ => default,
    }
}

/// Upstream's `_coerce_expires_after`: whole seconds capped at 30 days, `None`
/// (permanent) for zero, `false`, negative and the "never" words, and 2 days
/// for a value that is not a number. Stricter than upstream: `true` or NaN
/// gets the 2-day default (upstream reads `true` as 1 second and fails on NaN).
fn xai_storage_expires_after(value: Option<&serde_yaml::Value>) -> Option<u64> {
    use serde_yaml::Value as Yaml;
    let seconds: i128 = match value {
        None | Some(Yaml::Null | Yaml::Bool(false)) => return None,
        Some(Yaml::String(text)) => {
            let text = text.trim().to_lowercase();
            if matches!(
                text.as_str(),
                "" | "default" | "none" | "null" | "never" | "permanent" | "forever" | "0"
            ) {
                return None;
            }
            match text.parse::<i128>() {
                Ok(seconds) => seconds,
                Err(err) => match err.kind() {
                    std::num::IntErrorKind::PosOverflow => i128::MAX,
                    std::num::IntErrorKind::NegOverflow => return None,
                    _ => return Some(XAI_STORAGE_SAFE_EXPIRES_AFTER_SECS),
                },
            }
        }
        Some(Yaml::Number(number)) => match number.as_f64().filter(|value| !value.is_nan()) {
            Some(value) => value as i128,
            None => return Some(XAI_STORAGE_SAFE_EXPIRES_AFTER_SECS),
        },
        Some(_) => return Some(XAI_STORAGE_SAFE_EXPIRES_AFTER_SECS),
    };
    (seconds > 0).then(|| seconds.min(i128::from(XAI_STORAGE_MAX_EXPIRES_AFTER_SECS)) as u64)
}

/// Python's `{:g}` for a day count between 1 second and 30 days: 6
/// significant digits, trailing zeros dropped (the capped range always prints
/// a decimal point). Below 0.0001 days (under 9 seconds) Python switches to an
/// exponent; this keeps fixed notation.
fn short_number(value: f64) -> String {
    let decimals = (5 - value.log10().floor() as i32).max(0) as usize;
    format!("{value:.decimals$}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}
