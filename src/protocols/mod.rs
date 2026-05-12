pub mod flv;
pub mod fmp4;
pub mod hls;
pub mod http;
pub mod rtmp;
pub mod rtsp;
pub mod ts;
pub mod utils;
pub mod vod;
pub mod ws_flv;
pub mod ws_ts;

use crate::utils::config::{AppConfig, VodConfig};
use anyhow::{bail, Context};
use tokio::task::JoinSet;

pub async fn start(config: &AppConfig) -> anyhow::Result<()> {
    let mut tasks = JoinSet::new();
    start_vod_workers(config);

    if config.protocols.rtmp.enable {
        let config = config.protocols.rtmp.clone();
        tasks.spawn(async move {
            rtmp::server::RtmpServer::start_with_config(config)
                .await
                .context("RTMP server stopped")
        });
    }

    if config.protocols.rtsp.enable {
        let config = config.protocols.rtsp.clone();
        tasks.spawn(async move {
            rtsp::server::RtspServer::start_with_config(config)
                .await
                .context("RTSP server stopped")
        });
    }

    if config.protocols.hls.enable
        || config.protocols.flv.enable
        || config.protocols.ws_flv.enable
        || config.protocols.ts.enable
        || config.protocols.ws_ts.enable
        || config.protocols.fmp4.enable
    {
        let hls_config = config.protocols.hls.clone();
        let flv_config = config.protocols.flv.clone();
        let ws_flv_config = config.protocols.ws_flv.clone();
        let ts_config = config.protocols.ts.clone();
        let ws_ts_config = config.protocols.ws_ts.clone();
        let fmp4_config = config.protocols.fmp4.clone();
        let vod_configs = vod_configs(&config.protocols.rtmp.vod, &config.protocols.rtsp.vod);
        tasks.spawn(async move {
            http::server::HttpMediaServer::start_with_config(
                hls_config,
                flv_config,
                ws_flv_config,
                ts_config,
                ws_ts_config,
                fmp4_config,
                vod_configs,
            )
            .await
            .context("HTTP media server stopped")
        });
    }

    if tasks.is_empty() {
        std::future::pending::<()>().await;
    }

    if let Some(result) = tasks.join_next().await {
        match result {
            Ok(Ok(())) => bail!("protocol service exited unexpectedly"),
            Ok(Err(error)) => return Err(error).context("protocol service failed"),
            Err(error) => return Err(error).context("protocol service task panicked"),
        }
    }

    Ok(())
}

fn vod_configs(rtmp_vod: &VodConfig, rtsp_vod: &VodConfig) -> Vec<VodConfig> {
    let mut result = Vec::new();
    if rtmp_vod.enable {
        result.push(rtmp_vod.clone());
    }
    if rtsp_vod.enable
        && !result
            .iter()
            .any(|vod| vod.record_dir == rtsp_vod.record_dir && vod.app == rtsp_vod.app)
    {
        result.push(rtsp_vod.clone());
    }
    result
}

fn start_vod_workers(config: &AppConfig) {
    for vod_config in vod_configs(&config.protocols.rtmp.vod, &config.protocols.rtsp.vod) {
        vod::vod::warm_vod_asset_index(vod_config.clone());
        vod::vod::start_vod_packaging_worker(vod_config);
    }
}
