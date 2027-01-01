// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[path = "status_debug_profile/debug_cmd.rs"]
mod debug_cmd;
#[path = "debug_redaction.rs"]
mod debug_redaction;
#[path = "profile_export.rs"]
mod profile_export;
#[path = "status_debug_profile/profile_ops.rs"]
mod profile_ops;
#[path = "status_debug_profile/platform/mod.rs"]
mod profile_platform;
#[path = "status_debug_profile/profile_store.rs"]
mod profile_store;
#[path = "status_debug_profile/status_logs.rs"]
mod status_logs;

use debug_cmd::*;
use profile_platform::*;
#[cfg(test)]
use profile_store::*;
use status_logs::*;

async fn run_profile(cli: Cli, mut args: ProfileArgs) -> Result<(), AgentError> {
    let (ctx, mut aliases) = profile_ops::ProfileCtx::open(&cli)?;
    let action = args.action.take();
    let act = action.as_deref().unwrap_or("show");
    match act {
        "show" => ctx.show(&cli, &aliases, args.name).await,
        "list" => {
            ctx.list(&aliases).await;
            Ok(())
        }
        "create" => ctx.create(args).await,
        "use" | "switch" => ctx.use_profile(args.name).await,
        "delete" => {
            ctx.delete(&mut aliases, args.name.as_deref(), args.yes)
                .await
        }
        "alias" | "rename" | "export" | "import" => ctx.dispatch_more(&aliases, act, args).await,
        other => {
            println!(
                "Unknown profile action: '{other}'. Use list|show|create|use|delete|alias|rename|export|import."
            );
            Ok(())
        }
    }
}

#[cfg(test)]
#[cfg(any(coverage, feature = "coverage-gen"))]
#[path = "status_debug_profile_coverage_gen.rs"]
mod coverage_gen_main_status_debug_profile;
