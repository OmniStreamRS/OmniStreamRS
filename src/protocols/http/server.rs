use anyhow::{bail, Context};
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::protocols::{flv, fmp4, hls, ts, ws_flv, ws_ts};
use crate::utils::config::{
    FlvConfig, Fmp4Config, HlsConfig, TsConfig, VodConfig, WsFlvConfig, WsTsConfig,
};

#[derive(Debug, Clone, Default)]
struct HttpEndpointConfig {
    hls_config: Option<HlsConfig>,
    flv_config: Option<FlvConfig>,
    ws_flv_config: Option<WsFlvConfig>,
    ts_config: Option<TsConfig>,
    ws_ts_config: Option<WsTsConfig>,
    fmp4_config: Option<Fmp4Config>,
}

#[derive(Debug, Clone)]
struct HttpMediaState {
    endpoint: HttpEndpointConfig,
    vod_configs: Vec<VodConfig>,
}

pub struct HttpMediaServer;

impl HttpMediaServer {
    pub async fn start_with_config(
        hls_config: HlsConfig,
        flv_config: FlvConfig,
        ws_flv_config: WsFlvConfig,
        ts_config: TsConfig,
        ws_ts_config: WsTsConfig,
        fmp4_config: Fmp4Config,
        vod_configs: Vec<VodConfig>,
    ) -> anyhow::Result<()> {
        if hls_config.enable {
            hls::server::spawn_subscriber_cleanup(hls_config.subscriber_timeout_ms);
        }

        let endpoints = group_endpoints(
            hls_config,
            flv_config,
            ws_flv_config,
            ts_config,
            ws_ts_config,
            fmp4_config,
        );
        if endpoints.is_empty() {
            std::future::pending::<()>().await;
            return Ok(());
        }
        if endpoints.len() == 1 {
            let (port, endpoint) = endpoints.into_iter().next().expect("endpoint");
            return start_endpoint(port, endpoint, vod_configs).await;
        }

        let mut tasks = JoinSet::new();
        for (port, endpoint) in endpoints {
            let vod_configs = vod_configs.clone();
            tasks.spawn(async move { start_endpoint(port, endpoint, vod_configs).await });
        }
        if let Some(result) = tasks.join_next().await {
            match result {
                Ok(Ok(())) => bail!("HTTP media endpoint exited unexpectedly"),
                Ok(Err(error)) => return Err(error).context("HTTP media endpoint failed"),
                Err(error) => return Err(error).context("HTTP media endpoint task panicked"),
            }
        }
        Ok(())
    }
}

fn group_endpoints(
    hls_config: HlsConfig,
    flv_config: FlvConfig,
    ws_flv_config: WsFlvConfig,
    ts_config: TsConfig,
    ws_ts_config: WsTsConfig,
    fmp4_config: Fmp4Config,
) -> BTreeMap<u16, HttpEndpointConfig> {
    let mut endpoints = BTreeMap::<u16, HttpEndpointConfig>::new();
    if hls_config.enable {
        let port = hls_config.port;
        endpoints.entry(port).or_default().hls_config = Some(hls_config);
    }
    if flv_config.enable {
        let port = flv_config.port;
        endpoints.entry(port).or_default().flv_config = Some(flv_config);
    }
    if ws_flv_config.enable {
        let port = ws_flv_config.port;
        endpoints.entry(port).or_default().ws_flv_config = Some(ws_flv_config);
    }
    if ts_config.enable {
        let port = ts_config.port;
        endpoints.entry(port).or_default().ts_config = Some(ts_config);
    }
    if ws_ts_config.enable {
        let port = ws_ts_config.port;
        endpoints.entry(port).or_default().ws_ts_config = Some(ws_ts_config);
    }
    if fmp4_config.enable {
        let port = fmp4_config.port;
        endpoints.entry(port).or_default().fmp4_config = Some(fmp4_config);
    }
    endpoints
}

async fn start_endpoint(
    port: u16,
    endpoint: HttpEndpointConfig,
    vod_configs: Vec<VodConfig>,
) -> anyhow::Result<()> {
    let addr = SocketAddr::from(([0, 0, 0, 0], port));

    // 1. HLS
    tracing::info!(
        enabled = endpoint.hls_config.is_some(),
        prefix = %endpoint.hls_config.as_ref().map(|c| c.path_prefix.as_str()).unwrap_or("-"),
        "HLS endpoint configuration"
    );

    // 2. FLV
    tracing::info!(
        enabled = endpoint.flv_config.is_some(),
        prefix = %endpoint.flv_config.as_ref().map(|c| c.path_prefix.as_str()).unwrap_or("-"),
        "FLV endpoint configuration"
    );

    // 3. WebSocket FLV
    tracing::info!(
        enabled = endpoint.ws_flv_config.is_some(),
        prefix = %endpoint.ws_flv_config.as_ref().map(|c| c.path_prefix.as_str()).unwrap_or("-"),
        "WebSocket FLV endpoint configuration"
    );

    // 4. TS
    tracing::info!(
        enabled = endpoint.ts_config.is_some(),
        prefix = %endpoint.ts_config.as_ref().map(|c| c.path_prefix.as_str()).unwrap_or("-"),
        "MPEG‑TS endpoint configuration"
    );

    // 5. WebSocket TS
    tracing::info!(
        enabled = endpoint.ws_ts_config.is_some(),
        prefix = %endpoint.ws_ts_config.as_ref().map(|c| c.path_prefix.as_str()).unwrap_or("-"),
        "WebSocket TS endpoint configuration"
    );

    // 6. fMP4
    tracing::info!(
        enabled = endpoint.fmp4_config.is_some(),
        prefix = %endpoint.fmp4_config.as_ref().map(|c| c.path_prefix.as_str()).unwrap_or("-"),
        "fMP4 endpoint configuration"
    );

    // 最后再打印服务器地址（原本在末尾）
    tracing::info!("Starting HTTP media server on {}", addr);

    let ws_flv_routes = endpoint
        .ws_flv_config
        .as_ref()
        .map(|config| ws_routes(config.path_prefix.as_str()))
        .unwrap_or_default();
    let ws_ts_routes = endpoint
        .ws_ts_config
        .as_ref()
        .map(|config| ws_routes(config.path_prefix.as_str()))
        .unwrap_or_default();
    let mut app = Router::new()
        .route("/", get(handle_http_media_request))
        .fallback(get(handle_http_media_request));
    for route in ws_flv_routes {
        app = app.route(&route, get(handle_ws_flv_request));
    }
    for route in ws_ts_routes {
        app = app.route(&route, get(handle_ws_ts_request));
    }
    let state = Arc::new(HttpMediaState {
        endpoint,
        vod_configs,
    });
    let app = app.with_state(state);
    let listener = TcpListener::bind(addr).await?;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

async fn handle_http_media_request(
    State(state): State<Arc<HttpMediaState>>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path().trim_start_matches('/');
    match serve_http_media_path(&state, Some(peer_addr), path, uri.query(), &headers).await {
        Ok(response) => response,
        Err((status, message)) => (status, message).into_response(),
    }
}

async fn handle_ws_flv_request(
    State(state): State<Arc<HttpMediaState>>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    ws: WebSocketUpgrade,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path().trim_start_matches('/');
    let Some(ws_flv_config) = state
        .endpoint
        .ws_flv_config
        .as_ref()
        .filter(|config| ws_flv::server::path_matches_prefix(config, path))
    else {
        return (
            StatusCode::NOT_FOUND,
            "WebSocket-FLV service is disabled".to_string(),
        )
            .into_response();
    };
    match ws_flv::server::serve_ws_flv_path(
        ws_flv_config,
        &state.vod_configs,
        Some(peer_addr),
        path,
        uri.query(),
        ws,
    )
    .await
    {
        Ok(response) => response,
        Err((status, message)) => (status, message).into_response(),
    }
}

async fn handle_ws_ts_request(
    State(state): State<Arc<HttpMediaState>>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    ws: WebSocketUpgrade,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path().trim_start_matches('/');
    let Some(ws_ts_config) = state
        .endpoint
        .ws_ts_config
        .as_ref()
        .filter(|config| ws_ts::server::path_matches_prefix(config, path))
    else {
        return (
            StatusCode::NOT_FOUND,
            "WebSocket-TS service is disabled".to_string(),
        )
            .into_response();
    };
    match ws_ts::server::serve_ws_ts_path(
        ws_ts_config,
        &state.vod_configs,
        Some(peer_addr),
        path,
        uri.query(),
        ws,
    )
    .await
    {
        Ok(response) => response,
        Err((status, message)) => (status, message).into_response(),
    }
}

async fn serve_http_media_path(
    state: &HttpMediaState,
    peer_addr: Option<SocketAddr>,
    raw_path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    if let Some(flv_config) = state
        .endpoint
        .flv_config
        .as_ref()
        .filter(|config| flv::server::path_matches_prefix(config, raw_path))
    {
        return flv::server::serve_flv_path(
            flv_config,
            &state.vod_configs,
            peer_addr,
            raw_path,
            query,
            headers,
        )
        .await;
    }
    if let Some(hls_config) = state
        .endpoint
        .hls_config
        .as_ref()
        .filter(|config| hls::server::path_matches_prefix(config, raw_path))
    {
        return hls::server::serve_hls_path(
            hls_config,
            &state.vod_configs,
            peer_addr,
            raw_path,
            query,
        )
        .await;
    }
    if let Some(ts_config) = state
        .endpoint
        .ts_config
        .as_ref()
        .filter(|config| ts::server::path_matches_prefix(config, raw_path))
    {
        return ts::server::serve_ts_path(
            ts_config,
            &state.vod_configs,
            peer_addr,
            raw_path,
            query,
            headers,
        )
        .await;
    }
    if let Some(fmp4_config) = state
        .endpoint
        .fmp4_config
        .as_ref()
        .filter(|config| fmp4::server::path_matches_prefix(config, raw_path))
    {
        return fmp4::server::serve_fmp4_path(
            fmp4_config,
            &state.vod_configs,
            peer_addr,
            raw_path,
            query,
            headers,
        )
        .await;
    }
    Err((
        StatusCode::NOT_FOUND,
        "HTTP media path does not match enabled protocols".to_string(),
    ))
}

fn ws_routes(path_prefix: &str) -> Vec<String> {
    let prefix = path_prefix.trim_matches('/');
    if prefix.is_empty() {
        return vec!["/".to_string(), "/{*path}".to_string()];
    }
    vec![format!("/{prefix}"), format!("/{prefix}/{{*path}}")]
}

#[cfg(test)]
mod tests {
    use super::group_endpoints;
    use crate::utils::config::{
        FlvConfig, Fmp4Config, HlsConfig, TsConfig, WsFlvConfig, WsTsConfig,
    };

    #[test]
    fn groups_hls_and_flv_on_same_port() {
        let hls = HlsConfig {
            enable: true,
            port: 8082,
            ..HlsConfig::default()
        };
        let flv = FlvConfig {
            enable: true,
            port: 8082,
            ..FlvConfig::default()
        };

        let endpoints = group_endpoints(
            hls,
            flv,
            WsFlvConfig::default(),
            TsConfig::default(),
            WsTsConfig::default(),
            Fmp4Config::default(),
        );

        assert_eq!(endpoints.len(), 1);
        let endpoint = endpoints.get(&8082).expect("endpoint");
        assert!(endpoint.hls_config.is_some());
        assert!(endpoint.flv_config.is_some());
    }

    #[test]
    fn splits_hls_and_flv_on_different_ports() {
        let hls = HlsConfig {
            enable: true,
            port: 8082,
            ..HlsConfig::default()
        };
        let flv = FlvConfig {
            enable: true,
            port: 8083,
            ..FlvConfig::default()
        };

        let endpoints = group_endpoints(
            hls,
            flv,
            WsFlvConfig::default(),
            TsConfig::default(),
            WsTsConfig::default(),
            Fmp4Config::default(),
        );

        assert_eq!(endpoints.len(), 2);
        assert!(endpoints.get(&8082).expect("hls").hls_config.is_some());
        assert!(endpoints.get(&8083).expect("flv").flv_config.is_some());
    }

    #[test]
    fn groups_ws_flv_with_other_http_protocols() {
        let hls = HlsConfig {
            enable: true,
            port: 8082,
            ..HlsConfig::default()
        };
        let flv = FlvConfig::default();
        let ws_flv = WsFlvConfig {
            enable: true,
            port: 8082,
            ..WsFlvConfig::default()
        };

        let endpoints = group_endpoints(
            hls,
            flv,
            ws_flv,
            TsConfig::default(),
            WsTsConfig::default(),
            Fmp4Config::default(),
        );

        assert_eq!(endpoints.len(), 1);
        let endpoint = endpoints.get(&8082).expect("endpoint");
        assert!(endpoint.hls_config.is_some());
        assert!(endpoint.ws_flv_config.is_some());
    }

    #[test]
    fn groups_ts_with_other_http_protocols() {
        let hls = HlsConfig {
            enable: true,
            port: 8082,
            ..HlsConfig::default()
        };
        let ts = TsConfig {
            enable: true,
            port: 8082,
            ..TsConfig::default()
        };

        let endpoints = group_endpoints(
            hls,
            FlvConfig::default(),
            WsFlvConfig::default(),
            ts,
            WsTsConfig::default(),
            Fmp4Config::default(),
        );

        assert_eq!(endpoints.len(), 1);
        let endpoint = endpoints.get(&8082).expect("endpoint");
        assert!(endpoint.hls_config.is_some());
        assert!(endpoint.ts_config.is_some());
    }

    #[test]
    fn groups_ws_ts_with_other_http_protocols() {
        let hls = HlsConfig {
            enable: true,
            port: 8082,
            ..HlsConfig::default()
        };
        let ws_ts = WsTsConfig {
            enable: true,
            port: 8082,
            ..WsTsConfig::default()
        };

        let endpoints = group_endpoints(
            hls,
            FlvConfig::default(),
            WsFlvConfig::default(),
            TsConfig::default(),
            ws_ts,
            Fmp4Config::default(),
        );

        assert_eq!(endpoints.len(), 1);
        let endpoint = endpoints.get(&8082).expect("endpoint");
        assert!(endpoint.hls_config.is_some());
        assert!(endpoint.ws_ts_config.is_some());
    }

    #[test]
    fn groups_fmp4_with_other_http_protocols() {
        let hls = HlsConfig {
            enable: true,
            port: 8082,
            ..HlsConfig::default()
        };
        let fmp4 = Fmp4Config {
            enable: true,
            port: 8082,
            ..Fmp4Config::default()
        };

        let endpoints = group_endpoints(
            hls,
            FlvConfig::default(),
            WsFlvConfig::default(),
            TsConfig::default(),
            WsTsConfig::default(),
            fmp4,
        );

        assert_eq!(endpoints.len(), 1);
        let endpoint = endpoints.get(&8082).expect("endpoint");
        assert!(endpoint.hls_config.is_some());
        assert!(endpoint.fmp4_config.is_some());
    }
}
