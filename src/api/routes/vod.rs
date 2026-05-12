use axum::{
    extract::{Query, State},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};

use crate::api::response::ApiResponse;
use crate::protocols::vod::vod::{
    load_vod_asset_index, refresh_vod_asset_index, request_vod_package_retry,
    VodAssetIndexSnapshot, VodAssetRecord, VodDeliveryMode, VodOutputKind, VodPackageTask,
    VodPackagingStatus, VodPlaybackPlan, VodStaticArtifact,
};
use crate::utils::config::{VodConfig, VodPackagingBackend};

#[derive(Debug, Clone)]
pub struct VodApiConfig {
    pub rtmp: VodConfig,
    pub rtsp: VodConfig,
}

#[derive(Debug, Clone)]
pub(crate) struct VodApiState {
    rtmp: VodConfig,
    rtsp: VodConfig,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum VodApiProtocol {
    Rtmp,
    Rtsp,
}

#[derive(Debug, Clone, Deserialize, IntoParams, ToSchema)]
pub struct VodAssetListParams {
    #[param(example = "rtmp")]
    pub protocol: Option<VodApiProtocol>,
    #[param(example = false)]
    pub refresh: Option<bool>,
    #[param(example = 1)]
    pub page: Option<u64>,
    #[param(example = 20)]
    pub page_size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, IntoParams, ToSchema)]
pub struct VodPackageTaskParams {
    #[param(example = "rtmp")]
    pub protocol: Option<VodApiProtocol>,
    #[param(example = true)]
    pub refresh: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct VodPackageRetryRequest {
    #[schema(example = "rtmp")]
    pub protocol: Option<VodApiProtocol>,
    #[schema(example = "record__test")]
    pub asset_id: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct VodAssetListData {
    pub protocol: VodApiProtocol,
    pub cache_key: String,
    pub refreshed_at_ms: u64,
    pub asset_count: usize,
    pub pending_package_count: usize,
    pub list: Vec<VodAssetInfo>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
    pub total_pages: u64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct VodPackageTaskListData {
    pub protocol: VodApiProtocol,
    pub cache_key: String,
    pub refreshed_at_ms: u64,
    pub total: u64,
    pub list: Vec<VodPackageTaskInfo>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct VodAssetInfo {
    pub asset_id: String,
    pub stream_id: String,
    pub stream_name: String,
    pub relative_path: String,
    pub source_path: String,
    pub extension: String,
    pub size_bytes: u64,
    pub duration_ms: Option<u32>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    pub video_bitrate: Option<u32>,
    pub audio_bitrate: Option<u32>,
    pub packaging_status: String,
    pub playback: VodPlaybackInfo,
    pub static_artifacts: Vec<VodStaticArtifactInfo>,
    pub package_task: VodPackageTaskInfo,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct VodPlaybackInfo {
    pub hls_url: String,
    pub flv_url: String,
    pub ts_url: String,
    pub fmp4_url: String,
    pub hls_mode: String,
    pub flv_mode: String,
    pub ts_mode: String,
    pub fmp4_mode: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct VodStaticArtifactInfo {
    pub kind: String,
    pub ready: bool,
    pub filesystem_path: String,
    pub public_url: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct VodPackageTaskInfo {
    pub asset_id: String,
    pub stream_id: String,
    pub source_path: String,
    pub output_root: String,
    pub requested_outputs: Vec<String>,
    pub state_file: String,
    pub failure_file: String,
    pub metadata_file: String,
    pub started_at_ms: Option<u64>,
    pub retry_count: u32,
    pub last_failure_ms: Option<u64>,
    pub next_retry_at_ms: Option<u64>,
    pub last_success_ms: Option<u64>,
    pub last_error: Option<String>,
    pub backend: String,
    pub lease_file: String,
    pub lease_owner: Option<String>,
    pub lease_expires_at_ms: Option<u64>,
}

impl VodApiConfig {
    pub fn from_config(rtmp: &VodConfig, rtsp: &VodConfig) -> Self {
        Self {
            rtmp: rtmp.clone(),
            rtsp: rtsp.clone(),
        }
    }
}

pub fn router(config: VodApiConfig) -> Router {
    let state = Arc::new(VodApiState {
        rtmp: config.rtmp,
        rtsp: config.rtsp,
    });

    Router::new()
        .route("/vod/assets", get(handle_vod_asset_list))
        .route("/vod/package/tasks", get(handle_vod_package_task_list))
        .route("/vod/package/retry", post(handle_vod_package_retry))
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/api/vod/assets",
    tag = "vod",
    params(VodAssetListParams),
    responses(
        (status = 200, description = "VOD 资产索引列表", body = ApiResponse<VodAssetListData>),
        (status = 500, description = "加载 VOD 资产索引失败", body = ApiResponse<VodAssetListData>)
    )
)]
pub async fn handle_vod_asset_list(
    State(state): State<Arc<VodApiState>>,
    Query(params): Query<VodAssetListParams>,
) -> ApiResponse<VodAssetListData> {
    let protocol = params.protocol.unwrap_or(VodApiProtocol::Rtmp);
    let config = selected_config(&state, protocol);
    let snapshot = match load_or_refresh_snapshot(config, params.refresh.unwrap_or(false)) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return ApiResponse::error(500, format!("load VOD asset index failed: {error}"))
        }
    };
    ApiResponse::success(vod_asset_list_data(
        protocol,
        snapshot,
        params.page,
        params.page_size,
    ))
}

#[utoipa::path(
    get,
    path = "/api/vod/package/tasks",
    tag = "vod",
    params(VodPackageTaskParams),
    responses(
        (status = 200, description = "VOD 静态打包队列", body = ApiResponse<VodPackageTaskListData>),
        (status = 500, description = "加载 VOD 打包队列失败", body = ApiResponse<VodPackageTaskListData>)
    )
)]
pub async fn handle_vod_package_task_list(
    State(state): State<Arc<VodApiState>>,
    Query(params): Query<VodPackageTaskParams>,
) -> ApiResponse<VodPackageTaskListData> {
    let protocol = params.protocol.unwrap_or(VodApiProtocol::Rtmp);
    let config = selected_config(&state, protocol);
    let snapshot = match load_or_refresh_snapshot(config, params.refresh.unwrap_or(false)) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return ApiResponse::error(500, format!("load VOD package tasks failed: {error}"))
        }
    };
    ApiResponse::success(vod_package_task_list_data(protocol, snapshot))
}

#[utoipa::path(
    post,
    path = "/api/vod/package/retry",
    tag = "vod",
    request_body = VodPackageRetryRequest,
    responses(
        (status = 200, description = "重新入队 VOD 静态打包任务", body = ApiResponse<VodPackageTaskInfo>),
        (status = 400, description = "请求参数错误", body = ApiResponse<VodPackageTaskInfo>),
        (status = 404, description = "VOD 资产不存在", body = ApiResponse<VodPackageTaskInfo>),
        (status = 500, description = "重试 VOD 打包失败", body = ApiResponse<VodPackageTaskInfo>)
    )
)]
pub async fn handle_vod_package_retry(
    State(state): State<Arc<VodApiState>>,
    Json(request): Json<VodPackageRetryRequest>,
) -> ApiResponse<VodPackageTaskInfo> {
    let asset_id = request.asset_id.trim();
    if asset_id.is_empty() {
        return ApiResponse::error(400, "asset_id is required");
    }

    let protocol = request.protocol.unwrap_or(VodApiProtocol::Rtmp);
    let config = selected_config(&state, protocol);
    match request_vod_package_retry(config, asset_id).await {
        Ok(task) => ApiResponse::success(vod_package_task_info(task)),
        Err(error) if error.to_string().contains("not found") => {
            ApiResponse::error(404, format!("VOD asset not found: {asset_id}"))
        }
        Err(error) => ApiResponse::error(500, format!("request VOD package retry failed: {error}")),
    }
}

fn selected_config(state: &VodApiState, protocol: VodApiProtocol) -> &VodConfig {
    match protocol {
        VodApiProtocol::Rtmp => &state.rtmp,
        VodApiProtocol::Rtsp => &state.rtsp,
    }
}

fn load_or_refresh_snapshot(
    config: &VodConfig,
    refresh: bool,
) -> anyhow::Result<VodAssetIndexSnapshot> {
    if refresh {
        refresh_vod_asset_index(config)
    } else {
        load_vod_asset_index(config)
    }
}

fn vod_asset_list_data(
    protocol: VodApiProtocol,
    snapshot: VodAssetIndexSnapshot,
    page: Option<u64>,
    page_size: Option<u64>,
) -> VodAssetListData {
    let page = page.unwrap_or(1).max(1);
    let page_size = page_size.unwrap_or(20).clamp(1, 100);
    let total = snapshot.assets.len() as u64;
    let total_pages = total.div_ceil(page_size);
    let offset = ((page - 1) * page_size) as usize;
    let list = snapshot
        .assets
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .map(vod_asset_info)
        .collect();

    VodAssetListData {
        protocol,
        cache_key: snapshot.cache_key,
        refreshed_at_ms: snapshot.refreshed_at_ms,
        asset_count: snapshot.asset_count,
        pending_package_count: snapshot.pending_package_count,
        list,
        total,
        page,
        page_size,
        total_pages,
    }
}

fn vod_package_task_list_data(
    protocol: VodApiProtocol,
    snapshot: VodAssetIndexSnapshot,
) -> VodPackageTaskListData {
    let total = snapshot.package_queue.len() as u64;
    VodPackageTaskListData {
        protocol,
        cache_key: snapshot.cache_key,
        refreshed_at_ms: snapshot.refreshed_at_ms,
        total,
        list: snapshot
            .package_queue
            .into_iter()
            .map(vod_package_task_info)
            .collect(),
    }
}

fn vod_asset_info(asset: VodAssetRecord) -> VodAssetInfo {
    VodAssetInfo {
        asset_id: asset.asset_id,
        stream_id: asset.stream_id,
        stream_name: asset.stream_name,
        relative_path: asset.relative_path,
        source_path: asset.source_path,
        extension: asset.extension,
        size_bytes: asset.size_bytes,
        duration_ms: asset.duration_ms,
        video_codec: asset.video_codec,
        audio_codec: asset.audio_codec,
        width: asset.width,
        height: asset.height,
        fps: asset.fps,
        video_bitrate: asset.video_bitrate,
        audio_bitrate: asset.audio_bitrate,
        packaging_status: packaging_status_text(asset.packaging_status).to_string(),
        playback: vod_playback_info(asset.playback),
        static_artifacts: asset
            .static_artifacts
            .into_iter()
            .map(vod_static_artifact_info)
            .collect(),
        package_task: vod_package_task_info(asset.package_task),
    }
}

fn vod_playback_info(playback: VodPlaybackPlan) -> VodPlaybackInfo {
    VodPlaybackInfo {
        hls_url: playback.hls_url,
        flv_url: playback.flv_url,
        ts_url: playback.ts_url,
        fmp4_url: playback.fmp4_url,
        hls_mode: delivery_mode_text(&playback.hls_mode).to_string(),
        flv_mode: delivery_mode_text(&playback.flv_mode).to_string(),
        ts_mode: delivery_mode_text(&playback.ts_mode).to_string(),
        fmp4_mode: delivery_mode_text(&playback.fmp4_mode).to_string(),
    }
}

fn vod_static_artifact_info(artifact: VodStaticArtifact) -> VodStaticArtifactInfo {
    VodStaticArtifactInfo {
        kind: output_kind_text(&artifact.kind).to_string(),
        ready: artifact.ready,
        filesystem_path: artifact.filesystem_path,
        public_url: artifact.public_url,
    }
}

fn vod_package_task_info(task: VodPackageTask) -> VodPackageTaskInfo {
    VodPackageTaskInfo {
        asset_id: task.asset_id,
        stream_id: task.stream_id,
        source_path: task.source_path,
        output_root: task.output_root,
        requested_outputs: task
            .requested_outputs
            .iter()
            .map(output_kind_text)
            .map(str::to_string)
            .collect(),
        state_file: task.state_file,
        failure_file: task.failure_file,
        metadata_file: task.metadata_file,
        started_at_ms: task.started_at_ms,
        retry_count: task.retry_count,
        last_failure_ms: task.last_failure_ms,
        next_retry_at_ms: task.next_retry_at_ms,
        last_success_ms: task.last_success_ms,
        last_error: task.last_error,
        backend: backend_text(task.backend).to_string(),
        lease_file: task.lease_file,
        lease_owner: task.lease_owner,
        lease_expires_at_ms: task.lease_expires_at_ms,
    }
}

fn packaging_status_text(status: VodPackagingStatus) -> &'static str {
    match status {
        VodPackagingStatus::SourceOnly => "source_only",
        VodPackagingStatus::Packaging => "packaging",
        VodPackagingStatus::PartialReady => "partial_ready",
        VodPackagingStatus::Ready => "ready",
        VodPackagingStatus::Failed => "failed",
    }
}

fn delivery_mode_text(mode: &VodDeliveryMode) -> &'static str {
    match mode {
        VodDeliveryMode::Disabled => "disabled",
        VodDeliveryMode::Dynamic => "dynamic",
        VodDeliveryMode::Static => "static",
    }
}

fn output_kind_text(kind: &VodOutputKind) -> &'static str {
    match kind {
        VodOutputKind::Hls => "hls",
        VodOutputKind::Flv => "flv",
        VodOutputKind::Ts => "ts",
        VodOutputKind::Fmp4 => "fmp4",
    }
}

fn backend_text(backend: VodPackagingBackend) -> &'static str {
    match backend {
        VodPackagingBackend::Local => "local",
        VodPackagingBackend::FilesystemLease => "filesystem_lease",
        VodPackagingBackend::RedisQueue => "redis_queue",
        VodPackagingBackend::DbQueue => "db_queue",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vod_asset_list_data_paginates_snapshot() {
        let snapshot = VodAssetIndexSnapshot {
            cache_key: "cache".to_string(),
            refreshed_at_ms: 100,
            asset_count: 3,
            pending_package_count: 0,
            assets: vec![
                fake_asset("record/a"),
                fake_asset("record/b"),
                fake_asset("record/c"),
            ],
            package_queue: Vec::new(),
        };

        let page = vod_asset_list_data(VodApiProtocol::Rtmp, snapshot, Some(2), Some(2));

        assert_eq!(page.total, 3);
        assert_eq!(page.total_pages, 2);
        assert_eq!(page.list.len(), 1);
        assert_eq!(page.list[0].stream_id, "record/c");
    }

    fn fake_asset(stream_id: &str) -> VodAssetRecord {
        let asset_id = stream_id.replace('/', "__");
        VodAssetRecord {
            asset_id: asset_id.clone(),
            stream_id: stream_id.to_string(),
            stream_name: stream_id
                .split_once('/')
                .map(|(_, name)| name.to_string())
                .unwrap_or_else(|| stream_id.to_string()),
            relative_path: format!("{stream_id}.mp4"),
            source_path: format!("/tmp/{stream_id}.mp4"),
            extension: "mp4".to_string(),
            size_bytes: 1024,
            duration_ms: Some(1000),
            video_codec: Some("h264".to_string()),
            audio_codec: Some("aac".to_string()),
            width: Some(1920),
            height: Some(1080),
            fps: Some(25),
            video_bitrate: Some(2000),
            audio_bitrate: Some(128),
            packaging_status: VodPackagingStatus::Ready,
            playback: VodPlaybackPlan {
                hls_url: format!("/{stream_id}.m3u8"),
                flv_url: format!("/{stream_id}.flv"),
                ts_url: format!("/{stream_id}.ts"),
                fmp4_url: format!("/{stream_id}.mp4"),
                hls_mode: VodDeliveryMode::Static,
                flv_mode: VodDeliveryMode::Static,
                ts_mode: VodDeliveryMode::Static,
                fmp4_mode: VodDeliveryMode::Static,
            },
            static_artifacts: Vec::new(),
            package_task: VodPackageTask {
                asset_id,
                stream_id: stream_id.to_string(),
                source_path: format!("/tmp/{stream_id}.mp4"),
                output_root: format!("/tmp/_packaged/{stream_id}"),
                requested_outputs: vec![
                    VodOutputKind::Hls,
                    VodOutputKind::Flv,
                    VodOutputKind::Ts,
                    VodOutputKind::Fmp4,
                ],
                state_file: String::new(),
                failure_file: String::new(),
                metadata_file: String::new(),
                started_at_ms: None,
                retry_count: 0,
                last_failure_ms: None,
                next_retry_at_ms: None,
                last_success_ms: None,
                last_error: None,
                backend: VodPackagingBackend::Local,
                lease_file: String::new(),
                lease_owner: None,
                lease_expires_at_ms: None,
            },
        }
    }
}
