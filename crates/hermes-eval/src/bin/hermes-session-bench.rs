// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Synthetic session-scaling benchmark runner.
//!
//! Example:
//!   cargo run -p hermes-eval --bin hermes-session-bench -- --sessions 1,100,500 --trials 5 --json

use std::process::ExitCode;

use hermes_eval::EvalError;

#[cfg(feature = "agent-loop")]
mod bench {
    use std::path::PathBuf;

    use clap::Parser;
    use hermes_eval::{
        format_table, parse_session_counts, run_session_bench, EvalError, SessionBenchConfig,
        SessionBenchReport,
    };

    #[derive(Debug, Parser)]
    #[command(name = "hermes-session-bench")]
    #[command(
        about = "Measure synthetic session listing, search and transcript load across scales"
    )]
    pub struct Args {
        /// Comma-separated session counts to seed and measure.
        #[arg(long, default_value = "1,100,500")]
        sessions: String,
        /// Timed repetitions of each surface per scale.
        #[arg(long, default_value_t = 5)]
        trials: usize,
        /// Messages written to every synthetic session.
        #[arg(long = "messages-per-session", default_value_t = 6)]
        messages_per_session: usize,
        /// Print the report as JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Also write the rendered report to this path.
        #[arg(long)]
        output: Option<PathBuf>,
    }

    pub async fn run() -> Result<(), EvalError> {
        let args = Args::parse();
        let config = SessionBenchConfig {
            session_counts: parse_session_counts(&args.sessions)?,
            trials: args.trials,
            messages_per_session: args.messages_per_session,
        };
        let report = run_session_bench(&config).await?;
        let mut text = render(&report, args.json)?;
        if !text.ends_with('\n') {
            text.push('\n');
        }
        if let Some(path) = &args.output {
            std::fs::write(path, &text)?;
        }
        print!("{text}");
        Ok(())
    }

    fn render(report: &SessionBenchReport, json: bool) -> Result<String, EvalError> {
        if json {
            Ok(serde_json::to_string_pretty(report)?)
        } else {
            Ok(format_table(report))
        }
    }
}

/// Clear session-search summary credentials before any Tokio worker thread exists.
fn clear_summary_keys() {
    #[cfg(feature = "agent-loop")]
    for name in hermes_eval::SUMMARY_KEY_VARS {
        std::env::remove_var(name);
    }
}

fn main() -> ExitCode {
    clear_summary_keys();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("hermes-session-bench error: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hermes-session-bench error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), EvalError> {
    #[cfg(feature = "agent-loop")]
    {
        bench::run().await
    }
    #[cfg(not(feature = "agent-loop"))]
    {
        Err(EvalError::Other(
            "hermes-session-bench requires the `agent-loop` feature".to_string(),
        ))
    }
}
