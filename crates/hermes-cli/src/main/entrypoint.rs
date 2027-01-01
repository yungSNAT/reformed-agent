// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// Stack size for the thread that runs the async runtime's main future.
///
/// Windows gives the main thread 1 MiB of stack; Linux and macOS give it 8 MiB.
/// A debug build of this binary needs more than 1 MiB for ordinary commands, so
/// every platform runs the runtime on a thread with the Linux and macOS size.
const MAIN_RUNTIME_STACK_BYTES: usize = 8 * 1024 * 1024;

/// Fast-path version output for bare `--version`, `-V` and `version` invocations so
/// they return immediately without spawning the 8 MiB runtime thread, building the
/// Clap command tree, or starting the multi-threaded Tokio runtime.
fn fast_version_output(args: &[std::ffi::OsString]) -> Option<String> {
    if args.len() != 2 {
        return None;
    }
    match args[1].to_str() {
        Some("--version" | "-V") => Some(format!("Reformed Agent {}\n", env!("CARGO_PKG_VERSION"))),
        Some("version") => Some(format!("{}\n", hermes_core::version::version_label())),
        _ => None,
    }
}

fn main() -> ExitCode {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let Some(version) = fast_version_output(&raw_args) {
        print!("{version}");
        return ExitCode::SUCCESS;
    }
    if let Some(help) = fast_help::output(&raw_args) {
        let _ = std::io::stdout().write_all(help.as_bytes());
        return ExitCode::SUCCESS;
    }
    // Capture the launcher's token before any command can load a profile.
    std::sync::LazyLock::force(&SUPERVISOR_LAUNCH_TOKEN);
    if main_thread_has_sufficient_stack() {
        return run_on_runtime(raw_args);
    }
    let runtime_thread = std::thread::Builder::new()
        .name("hermes-main".to_string())
        .stack_size(MAIN_RUNTIME_STACK_BYTES)
        .spawn(move || run_on_runtime(raw_args))
        .expect("failed to spawn the main runtime thread");
    join_main(runtime_thread)
}

/// A panic on the runtime thread ends the process as one on the main thread would.
fn join_main(runtime_thread: std::thread::JoinHandle<ExitCode>) -> ExitCode {
    match runtime_thread.join() {
        Ok(code) => code,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// Cap default Tokio worker threads so CLI commands do not spawn a full core
/// count of idle OS threads on wide hosts. Operators can still override this
/// with `TOKIO_WORKER_THREADS`.
const MAX_RUNTIME_WORKER_THREADS: usize = 4;

#[cfg(any(unix, test))]
fn stack_limit_sufficient(soft_limit: u64, required: u64, unlimited: u64) -> bool {
    soft_limit == unlimited || soft_limit >= required
}

#[cfg(unix)]
fn main_thread_has_sufficient_stack() -> bool {
    // SAFETY: an all-zero `libc::rlimit` is a valid value of this plain C struct.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
    // SAFETY: `RLIMIT_STACK` is a valid resource and `limit` is a live, writable `rlimit`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe { libc::getrlimit(libc::RLIMIT_STACK, &mut limit) } == 0;
    #[allow(clippy::unnecessary_cast)]
    let (soft_limit, unlimited) = (limit.rlim_cur as u64, libc::RLIM_INFINITY as u64);
    ok && stack_limit_sufficient(soft_limit, MAIN_RUNTIME_STACK_BYTES as u64, unlimited)
}

#[cfg(not(unix))]
fn main_thread_has_sufficient_stack() -> bool {
    false
}

fn runtime_worker_threads(available: usize, env_override: Option<&str>) -> usize {
    if let Some(workers) = env_override
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|&count| count >= 1)
    {
        return workers;
    }
    available.clamp(1, MAX_RUNTIME_WORKER_THREADS)
}

fn detected_runtime_worker_threads() -> usize {
    let available = std::thread::available_parallelism()
        .unwrap_or(std::num::NonZeroUsize::MIN)
        .get();
    let env_override = std::env::var("TOKIO_WORKER_THREADS").ok();
    runtime_worker_threads(available, env_override.as_deref())
}

fn command_uses_current_thread_runtime(command: &CliCommand) -> bool {
    matches!(
        command,
        CliCommand::Version
            | CliCommand::Status
            | CliCommand::Config(_)
            | CliCommand::Doctor(_)
            | CliCommand::Sessions(_)
            | CliCommand::Profile(_)
            | CliCommand::Skills(_)
            | CliCommand::Policy(_)
            | CliCommand::Audit(_)
            | CliCommand::Storage(_)
            | CliCommand::Completion(_)
            | CliCommand::Dump(_)
            | CliCommand::Bench(_)
            | CliCommand::Migrate(_)
            | CliCommand::ImportAgent(_)
            | CliCommand::ImportHermesSessions(_)
            | CliCommand::SessionEval(_)
            | CliCommand::RouteLearning(_)
            | CliCommand::RouteHealth(_)
            | CliCommand::RouteAutotune(_)
            | CliCommand::VerifyProvenance(_)
            | CliCommand::RotateProvenanceKey(_)
            | CliCommand::IncidentPack(_)
            | CliCommand::Insights(_)
            | CliCommand::Secrets(_)
            | CliCommand::Logs(_)
            | CliCommand::Backup(_)
            | CliCommand::Import(_)
            | CliCommand::Uninstall(_)
    ) || matches!(
        command,
        CliCommand::Gateway(args) if matches!(args.action.as_deref(), Some("migrate" | "ensure"))
    ) || matches!(
        command,
        CliCommand::Cron(args)
            if matches!(args.action.as_deref(), None | Some("list" | "status" | "history" | "inbox"))
    )
}

fn uses_current_thread_runtime(cli: &Cli) -> bool {
    let command = cli.effective_command();
    let runs_early = runs_before_oneshot(&command) || matches!(command, CliCommand::Storage(_));
    if cli.oneshot.is_some() && !runs_early {
        return false;
    }
    command_uses_current_thread_runtime(&command)
}

fn build_cli_runtime(use_current_thread: bool) -> tokio::runtime::Runtime {
    let mut builder = if use_current_thread {
        tokio::runtime::Builder::new_current_thread()
    } else {
        let mut multi = tokio::runtime::Builder::new_multi_thread();
        multi.worker_threads(detected_runtime_worker_threads());
        multi
    };
    builder
        .enable_all()
        .build()
        .expect("Failed building the Runtime")
}

fn run_cli_on_runtime(cli: Cli) -> ExitCode {
    let use_current_thread = uses_current_thread_runtime(&cli);
    // Select the home before Tokio starts workers that can read the environment.
    let startup = run_main_with_cli(cli);
    build_cli_runtime(use_current_thread).block_on(startup)
}

fn run_on_runtime(raw_args: Vec<std::ffi::OsString>) -> ExitCode {
    run_cli_on_runtime(Cli::parse_from(raw_args))
}

fn run_main_with_cli(mut cli: Cli) -> impl std::future::Future<Output = ExitCode> {
    let prepared = prepare_cli(&mut cli);
    async move {
        match prepared {
            Ok((command, early)) => {
                let code = run_prepared_cli(cli, command, early).await;
                hermes_cli::commands::leave_worktree();
                code
            }
            Err(exit) => exit,
        }
    }
}

async fn run_prepared_cli(
    cli: Cli,
    mut effective_command: CliCommand,
    runs_before_oneshot: bool,
) -> ExitCode {
    let mut preloaded_gateway_config = None;
    if !runs_before_oneshot {
        let startup = match init_cli_environment(&cli, &mut effective_command).await {
            Ok(startup) => startup,
            Err(code) => return code,
        };
        preloaded_gateway_config = startup.preloaded_gateway_config;
        if let Some(prompt) = cli.oneshot.as_deref() {
            return run_oneshot_mode(
                &cli,
                effective_command,
                prompt,
                startup.oneshot_auth_model_hint.as_deref(),
            )
            .await;
        }
    }
    let effective_command = resolve_chat_stdin_query(effective_command);
    dispatch_cli_command(cli, effective_command, preloaded_gateway_config).await
}

include!("entrypoint/prepare.rs");
include!("entrypoint/oneshot.rs");
include!("entrypoint/dispatch.rs");
include!("entrypoint/dispatch_extensions.rs");
include!("entrypoint/dispatch_ops.rs");

/// Initialize the tracing subscriber with env filter.
fn init_tracing(verbose: bool, interactive_tui: bool) {
    let default = if interactive_tui {
        if verbose {
            "info"
        } else {
            "error"
        }
    } else if verbose {
        "debug"
    } else {
        "warn"
    };
    if interactive_tui
        && std::env::var("HERMES_TUI_ALLOW_STDERR_LOGS")
            .ok()
            .as_deref()
            != Some("1")
    {
        std::env::set_var("RUST_LOG", default);
    }
    init_telemetry_from_env("hermes-cli", default);
}

#[cfg(test)]
mod fast_version_tests {
    use super::*;

    #[test]
    fn fast_version_output_matches_clap_and_version_label() {
        let clap_ver = Cli::command().render_version();
        for flag in ["--version", "-V"] {
            let args = [std::ffi::OsString::from("reformed"), flag.into()];
            assert_eq!(
                fast_version_output(&args).as_deref(),
                Some(clap_ver.as_str()),
                "fast path for {flag} must match Clap"
            );
        }
        let label = format!("{}\n", hermes_core::version::version_label());
        let sub = [
            std::ffi::OsString::from("reformed"),
            std::ffi::OsString::from("version"),
        ];
        assert_eq!(
            fast_version_output(&sub).as_deref(),
            Some(label.as_str()),
            "fast path for bare version must match version_label()"
        );
        for non_fast in [
            vec![std::ffi::OsString::from("reformed")],
            vec![std::ffi::OsString::from("reformed"), "--help".into()],
            vec![
                std::ffi::OsString::from("reformed"),
                "version".into(),
                "--help".into(),
            ],
            vec![
                std::ffi::OsString::from("reformed"),
                "chat".into(),
                "--version".into(),
            ],
        ] {
            assert!(
                fast_version_output(&non_fast).is_none(),
                "non-fast args should fall through to Clap: {non_fast:?}"
            );
        }
    }
}

#[cfg(test)]
#[path = "entrypoint_dispatch_tests.rs"]
mod entrypoint_dispatch_tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "entrypoint_coverage_gen.rs"]
mod coverage_gen_main_entrypoint;
