use super::handle_rtmp_client::handle_rtmp_client;
use crate::utils::config::RtmpConfig;
use anyhow::Context;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tracing::info;

pub struct RtmpServer;

impl RtmpServer {
    pub async fn start(port: u16) -> anyhow::Result<()> {
        Self::start_with_config(RtmpConfig::for_port(port)).await
    }

    pub async fn start_with_config(config: RtmpConfig) -> anyhow::Result<()> {
        let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
        info!("Starting RTMP Server on {}", addr);
        let listener = TcpListener::bind(addr)
            .await
            .with_context(|| format!("bind RTMP server on {addr}"))?;
        let config = Arc::new(config); //包装成 Arc,原子引用，并发安全
        loop {
            let (socket, _peer_addr) = listener.accept().await?;
            let session_config = Arc::clone(&config);
            tokio::spawn(async move { handle_rtmp_client(socket, session_config).await });
        }
    }
}
