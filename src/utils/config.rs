use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

impl AppConfig {
    pub fn load(config: PathBuf) -> anyhow::Result<Self> {
        let raw = std::fs::read_to_string(config)?;
        Ok(toml::from_str(&raw)?)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AppConfig {
    pub api: ApiConfig,
    pub log: LogConfig,
    pub protocols: ProtocolsConfig,
    #[serde(default)]
    pub webhook: WebHookConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiConfig {
    pub enabled: bool,
    pub secret: String,
    pub screenshot_path: String,
    pub default_screenshot: String,
}

/// 文件滚动策略
#[derive(Debug, Deserialize, Default, Clone)]
#[serde(rename_all = "lowercase")]
pub enum RollingStrategy {
    #[default]
    Never,
    Minutely,
    Hourly,
    Daily,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LogConfig {
    pub level: String,
    pub console: ConsoleConfig,
    pub file: FileConfig,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ConsoleConfig {
    pub enabled: bool,
}

#[derive(Debug, Deserialize, Clone)]
pub struct FileConfig {
    pub enabled: bool,
    pub directory: String,
    #[serde(default)]
    pub rolling: RollingStrategy,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WebHookConfig {
    pub enable: bool,
    pub max_retry: u8,
    pub timeout_ms: u64,
    #[serde(default = "default_webhook_workers")]
    pub workers: usize,
    pub secret: String,
    pub server_id: String,
    pub endpoints: Vec<WebHookEndpoint>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum VodPackagingBackend {
    Local,
    #[default]
    FilesystemLease,
    RedisQueue,
    DbQueue,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WebHookEndpoint {
    pub url: String,
    pub headers: HashMap<String, String>,
}

impl Default for WebHookConfig {
    fn default() -> Self {
        Self {
            enable: false,
            max_retry: 0,
            timeout_ms: 5000,
            workers: default_webhook_workers(),
            secret: String::new(),
            server_id: default_vod_package_node_id(),
            endpoints: Vec::new(),
        }
    }
}

fn default_webhook_workers() -> usize {
    2
}

#[derive(Debug, Clone, Deserialize)]
pub struct VodConfig {
    pub enable: bool,
    pub app: String,
    pub record_dir: String,
    pub auto_fallback: bool,
    pub allow_seek: bool,
    pub allow_pause: bool,
    pub supported_extensions: Vec<String>,
    pub index_cache_ttl_ms: u64,
    pub warm_index_on_start: bool,
    pub auto_package: bool,
    pub package_poll_interval_ms: u64,
    pub package_concurrency: usize,
    pub package_max_retries: u32,
    pub package_retry_backoff_ms: u64,
    pub package_retry_backoff_max_ms: u64,
    pub package_backend: VodPackagingBackend,
    pub package_node_id: String,
    pub package_lease_ttl_ms: u64,
}

impl Default for VodConfig {
    fn default() -> Self {
        Self {
            enable: false,
            app: "record".to_string(),
            record_dir: "record".to_string(),
            auto_fallback: true,
            allow_seek: true,
            allow_pause: true,
            supported_extensions: vec![
                "flv".to_string(),
                "mp4".to_string(),
                "mov".to_string(),
                "mkv".to_string(),
                "webm".to_string(),
                "m4v".to_string(),
            ],
            index_cache_ttl_ms: 5_000,
            warm_index_on_start: true,
            auto_package: true,
            package_poll_interval_ms: 2000,
            package_concurrency: 2,
            package_max_retries: 6,
            package_retry_backoff_ms: 5000,
            package_retry_backoff_max_ms: 300000,
            package_backend: VodPackagingBackend::default(),
            package_node_id: default_vod_package_node_id(),
            package_lease_ttl_ms: 600000,
        }
    }
}
fn default_vod_package_node_id() -> String {
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "node".to_string());
    format!("{host}-{}", std::process::id())
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProtocolsConfig {
    pub rtmp: RtmpConfig,
    pub rtsp: RtspConfig,
    #[serde(default)]
    pub hls: HlsConfig,
    #[serde(default)]
    pub flv: FlvConfig,
    #[serde(default)]
    pub ws_flv: WsFlvConfig,
    #[serde(default)]
    pub ts: TsConfig,
    #[serde(default)]
    pub ws_ts: WsTsConfig,
    #[serde(default)]
    pub fmp4: Fmp4Config,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RtmpConfig {
    pub enable: bool,
    pub port: u16,
    #[serde(default)]
    pub vod: VodConfig,
}

impl RtmpConfig {
    pub fn for_port(port: u16) -> Self {
        Self {
            enable: true,
            port,
            vod: VodConfig {
                enable: true,
                ..VodConfig::default()
            },
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RtspConfig {
    pub enable: bool,
    pub port: u16,
    #[serde(default)]
    pub vod: VodConfig,
}

impl RtspConfig {
    pub fn for_port(port: u16) -> Self {
        Self {
            enable: true,
            port,
            vod: VodConfig {
                enable: true,
                ..VodConfig::default()
            },
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct HlsConfig {
    pub enable: bool,
    pub port: u16,
    #[serde(default = "default_hls_path_prefix")]
    pub path_prefix: String,
    #[serde(default = "default_hls_segment_duration_ms")]
    pub segment_duration_ms: u64,
    #[serde(default = "default_hls_playlist_window")]
    pub playlist_window: usize,
    #[serde(default = "default_hls_segment_cache_ttl_ms")]
    pub segment_cache_ttl_ms: u64,
    #[serde(default = "default_hls_subscriber_timeout_ms")]
    pub subscriber_timeout_ms: u64,
    #[serde(default)]
    pub low_latency: bool,
}

impl Default for HlsConfig {
    fn default() -> Self {
        Self {
            enable: false,
            port: 8082,
            path_prefix: default_hls_path_prefix(),
            segment_duration_ms: default_hls_segment_duration_ms(),
            playlist_window: default_hls_playlist_window(),
            segment_cache_ttl_ms: default_hls_segment_cache_ttl_ms(),
            subscriber_timeout_ms: default_hls_subscriber_timeout_ms(),
            low_latency: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct FlvConfig {
    pub enable: bool,
    pub port: u16,
    #[serde(default = "default_flv_path_prefix")]
    pub path_prefix: String,
    #[serde(default = "default_hls_subscriber_timeout_ms")]
    pub subscriber_timeout_ms: u64,
}

impl Default for FlvConfig {
    fn default() -> Self {
        Self {
            enable: false,
            port: 8083,
            path_prefix: default_flv_path_prefix(),
            subscriber_timeout_ms: default_hls_subscriber_timeout_ms(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct WsFlvConfig {
    pub enable: bool,
    pub port: u16,
    #[serde(default = "default_ws_flv_path_prefix")]
    pub path_prefix: String,
    #[serde(default = "default_hls_subscriber_timeout_ms")]
    pub subscriber_timeout_ms: u64,
    #[serde(default = "default_ws_flv_ping_interval_ms")]
    pub ping_interval_ms: u64,
}

impl Default for WsFlvConfig {
    fn default() -> Self {
        Self {
            enable: false,
            port: 8082,
            path_prefix: default_ws_flv_path_prefix(),
            subscriber_timeout_ms: default_hls_subscriber_timeout_ms(),
            ping_interval_ms: default_ws_flv_ping_interval_ms(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct TsConfig {
    pub enable: bool,
    pub port: u16,
    #[serde(default = "default_ts_path_prefix")]
    pub path_prefix: String,
    #[serde(default = "default_hls_subscriber_timeout_ms")]
    pub subscriber_timeout_ms: u64,
}

impl Default for TsConfig {
    fn default() -> Self {
        Self {
            enable: false,
            port: 8082,
            path_prefix: default_ts_path_prefix(),
            subscriber_timeout_ms: default_hls_subscriber_timeout_ms(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct WsTsConfig {
    pub enable: bool,
    pub port: u16,
    #[serde(default = "default_ws_ts_path_prefix")]
    pub path_prefix: String,
    #[serde(default = "default_hls_subscriber_timeout_ms")]
    pub subscriber_timeout_ms: u64,
    #[serde(default = "default_ws_flv_ping_interval_ms")]
    pub ping_interval_ms: u64,
}

impl Default for WsTsConfig {
    fn default() -> Self {
        Self {
            enable: false,
            port: 8082,
            path_prefix: default_ws_ts_path_prefix(),
            subscriber_timeout_ms: default_hls_subscriber_timeout_ms(),
            ping_interval_ms: default_ws_flv_ping_interval_ms(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Fmp4Config {
    pub enable: bool,
    pub port: u16,
    #[serde(default = "default_fmp4_path_prefix")]
    pub path_prefix: String,
    #[serde(default = "default_hls_subscriber_timeout_ms")]
    pub subscriber_timeout_ms: u64,
}

impl Default for Fmp4Config {
    fn default() -> Self {
        Self {
            enable: false,
            port: 8082,
            path_prefix: default_fmp4_path_prefix(),
            subscriber_timeout_ms: default_hls_subscriber_timeout_ms(),
        }
    }
}

fn default_hls_path_prefix() -> String {
    "/hls".to_string()
}

fn default_flv_path_prefix() -> String {
    "/flv".to_string()
}

fn default_ws_flv_path_prefix() -> String {
    "/ws-flv".to_string()
}

fn default_ts_path_prefix() -> String {
    "/ts".to_string()
}

fn default_ws_ts_path_prefix() -> String {
    "/ws-ts".to_string()
}

fn default_fmp4_path_prefix() -> String {
    "/fmp4".to_string()
}

fn default_ws_flv_ping_interval_ms() -> u64 {
    10_000
}

fn default_hls_segment_duration_ms() -> u64 {
    1_000
}

fn default_hls_playlist_window() -> usize {
    5
}

fn default_hls_segment_cache_ttl_ms() -> u64 {
    30_000
}

fn default_hls_subscriber_timeout_ms() -> u64 {
    15_000
}
