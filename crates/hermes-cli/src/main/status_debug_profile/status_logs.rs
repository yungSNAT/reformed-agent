// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `reformed status`, `reformed dashboard`, and `reformed logs` handlers.

use std::path::Path;
use std::sync::Arc;

use hermes_core::AgentError;
use hermes_desktop_gateway::dashboard::{self, Dashboard};
use hermes_desktop_gateway::webapp::handoff;

use crate::profile_store::{cfg_err, cli_config_dir, list_profile_stems};
use crate::{
    default_tool_policy_counters_path, hermes_state_root, load_config, load_tool_policy_counters,
    route_health_state_path_for_cli, running_gateway_pid, Cli,
};

#[derive(serde::Deserialize)]
struct RouteHealthFile {
    #[serde(default)]
    summary: Option<RouteHealthSummary>,
}

#[derive(serde::Deserialize)]
struct RouteHealthSummary {
    overall: Option<String>,
    entries: Option<u64>,
    average_score: Option<f64>,
}

fn non_empty_env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn print_route_health(path: &Path) {
    if !path.exists() {
        println!("Route health: (not generated) run `hermes route-health` to compute.");
        return;
    }
    let parsed = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<RouteHealthFile>(&raw).ok());
    let Some(file) = parsed else {
        println!(
            "Route health: unavailable (failed to parse {})",
            path.display()
        );
        return;
    };
    let s = file.summary.as_ref();
    println!(
        "Route health: overall={} entries={} avg_score={:.3}",
        s.and_then(|x| x.overall.as_deref()).unwrap_or("unknown"),
        s.and_then(|x| x.entries).unwrap_or(0),
        s.and_then(|x| x.average_score).unwrap_or(0.0),
    );
}

fn print_saved_state(config_dir: &Path) {
    let sessions_dir = config_dir.join("sessions");
    if sessions_dir.exists() {
        let count = std::fs::read_dir(&sessions_dir)
            .map(|e| e.flatten().count())
            .unwrap_or(0);
        println!("Saved sessions: {count}");
    }
    let profiles_dir = config_dir.join("profiles");
    if profiles_dir.exists() {
        let profiles = list_profile_stems(&profiles_dir);
        let label = if profiles.is_empty() {
            "(none)".to_owned()
        } else {
            profiles.join(", ")
        };
        println!("Profiles: {label}");
    }
}

/// Handle `reformed status`.
pub(crate) fn run_status(cli: Cli) -> Result<(), AgentError> {
    println!("Reformed Agent \u{2014} Status\n=====================\n");
    println!("Version: {}", env!("CARGO_PKG_VERSION"));
    let cfg = load_config(cli.config_dir.as_deref()).map_err(|e| cfg_err(e.to_string()))?;
    println!(
        "Model:   {}",
        cfg.model.as_deref().unwrap_or("(default: gpt-5.5)")
    );
    println!(
        "Personality: {}",
        cfg.personality.as_deref().unwrap_or("(none)")
    );
    println!("Max turns: {}", cfg.max_turns);

    let platforms: Vec<String> = cfg
        .platforms
        .iter()
        .filter(|(_, pc)| pc.enabled)
        .map(|(n, _)| format!("{n}{}", hermes_gateway::platforms::send_only_mark(n)))
        .collect();
    let plat_label = if platforms.is_empty() {
        "(none enabled)".to_owned()
    } else {
        platforms.join(", ")
    };
    println!("Platforms: {plat_label}");

    let config_dir = hermes_config::hermes_home();
    println!("\nConfig dir: {}", config_dir.display());
    let mode = non_empty_env_or("HERMES_TOOL_POLICY_MODE", "enforce");
    let preset = non_empty_env_or("HERMES_TOOL_POLICY_PRESET", "relaxed");
    let c = load_tool_policy_counters(&default_tool_policy_counters_path()).unwrap_or_default();
    println!(
        "Tool policy: mode={mode} preset={preset} counters(allow={}, deny={}, audit={}, simulate={}, would_block={})",
        c.allow, c.deny, c.audit_only, c.simulate, c.would_block,
    );
    print_route_health(&route_health_state_path_for_cli(&cli));
    print_saved_state(&config_dir);
    Ok(())
}

/// `reformed dashboard` (and `serve`): read-only web dashboard on loopback until Ctrl+C.
pub(crate) async fn run_dashboard(
    cli: Cli,
    host: String,
    port: u16,
    no_open: bool,
) -> Result<(), AgentError> {
    let listener = dashboard::bind(&host, port).map_err(AgentError::Config)?;
    let board = Arc::new(Dashboard::new(
        hermes_state_root(&cli),
        listener.local_addr()?,
        running_gateway_pid,
    ));
    let open = !no_open && !hermes_cli::browser_open_disabled() && handoff::launch_links_checked();
    let server = dashboard::serve(listener, Arc::clone(&board), async {
        let _ = tokio::signal::ctrl_c().await;
    });
    tokio::pin!(server);
    println!("Press Ctrl+C to stop the dashboard.");
    tokio::select! {
        biased;
        result = &mut server => result?,
        shown = show_dashboard_link(&board, open) => { shown?; server.await?; }
    }
    Ok(())
}

async fn show_dashboard_link(board: &Dashboard, open: bool) -> Result<(), AgentError> {
    if open {
        let link = board.launch_link(true).map_err(AgentError::Config)?;
        let ok = tokio::process::Command::from(hermes_cli::browser_open_command(&link))
            .kill_on_drop(true)
            .status()
            .await
            .is_ok_and(|s| s.success());
        if ok {
            println!("Opened the dashboard in your browser.");
            return Ok(());
        }
    }
    let link = board.launch_link(false).map_err(AgentError::Config)?;
    println!(
        "Open the dashboard with this link within {} seconds. It works once and signs the browser in as you, so keep it private:\n  {link}",
        handoff::LAUNCH_TTL.as_secs()
    );
    Ok(())
}

pub(crate) fn report_tail_wait_status(status: std::io::Result<std::process::ExitStatus>) {
    match status {
        Ok(s) if !s.success() => eprintln!("tail exited with status: {s}"),
        Err(e) => eprintln!("Error waiting for tail: {e}"),
        Ok(_) => {}
    }
}

pub(crate) async fn run_logs(cli: Cli, lines: u32, follow: bool) -> Result<(), AgentError> {
    let log_file = cli_config_dir(&cli).join("logs").join("hermes.log");
    if !tokio::fs::try_exists(&log_file).await.unwrap_or(false) {
        println!(
            "No log file found at: {}\nLogs are written here during interactive sessions.",
            log_file.display()
        );
        return Ok(());
    }
    if follow {
        println!("Tailing {}... (Ctrl+C to stop)\n", log_file.display());
        let mut child = tokio::process::Command::new("tail")
            .args(["-f", "-n", &lines.to_string()])
            .arg(&log_file)
            .spawn()
            .map_err(|e| AgentError::Io(format!("Failed to tail log file: {e}")))?;
        tokio::select! {
            status = child.wait() => report_tail_wait_status(status),
            _ = tokio::signal::ctrl_c() => { child.kill().await.ok(); println!("\nStopped tailing logs."); }
        }
        return Ok(());
    }
    let content = tokio::fs::read_to_string(&log_file)
        .await
        .map_err(|e| AgentError::Io(format!("Failed to read log file: {e}")))?;
    let all_lines: Vec<&str> = content.lines().collect();
    let start = all_lines.len().saturating_sub(lines as usize);
    for line in &all_lines[start..] {
        println!("{line}");
    }
    println!(
        "\n(Showing last {} of {} lines from {})",
        all_lines.len() - start,
        all_lines.len(),
        log_file.display()
    );
    Ok(())
}
