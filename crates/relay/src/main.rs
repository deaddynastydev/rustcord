// Public fns returning Result document their errors in prose on each item.
#![allow(clippy::missing_errors_doc)]
#![forbid(unsafe_code)]

//! `rustcord-relay` binary: loads `relay.toml`, runs the relay, and shuts
//! down gracefully on `Ctrl-C`.

use std::path::Path;
use tokio::sync::watch;

use rustcord_relay::{RelayConfig, RelayError, RelayServer};
use tracing::info;
use tracing_subscriber::EnvFilter;

fn main() -> Result<(), RelayError> {
    let config_path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "relay.toml".to_owned());
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(Path::new(&config_path)))
}

async fn run(config_path: &Path) -> Result<(), RelayError> {
    let config = RelayConfig::load(config_path)?;
    let server = RelayServer::bind(config).await?;
    info!(
        node = %server.node_id(),
        addr = %server.local_addr(),
        "rustcord relay started (config: {})",
        config_path.display()
    );
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let task = tokio::task::spawn(server.run_with_shutdown(shutdown_rx));
    tokio::signal::ctrl_c().await?;
    info!("shutdown requested");
    let _ = shutdown_tx.send(true);
    task.await
        .map_err(|err| RelayError::Join(err.to_string()))??;
    info!("relay stopped");
    Ok(())
}
