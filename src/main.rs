pub mod api;
pub mod core;
pub mod media;
pub mod protocols;
mod utils;
pub mod webhook;

use crate::utils::config::AppConfig;
use crate::utils::logger::init_logger;
use anyhow::{bail, Context};
use clap::Parser;
use tokio::task::JoinError;
use tracing::info;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = utils::cli::Cli::parse();
    let config = AppConfig::load(cli.config).expect("OmniStreamRS must has config!");
    init_logger(&config.log).expect("OmniStreamRS init logger failure!");
    if config.webhook.enable {
        webhook::bus::EventBus::start(config.webhook.clone());
    }

    let protocol_config = config.clone();
    let mut protocol_task = tokio::spawn(async move { protocols::start(&protocol_config).await });

    if config.api.enabled {
        let mut api_task = tokio::spawn(async move { api::server::start_api_server(config).await });
        tokio::select! {
            signal = tokio::signal::ctrl_c() => {
                signal?;
                info!("\nShutting down safely");
                protocol_task.abort();
                api_task.abort();
            }
            result = &mut protocol_task => {
                handle_service_exit("protocol", result)?;
            }
            result = &mut api_task => {
                handle_service_exit("api", result)?;
            }
        }
    } else {
        tokio::select! {
            signal = tokio::signal::ctrl_c() => {
                signal?;
                info!("\nShutting down safely");
                protocol_task.abort();
            }
            result = &mut protocol_task => {
                handle_service_exit("protocol", result)?;
            }
        }
    }
    Ok(())
}

fn handle_service_exit(
    service: &str,
    result: Result<anyhow::Result<()>, JoinError>,
) -> anyhow::Result<()> {
    match result {
        Ok(Ok(())) => bail!("{service} service exited unexpectedly"),
        Ok(Err(error)) => Err(error).with_context(|| format!("{service} service failed")),
        Err(error) if error.is_cancelled() => Ok(()),
        Err(error) => Err(error).with_context(|| format!("{service} service task panicked")),
    }
}
