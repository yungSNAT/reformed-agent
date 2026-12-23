//! The settings files of one home, read together.

use std::path::Path;

use super::{
    io_to_config_error, load_from_json_inner, load_from_yaml_inner, normalize_provider_secrets,
    validate_config, yaml_to_config_error, ConfigError,
};
use crate::config::GatewayConfig;
use crate::merge::{merge_configs, FileSettings};

/// The settings files of a home, lowest priority first.
const CONFIG_FILES: [&str; 3] = ["gateway.json", "config.yaml", "cli-config.yaml"];

/// What the settings files in `home` say together, with each `${VAR}` left as written and no
/// environment override. `skip` gets each file that does not load or is not valid: it returns
/// `Ok` to go on without the file.
pub fn load_config_files(
    home: &Path,
    skip: impl FnMut(&Path, ConfigError) -> Result<(), ConfigError>,
) -> Result<GatewayConfig, ConfigError> {
    read_config_files(home, false, skip)
}

/// [`load_config_files`], which with `expand_env_refs` fills in each `${VAR}` and leaves it to the
/// caller to validate the result.
pub(super) fn read_config_files(
    home: &Path,
    expand_env_refs: bool,
    mut skip: impl FnMut(&Path, ConfigError) -> Result<(), ConfigError>,
) -> Result<GatewayConfig, ConfigError> {
    let mut files = Vec::new();
    for path in CONFIG_FILES.map(|name| home.join(name)) {
        match read_config_file(&path, expand_env_refs) {
            Ok(file) => files.extend(file),
            Err(err) => skip(&path, err)?,
        }
    }
    merge_configs(&files).map_err(yaml_to_config_error)
}

/// `None` for a file that does not exist.
fn read_config_file(
    path: &Path,
    expand_env_refs: bool,
) -> Result<Option<FileSettings>, ConfigError> {
    if !path.try_exists().map_err(io_to_config_error)? {
        return Ok(None);
    }
    let is_json = path
        .extension()
        .is_some_and(|extension| extension == "json");
    let (root, alone) = if is_json {
        load_from_json_inner(path)?
    } else {
        load_from_yaml_inner(path, expand_env_refs)?
    };
    if !expand_env_refs && !is_json {
        let mut checked = alone.clone();
        normalize_provider_secrets(&mut checked);
        validate_config(&checked)?;
    }
    Ok(Some(FileSettings::new(&root, alone)))
}

#[cfg(test)]
mod tests;
