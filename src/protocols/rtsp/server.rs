use anyhow::Context;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tracing::{error, info};

use super::session::handle_rtsp_client;
use crate::utils::config::RtspConfig;

pub struct RtspServer;

impl RtspServer {
    pub async fn start(port: u16) -> anyhow::Result<()> {
        Self::start_with_config(RtspConfig::for_port(port)).await
    }

    pub async fn start_with_config(config: RtspConfig) -> anyhow::Result<()> {
        let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
        info!("Starting RTSP Server on {}", addr);
        let listener = TcpListener::bind(addr)
            .await
            .with_context(|| format!("bind RTSP server on {addr}"))?;
        let config = Arc::new(config);
        loop {
            let (socket, peer_addr) = listener.accept().await?;
            let session_config = Arc::clone(&config);
            tokio::spawn(async move {
                if let Err(error) = handle_rtsp_client(socket, session_config).await {
                    error!(%error, %peer_addr, "RTSP session failed");
                }
            });
        }
    }
}
