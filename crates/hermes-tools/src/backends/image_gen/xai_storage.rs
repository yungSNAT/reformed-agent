// xAI Imagine storage: the `storage_options` request field and the storage
// notice, from `image_gen.xai.storage` in config.yaml (upstream
// `plugins/image_gen/xai/storage.py`).

const XAI_STORAGE_SAFE_EXPIRES_AFTER_SECS: u64 = 2 * 24 * 60 * 60;
/// xAI's documented minimum for `storage_options.expires_after` (1 hour).
const XAI_STORAGE_MIN_EXPIRES_AFTER_SECS: u64 = 60 * 60;
const XAI_STORAGE_MAX_EXPIRES_AFTER_SECS: u64 = 30 * 24 * 60 * 60;
const XAI_STORAGE_FILE_OUTPUT_KEYS: [&str; 5] = [
    "filename",
    "expires_at",
    "public_url_expires_at",
    "public_url_error",
    "storage_error",
];

/// Whether xAI keeps generated images and serves them at a public URL. Off
/// by default, unlike upstream: with no settings the request carries no
/// `storage_options`, so xAI keeps nothing at our request and makes no public
/// link. `public_url: true` turns storage on with a public link;
/// `enabled: true` alone stores privately. With storage on, `expires_after`
/// must choose the retention (seconds, or `never`), or nothing is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XaiImagineStorage {
    enabled: bool,
    public_url: bool,
    /// Seconds; `None` keeps the file with no automatic expiry (`never`). An
    /// error is a missing choice or a setting xAI would refuse, reported on
    /// the call when storage is on.
    expires_after: Result<Option<u64>, String>,
}

impl XaiImagineStorage {
    fn from_image_gen_config(image_gen: Option<&serde_yaml::Value>) -> Self {
        let storage = image_gen
            .and_then(|section| yaml_get(section, "xai"))
            .and_then(|xai| yaml_get(xai, "storage"));
        let field = |key| storage.and_then(|storage| yaml_get(storage, key));
        let public_url = yaml_flag(field("public_url"), false);
        Self {
            enabled: yaml_flag(field("enabled"), public_url),
            public_url,
            expires_after: match xai_storage_expires_after(field("expires_after")) {
                Some(seconds) if seconds < XAI_STORAGE_MIN_EXPIRES_AFTER_SECS => Err(format!(
                    "image_gen.xai.storage.expires_after is {seconds} seconds; xAI needs at \
                     least {XAI_STORAGE_MIN_EXPIRES_AFTER_SECS} seconds (1 hour). Set \
                     {XAI_STORAGE_MIN_EXPIRES_AFTER_SECS} or more, or `never` for no expiry."
                )),
                Some(seconds) => Ok(Some(seconds)),
                None if is_never(field("expires_after")) => Ok(None),
                None => Err(format!(
                    "image_gen.xai.storage.expires_after must be set when storage is on: a \
                     number of seconds from {XAI_STORAGE_MIN_EXPIRES_AFTER_SECS} (1 hour) to \
                     {XAI_STORAGE_MAX_EXPIRES_AFTER_SECS} (30 days), or `never` to keep images \
                     with no expiry. Nothing was sent."
                )),
            },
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

    /// What xAI keeps under the settings in force, returned with every image
    /// stored; `None` when storage is off.
    fn notice_text(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let retention = match self.expires_after {
            Ok(Some(seconds)) => {
                let days = seconds as f64 / 86_400.0;
                let plural = if days == 1.0 { "" } else { "s" };
                format!("Kept for about {} day{plural}.", short_number(days))
            }
            _ => "Kept with no expiry, as `image_gen.xai.storage.expires_after: never` asks."
                .to_string(),
        };
        let (kept, billed, no_link) = if self.public_url {
            (
                "and gives it a public link that anyone with the link can open",
                "stored files and public links",
                "`image_gen.xai.storage.public_url: false` for no public link, or ",
            )
        } else {
            (
                "in your xAI file storage, with no public link",
                "stored files",
                "",
            )
        };
        Some(format!(
            "xAI keeps this image {kept}. {retention} xAI may bill for {billed}. Set \
             {no_link}`image_gen.xai.storage.enabled: false` to stop storing images."
        ))
    }
}

/// The one explicit word for keeping stored images with no expiry.
fn is_never(value: Option<&serde_yaml::Value>) -> bool {
    value
        .and_then(serde_yaml::Value::as_str)
        .is_some_and(|text| text.trim().eq_ignore_ascii_case("never"))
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
/// (upstream's permanent) for zero, `false`, negative and the "never" words,
/// and 2 days for a value that is not a number. Here only `never` then
/// counts as a choice of no expiry (`is_never`). Stricter than upstream: `true` or NaN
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
