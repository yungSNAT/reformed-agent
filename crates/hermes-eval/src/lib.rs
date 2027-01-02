// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! # hermes-eval
//!
//! Agent evaluation harness for Hermes Agent. Provides a benchmark-agnostic
//! framework for running agent rollouts against task datasets, verifying
//! outputs, and aggregating results.
//!
//! ## Architecture
//!
//! The eval harness separates three concerns:
//!
//! 1. **BenchmarkAdapter**: Per-benchmark logic (dataset loading, task setup,
//!    verification). Implementations for Terminal-Bench 2.0, SWE-bench, etc.
//!    live behind this trait.
//! 2. **Runner**: Executes an adapter's tasks in parallel with
//!    concurrency control, collects per-task results, and produces a
//!    reproducible run record.
//! 3. **Reporter**: Serializes results to JSON (see [`reporter::JsonReporter`]);
//!    Parquet / baseline diff can layer on top.
//!
//! ## Wiring a real agent
//!
//! - **Smoke / CI**: [`tblite::SmokeRollout`](crate::tblite::SmokeRollout).
//! - **Real agent** (feature `agent-loop`): [`AgentLoopRollout`](crate::AgentLoopRollout) wraps
//!   [`hermes_agent::AgentLoop`]; build the loop like `hermes-cli`, then `Arc` + [`Runner::run`](runner::Runner::run).
//!
//! ## Adapters
//!
//! - [`tblite`] — deterministic [`SmokeRollout`](crate::tblite::SmokeRollout) for CI wiring.
//! - [`configured`] — TOML/JSON datasets with phrase or repository test grading.
//!
//! ## Planned (larger scope)
//!
//! - `terminal_bench_2` — NousResearch/terminal-bench-2, Docker-per-task
//! - `swe_bench_verified` — SWE-bench Verified (v1.1)
//! - `web_research` — Web research benchmark (v1.1)
//!
//! All adapters share the same `Runner` + `Reporter` infrastructure.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unimplemented,
        clippy::todo,
        clippy::unreachable
    )
)]

pub mod adapter;
#[cfg(feature = "agent-loop")]
pub mod agent_rollout;
pub mod configured;
pub mod error;
pub mod reporter;
pub mod repository_tasks;
pub mod result;
pub mod runner;
pub mod tblite;
pub mod verifier;

pub use adapter::{BenchmarkAdapter, BenchmarkMetadata, TaskSpec};
#[cfg(feature = "agent-loop")]
pub use agent_rollout::AgentLoopRollout;
pub use configured::{ConfiguredBenchmarkAdapter, ConfiguredTask, ConfiguredVerifier};
pub use error::{EvalError, EvalResult};
pub use reporter::{JsonReporter, Reporter};
pub use repository_tasks::RepositoryVerifier;
pub use result::{AggregateMetrics, RunRecord, TaskResult, TaskStatus};
pub use runner::{Runner, RunnerConfig, TaskRollout};
pub use tblite::SmokeRollout;
pub use verifier::{VerificationOutcome, Verifier};
