// The gateway service's launchd labels and plist paths (macOS).

/// The launchd label this binary installs, then the one releases before the rename installed.
#[cfg(any(target_os = "macos", test))]
const GATEWAY_LAUNCHD_LABELS: [&str; 2] = ["com.reformed_agent.gateway", "com.hermes_agent_ultra.gateway"];

#[cfg(target_os = "macos")]
fn gateway_launchd_label() -> &'static str {
    GATEWAY_LAUNCHD_LABELS[0]
}

/// The installed gateway service's plist in `agents` and its label: this binary's, else the one
/// an earlier release installed, so `gateway status`, `stop` and `uninstall` still find it.
/// This binary's when neither is installed.
#[cfg(any(target_os = "macos", test))]
fn installed_gateway_launchd(agents: &Path) -> (PathBuf, &'static str) {
    let plist = |label: &str| agents.join(format!("{label}.plist"));
    GATEWAY_LAUNCHD_LABELS
        .into_iter()
        .find(|label| plist(label).exists())
        .map_or_else(
            || (plist(GATEWAY_LAUNCHD_LABELS[0]), GATEWAY_LAUNCHD_LABELS[0]),
            |label| (plist(label), label),
        )
}

#[cfg(target_os = "macos")]
fn installed_gateway_launchd_service() -> Option<(PathBuf, &'static str)> {
    let agents = dirs::home_dir()?.join("Library").join("LaunchAgents");
    Some(installed_gateway_launchd(&agents))
}

#[cfg(target_os = "macos")]
fn gateway_launchd_plist_path() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    Some(
        home.join("Library")
            .join("LaunchAgents")
            .join(format!("{}.plist", gateway_launchd_label())),
    )
}
