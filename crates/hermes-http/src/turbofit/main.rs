// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Optional local inference for Reformed Agent. No runtime, model or profile is installed.

mod controller;
mod hardware;
mod ollama;
mod policy;
mod router;
mod service;
mod setup;
#[cfg(test)]
mod tests;

use controller::Controller;
use hardware::{Probe, System};
use policy::Config;
use router::Router;
use service::App;
use std::io;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const USAGE: &str =
    "usage: reformed-turbofit <setup|auto> <router-port> or <check|probe|plan|serve> <config.json>";

async fn config(path: &Path) -> io::Result<Config> {
    const LIMIT: u64 = 256 * 1024;
    if !tokio::fs::metadata(path).await?.is_file() {
        return Err(io::Error::other("expected a configuration file"));
    }
    let file = tokio::fs::File::open(path).await?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("configuration exceeds 256 KiB"));
    }
    Config::parse(&bytes).map_err(io::Error::other)
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let [command, argument] = args.as_slice() else {
        return Err(io::Error::other(USAGE));
    };
    let command = command.to_str().ok_or_else(|| io::Error::other(USAGE))?;
    let config = Arc::new(settings(command, argument).await?);
    let probe = Arc::new(System {
        cards: config.gpu_count(),
    });
    if matches!(command, "serve" | "auto") {
        let router = Router::configured(&config).map_err(io::Error::other)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, config.listen_port)).await?;
        let app = App::new(Controller::new(config, router, probe));
        serve(listener, app, shutdown()).await
    } else {
        let value = inspect(command, &config, &*probe).await?;
        serde_json::to_writer_pretty(std::io::stdout().lock(), &value)?;
        Ok(())
    }
}

async fn settings(command: &str, argument: &std::ffi::OsStr) -> io::Result<Config> {
    match command {
        "auto" | "setup" => {
            let port = argument
                .to_str()
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|p| *p != 0 && *p != 8091)
                .ok_or_else(|| io::Error::other(USAGE))?;
            let router = Router::new(port).map_err(io::Error::other)?;
            let catalogue = router.catalogue().await.map_err(io::Error::other)?;
            let (config, skipped) = setup::discover(port, &catalogue).map_err(io::Error::other)?;
            eprintln!(
                "Imported {} model groups. Skipped {skipped} entries.",
                config.models.len()
            );
            Ok(config)
        }
        "check" | "probe" | "plan" | "serve" => config(Path::new(argument)).await,
        _ => Err(io::Error::other(USAGE)),
    }
}

async fn inspect(
    command: &str,
    config: &Config,
    probe: &dyn Probe,
) -> io::Result<serde_json::Value> {
    if command == "setup" {
        return Ok(serde_json::to_value(config)?);
    }
    if command == "check" {
        return Ok(serde_json::json!({"models": config.models.len()}));
    }
    let free = probe
        .sample()
        .await
        .ok_or_else(|| io::Error::other("memory unavailable"))?;
    if command == "probe" {
        return Ok(serde_json::json!({"available_mib": free}));
    }
    let router = Router::configured(config).map_err(io::Error::other)?;
    let catalogue = router.catalogue().await.map_err(io::Error::other)?;
    if catalogue.occupied_by_other(None) {
        return Err(io::Error::other("planning needs an idle, dedicated router"));
    }
    Ok(setup::recommendation(config, &free, &catalogue))
}

async fn watch_memory(app: App, mut stopped: oneshot::Receiver<io::Result<()>>) -> io::Result<()> {
    let mut interval = tokio::time::interval(Duration::from_secs(5));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            reason = &mut stopped => break reason.map_err(io::Error::other)?,
            _ = interval.tick() => {
                if let Err(reason) = app.monitor().await {
                    tracing::warn!(reason, "local inference idle");
                }
            }
        }
    }
}

async fn serve(
    listener: TcpListener,
    app: App,
    shutdown: impl std::future::Future<Output = io::Result<()>> + Send + 'static,
) -> io::Result<()> {
    let (stop, stopped) = oneshot::channel();
    let background = tokio::spawn(watch_memory(app.clone(), stopped));
    let result = axum::serve(listener, app.clone().routes())
        .with_graceful_shutdown(async move {
            let _ = stop.send(shutdown.await);
        })
        .await;
    let reason = background.await;
    app.drain().await.map_err(io::Error::other)?;
    result?;
    reason.map_err(io::Error::other)?
}

async fn shutdown() -> io::Result<()> {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = term.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}
