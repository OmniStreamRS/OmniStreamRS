use axum::{
    extract::{Query, State},
    routing::{get, post},
    Json, Router,
};
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fs, path::Path, sync::Arc, time::UNIX_EPOCH};
use tokio::{process::Command, sync::mpsc};
use utoipa::{IntoParams, ToSchema};

use crate::api::response::{ApiResponse, PaginatedData};
use crate::core::registry::{StreamInfo, StreamKind, StreamRegistry};

#[derive(Debug, Clone)]
pub struct MediaApiConfig {
    pub record_dir: String,
    pub record_extensions: Vec<String>,
    pub screenshot_dir: String,
    pub default_screenshot: String,
    pub rtmp_port: u16,
    pub rtsp_port: u16,
    pub hls_port: u16,
    pub hls_path_prefix: String,
    pub flv_port: u16,
    pub flv_path_prefix: String,
    pub ts_port: u16,
    pub ts_path_prefix: String,
    pub fmp4_port: u16,
    pub fmp4_path_prefix: String,
}

#[derive(Debug, Clone)]
pub(crate) struct MediaApiState {
    record_dir: String,
    record_extensions: Vec<String>,
    screenshot_dir: String,
    default_screenshot: String,
    rtmp_port: u16,
    rtsp_port: u16,
    hls_port: u16,
    hls_path_prefix: String,
    flv_port: u16,
    flv_path_prefix: String,
    ts_port: u16,
    ts_path_prefix: String,
    fmp4_port: u16,
    fmp4_path_prefix: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MediaFileInfo {
    pub name: String,
    pub relative_path: String,
    pub path: String,
    pub url: Option<String>,
    pub extension: String,
    pub size_bytes: u64,
    pub modified_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DefaultScreenshotInfo {
    pub path: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CaptureScreenshotRequest {
    #[schema(example = "live")]
    pub app_id: String,
    #[schema(example = "test")]
    pub stream_id: String,
    #[serde(alias = "output_name")]
    #[schema(example = "test-shot")]
    pub name: Option<String>,
    #[serde(alias = "output_format")]
    #[schema(example = "jpg")]
    pub format: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct StartRecordRequest {
    #[schema(example = "live")]
    pub app_id: String,
    #[schema(example = "test")]
    pub stream_id: String,
    #[schema(example = 60)]
    pub duration_secs: Option<u64>,
    #[serde(alias = "output_name")]
    #[schema(example = "test-record")]
    pub name: Option<String>,
    #[serde(alias = "output_format")]
    #[schema(example = "flv")]
    pub format: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CancelMediaJobRequest {
    #[schema(example = "media-job-1")]
    pub job_id: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaJobKind {
    Record,
    Screenshot,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaJobStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MediaJobInfo {
    pub id: String,
    pub kind: MediaJobKind,
    pub status: MediaJobStatus,
    pub stream_id: String,
    pub input_url: String,
    pub path: String,
    pub url: Option<String>,
    pub started_at: u64,
    pub finished_at: Option<u64>,
    pub duration_secs: Option<u64>,
    pub pid: Option<u32>,
    pub exit_status: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TriggerMediaResult {
    pub job_id: String,
    pub status: MediaJobStatus,
    pub stream_id: String,
    pub input_url: String,
    pub path: String,
    pub url: Option<String>,
    pub started_at: u64,
    pub duration_secs: Option<u64>,
}

#[derive(Debug, Clone, IntoParams, ToSchema, serde::Deserialize)]
pub struct MediaListParams {
    #[param(example = 1)]
    pub page: Option<u64>,
    #[param(example = 20)]
    pub page_size: Option<u64>,
}

static NEXT_MEDIA_JOB_ID: AtomicU64 = AtomicU64::new(1);
static MEDIA_JOBS: Lazy<RwLock<HashMap<String, MediaJobInfo>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));
static MEDIA_JOB_CANCELS: Lazy<RwLock<HashMap<String, mpsc::UnboundedSender<()>>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));

impl MediaApiConfig {
    pub fn from_config(
        cfg: &crate::utils::config::AppConfig,
        screenshot_dir: String,
        default_screenshot: String,
    ) -> Self {
        Self {
            record_dir: cfg.protocols.rtmp.vod.record_dir.clone(),
            record_extensions: cfg.protocols.rtmp.vod.supported_extensions.clone(),
            screenshot_dir,
            default_screenshot,
            rtmp_port: cfg.protocols.rtmp.port,
            rtsp_port: cfg.protocols.rtsp.port,
            hls_port: cfg.protocols.hls.port,
            hls_path_prefix: cfg.protocols.hls.path_prefix.clone(),
            flv_port: cfg.protocols.flv.port,
            flv_path_prefix: cfg.protocols.flv.path_prefix.clone(),
            ts_port: cfg.protocols.ts.port,
            ts_path_prefix: cfg.protocols.ts.path_prefix.clone(),
            fmp4_port: cfg.protocols.fmp4.port,
            fmp4_path_prefix: cfg.protocols.fmp4.path_prefix.clone(),
        }
    }
}

pub fn router(config: MediaApiConfig) -> Router {
    let state = Arc::new(MediaApiState {
        record_dir: config.record_dir,
        record_extensions: config.record_extensions,
        screenshot_dir: config.screenshot_dir,
        default_screenshot: config.default_screenshot,
        rtmp_port: config.rtmp_port,
        rtsp_port: config.rtsp_port,
        hls_port: config.hls_port,
        hls_path_prefix: config.hls_path_prefix,
        flv_port: config.flv_port,
        flv_path_prefix: config.flv_path_prefix,
        ts_port: config.ts_port,
        ts_path_prefix: config.ts_path_prefix,
        fmp4_port: config.fmp4_port,
        fmp4_path_prefix: config.fmp4_path_prefix,
    });

    Router::new()
        .route("/record/list", get(handle_record_list))
        .route("/record/start", post(handle_record_start))
        .route("/media/jobs", get(handle_media_job_list))
        .route("/media/jobs/cancel", post(handle_media_job_cancel))
        .route("/screenshot/list", get(handle_screenshot_list))
        .route("/screenshot/default", get(handle_default_screenshot))
        .route("/screenshot/capture", post(handle_screenshot_capture))
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/api/record/list",
    tag = "media",
    params(MediaListParams),
    responses(
        (status = 200, description = "录制视频文件列表", body = ApiResponse<PaginatedData<MediaFileInfo>>)
    )
)]
pub async fn handle_record_list(
    State(state): State<Arc<MediaApiState>>,
    Query(params): Query<MediaListParams>,
) -> ApiResponse<PaginatedData<MediaFileInfo>> {
    paginated_media_files(
        params,
        &state.record_dir,
        &state.record_extensions,
        Some("/record"),
    )
}

#[utoipa::path(
    post,
    path = "/api/record/start",
    tag = "media",
    request_body = StartRecordRequest,
    responses(
        (status = 200, description = "触发直播流录制", body = ApiResponse<TriggerMediaResult>),
        (status = 400, description = "请求参数错误", body = ApiResponse<TriggerMediaResult>),
        (status = 500, description = "启动录制失败", body = ApiResponse<TriggerMediaResult>)
    )
)]
pub async fn handle_record_start(
    State(state): State<Arc<MediaApiState>>,
    Json(request): Json<StartRecordRequest>,
) -> ApiResponse<TriggerMediaResult> {
    let app_id = match normalize_app_id(&request.app_id) {
        Some(app_id) => app_id,
        None => return ApiResponse::error(400, "invalid app_id"),
    };
    let stream_name = match normalize_stream_name(&request.stream_id) {
        Some(stream_id) => stream_id,
        None => return ApiResponse::error(400, "invalid stream_id"),
    };
    let stream_id = format!("{app_id}/{stream_name}");
    let duration_secs = request.duration_secs.unwrap_or(60).clamp(1, 86_400);
    let output_format = match resolve_output_format(
        request.format.as_deref(),
        &["flv", "mp4", "mov", "mkv", "webm", "m4v"],
        "flv",
    ) {
        Some(format) => format,
        None => return ApiResponse::error(400, "invalid output_format"),
    };
    let output_name = build_output_name(request.name.as_deref(), &stream_id, &output_format);
    let output_path = Path::new(&state.record_dir).join(&output_name);
    if let Some(parent) = output_path.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            return ApiResponse::error(500, format!("create record dir failed: {error}"));
        }
    }
    let input_url = match media_input_url(&state, &stream_id) {
        Some(input_url) => input_url,
        None => return ApiResponse::error(404, format!("stream not found: {stream_id}")),
    };
    let mut command = Command::new("ffmpeg");
    command.args(["-hide_banner", "-loglevel", "error", "-y"]);
    command.arg("-i").arg(&input_url);
    command.args(["-t", &duration_secs.to_string(), "-c", "copy"]);
    append_record_output_args(&mut command, &output_format);
    command.arg(&output_path);

    match spawn_media_job(
        command,
        MediaJobInfo {
            id: String::new(),
            kind: MediaJobKind::Record,
            status: MediaJobStatus::Running,
            stream_id: stream_id.clone(),
            input_url: input_url.clone(),
            path: path_to_slash_string(&output_path),
            url: public_url_for_path(&output_path, Some("/record")),
            started_at: now_millis(),
            finished_at: None,
            duration_secs: Some(duration_secs),
            pid: None,
            exit_status: None,
            error: None,
        },
    ) {
        Ok(job) => ApiResponse::success(TriggerMediaResult {
            job_id: job.id,
            status: job.status,
            stream_id,
            input_url,
            path: path_to_slash_string(&output_path),
            url: public_url_for_path(&output_path, Some("/record")),
            started_at: now_millis(),
            duration_secs: Some(duration_secs),
        }),
        Err(error) => ApiResponse::error(500, format!("start record failed: {error}")),
    }
}

#[utoipa::path(
    get,
    path = "/api/media/jobs",
    tag = "media",
    params(MediaListParams),
    responses(
        (status = 200, description = "媒体任务列表", body = ApiResponse<PaginatedData<MediaJobInfo>>)
    )
)]
pub async fn handle_media_job_list(
    Query(params): Query<MediaListParams>,
) -> ApiResponse<PaginatedData<MediaJobInfo>> {
    let page = params.page.unwrap_or(1).max(1);
    let page_size = params.page_size.unwrap_or(20).clamp(1, 100);
    let offset = ((page - 1) * page_size) as usize;
    let mut list = MEDIA_JOBS.read().values().cloned().collect::<Vec<_>>();
    list.sort_by(|a, b| b.started_at.cmp(&a.started_at).then(a.id.cmp(&b.id)));
    let total = list.len() as u64;
    let page_list = list
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();

    ApiResponse::success(PaginatedData::new(page_list, total, page, page_size))
}

#[utoipa::path(
    post,
    path = "/api/media/jobs/cancel",
    tag = "media",
    request_body = CancelMediaJobRequest,
    responses(
        (status = 200, description = "取消媒体任务", body = ApiResponse<MediaJobInfo>),
        (status = 404, description = "任务不存在", body = ApiResponse<MediaJobInfo>),
        (status = 409, description = "任务不可取消", body = ApiResponse<MediaJobInfo>)
    )
)]
pub async fn handle_media_job_cancel(
    Json(request): Json<CancelMediaJobRequest>,
) -> ApiResponse<MediaJobInfo> {
    let job_id = request.job_id.trim();
    if job_id.is_empty() {
        return ApiResponse::error(400, "job_id is required");
    }

    let Some(sender) = MEDIA_JOB_CANCELS.read().get(job_id).cloned() else {
        if MEDIA_JOBS.read().contains_key(job_id) {
            return ApiResponse::error(409, "media job is not running");
        }
        return ApiResponse::error(404, "media job not found");
    };

    if sender.send(()).is_err() {
        return ApiResponse::error(409, "media job is already stopping");
    }

    ApiResponse::success(
        MEDIA_JOBS
            .read()
            .get(job_id)
            .cloned()
            .expect("cancel sender exists only for a registered job"),
    )
}

#[utoipa::path(
    get,
    path = "/api/screenshot/list",
    tag = "media",
    params(MediaListParams),
    responses(
        (status = 200, description = "截图文件列表", body = ApiResponse<PaginatedData<MediaFileInfo>>)
    )
)]
pub async fn handle_screenshot_list(
    State(state): State<Arc<MediaApiState>>,
    Query(params): Query<MediaListParams>,
) -> ApiResponse<PaginatedData<MediaFileInfo>> {
    paginated_media_files(
        params,
        &state.screenshot_dir,
        &["png", "jpg", "jpeg", "webp", "gif", "bmp"],
        Some("/screenshot"),
    )
}

#[utoipa::path(
    post,
    path = "/api/screenshot/capture",
    tag = "media",
    request_body = CaptureScreenshotRequest,
    responses(
        (status = 200, description = "触发直播流截图", body = ApiResponse<TriggerMediaResult>),
        (status = 400, description = "请求参数错误", body = ApiResponse<TriggerMediaResult>),
        (status = 500, description = "截图失败", body = ApiResponse<TriggerMediaResult>)
    )
)]
pub async fn handle_screenshot_capture(
    State(state): State<Arc<MediaApiState>>,
    Json(request): Json<CaptureScreenshotRequest>,
) -> ApiResponse<TriggerMediaResult> {
    let app_id = match normalize_app_id(&request.app_id) {
        Some(app_id) => app_id,
        None => return ApiResponse::error(400, "invalid app_id"),
    };
    let stream_name = match normalize_stream_name(&request.stream_id) {
        Some(stream_id) => stream_id,
        None => return ApiResponse::error(400, "invalid stream_id"),
    };
    let stream_id = format!("{app_id}/{stream_name}");
    let output_format = match resolve_output_format(
        request.format.as_deref(),
        &["png", "jpg", "jpeg", "webp", "gif", "bmp"],
        "jpg",
    ) {
        Some(format) => format,
        None => return ApiResponse::error(400, "invalid output_format"),
    };
    let output_name = build_output_name(request.name.as_deref(), &stream_id, &output_format);
    let output_path = Path::new(&state.screenshot_dir).join(&output_name);
    if let Some(parent) = output_path.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            return ApiResponse::error(500, format!("create screenshot dir failed: {error}"));
        }
    }
    let input_url = match media_input_url(&state, &stream_id) {
        Some(input_url) => input_url,
        None => return ApiResponse::error(404, format!("stream not found: {stream_id}")),
    };
    let mut command = Command::new("ffmpeg");
    command
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .arg("-i")
        .arg(&input_url)
        .args(["-frames:v", "1", "-q:v", "2"])
        .arg(&output_path);

    match spawn_media_job(
        command,
        MediaJobInfo {
            id: String::new(),
            kind: MediaJobKind::Screenshot,
            status: MediaJobStatus::Running,
            stream_id: stream_id.clone(),
            input_url: input_url.clone(),
            path: path_to_slash_string(&output_path),
            url: public_url_for_path(&output_path, Some("/screenshot")),
            started_at: now_millis(),
            finished_at: None,
            duration_secs: None,
            pid: None,
            exit_status: None,
            error: None,
        },
    ) {
        Ok(job) => ApiResponse::success(TriggerMediaResult {
            job_id: job.id,
            status: job.status,
            stream_id,
            input_url,
            path: path_to_slash_string(&output_path),
            url: public_url_for_path(&output_path, Some("/screenshot")),
            started_at: now_millis(),
            duration_secs: None,
        }),
        Err(error) => ApiResponse::error(500, format!("start screenshot failed: {error}")),
    }
}

#[utoipa::path(
    get,
    path = "/api/screenshot/default",
    tag = "media",
    responses(
        (status = 200, description = "默认截图地址", body = ApiResponse<DefaultScreenshotInfo>)
    )
)]
pub async fn handle_default_screenshot(
    State(state): State<Arc<MediaApiState>>,
) -> ApiResponse<DefaultScreenshotInfo> {
    ApiResponse::success(DefaultScreenshotInfo {
        path: state.default_screenshot.clone(),
        url: public_url_for_path(Path::new(&state.default_screenshot), None),
    })
}

fn paginated_media_files(
    params: MediaListParams,
    root: &str,
    extensions: &[impl AsRef<str>],
    url_prefix: Option<&str>,
) -> ApiResponse<PaginatedData<MediaFileInfo>> {
    let page = params.page.unwrap_or(1).max(1);
    let page_size = params.page_size.unwrap_or(20).clamp(1, 100);
    let offset = ((page - 1) * page_size) as usize;

    let mut list = Vec::new();
    let root_path = Path::new(root);
    if root_path.is_dir() {
        collect_media_files(root_path, root_path, extensions, url_prefix, &mut list);
    }

    list.sort_by(|a, b| {
        b.modified_at
            .cmp(&a.modified_at)
            .then(a.relative_path.cmp(&b.relative_path))
    });
    let total = list.len() as u64;
    let page_list = list
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();

    ApiResponse::success(PaginatedData::new(page_list, total, page, page_size))
}

fn spawn_media_job(mut command: Command, mut job: MediaJobInfo) -> std::io::Result<MediaJobInfo> {
    let job_id = format!(
        "media-job-{}",
        NEXT_MEDIA_JOB_ID.fetch_add(1, Ordering::Relaxed)
    );
    let mut child = command.spawn()?;
    job.id = job_id.clone();
    job.pid = child.id();
    let (cancel_tx, mut cancel_rx) = mpsc::unbounded_channel();

    MEDIA_JOBS.write().insert(job_id.clone(), job.clone());
    MEDIA_JOB_CANCELS.write().insert(job_id.clone(), cancel_tx);

    tokio::spawn(async move {
        let outcome = tokio::select! {
            status = child.wait() => match status {
                Ok(status) if status.success() => JobOutcome::Succeeded(status.to_string()),
                Ok(status) => JobOutcome::Failed(status.to_string(), format!("ffmpeg exited: {status}")),
                Err(error) => JobOutcome::Failed(String::new(), format!("ffmpeg wait failed: {error}")),
            },
            _ = cancel_rx.recv() => {
                let kill_result = child.start_kill();
                let status = child
                    .wait()
                    .await
                    .ok()
                    .map(|status| status.to_string())
                    .unwrap_or_default();
                match kill_result {
                    Ok(()) => JobOutcome::Cancelled(status),
                    Err(error) => JobOutcome::Failed(status, format!("ffmpeg cancel failed: {error}")),
                }
            }
        };

        MEDIA_JOB_CANCELS.write().remove(&job_id);
        update_media_job_outcome(&job_id, outcome);
    });

    Ok(job)
}

enum JobOutcome {
    Succeeded(String),
    Failed(String, String),
    Cancelled(String),
}

fn update_media_job_outcome(job_id: &str, outcome: JobOutcome) {
    let mut jobs = MEDIA_JOBS.write();
    let Some(job) = jobs.get_mut(job_id) else {
        return;
    };
    job.finished_at = Some(now_millis());
    match outcome {
        JobOutcome::Succeeded(status) => {
            job.status = MediaJobStatus::Succeeded;
            job.exit_status = Some(status);
            job.error = None;
        }
        JobOutcome::Failed(status, error) => {
            job.status = MediaJobStatus::Failed;
            job.exit_status = (!status.is_empty()).then_some(status);
            job.error = Some(error);
        }
        JobOutcome::Cancelled(status) => {
            job.status = MediaJobStatus::Cancelled;
            job.exit_status = (!status.is_empty()).then_some(status);
            job.error = None;
        }
    }
}

fn collect_media_files(
    root: &Path,
    dir: &Path,
    extensions: &[impl AsRef<str>],
    url_prefix: Option<&str>,
    output: &mut Vec<MediaFileInfo>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_media_files(root, &path, extensions, url_prefix, output);
            continue;
        }
        if !path.is_file() || !extension_allowed(&path, extensions) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let relative_path = path
            .strip_prefix(root)
            .ok()
            .map(path_to_slash_string)
            .unwrap_or_else(|| path_to_slash_string(&path));
        output.push(MediaFileInfo {
            name: path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| relative_path.clone()),
            relative_path: relative_path.clone(),
            path: path_to_slash_string(&path),
            url: public_url_for_path(&path, url_prefix),
            extension: path
                .extension()
                .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default(),
            size_bytes: metadata.len(),
            modified_at: metadata.modified().ok().and_then(|modified| {
                modified
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .map(|duration| duration.as_millis() as u64)
            }),
        });
    }
}

fn extension_allowed(path: &Path, extensions: &[impl AsRef<str>]) -> bool {
    let Some(extension) = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
    else {
        return false;
    };
    extensions.iter().any(|allowed| {
        allowed
            .as_ref()
            .trim_start_matches('.')
            .eq_ignore_ascii_case(&extension)
    })
}

fn public_url_for_path(path: &Path, url_prefix: Option<&str>) -> Option<String> {
    let normalized = path_to_slash_string(path);
    if let Some(stripped) = normalized
        .strip_prefix("./www/")
        .or_else(|| normalized.strip_prefix("www/"))
    {
        return Some(format!("/{stripped}"));
    }
    let prefix = url_prefix?;
    let file_name = path.file_name()?.to_string_lossy();
    Some(format!("{}/{}", prefix.trim_end_matches('/'), file_name))
}

fn path_to_slash_string(path: impl AsRef<Path>) -> String {
    path.as_ref().to_string_lossy().replace('\\', "/")
}

fn normalize_stream_name(value: &str) -> Option<String> {
    let value = value.trim().trim_matches('/');
    if value.is_empty()
        || value.contains("..")
        || value.contains('\\')
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '_' | '-' | '.'))
    {
        return None;
    }
    Some(value.to_string())
}

fn normalize_app_id(value: &str) -> Option<String> {
    let name = value.trim().trim_matches('/');
    if name.is_empty()
        || name.contains("..")
        || name.contains('/')
        || name.contains('\\')
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        return None;
    }
    Some(name.to_string())
}

fn sanitize_output_name(value: &str) -> Option<String> {
    let name = value.trim().trim_matches('/');
    if name.is_empty() || name.contains("..") || name.contains('/') || name.contains('\\') {
        return None;
    }
    Some(
        name.chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                    ch
                } else {
                    '_'
                }
            })
            .collect(),
    )
}

fn resolve_output_format(
    value: Option<&str>,
    allowed_formats: &[&str],
    default_format: &str,
) -> Option<String> {
    let format = match value {
        Some(value) => sanitize_output_format(value, allowed_formats)?,
        None => default_format.to_string(),
    };
    Some(format)
}

fn sanitize_output_format(value: &str, allowed_formats: &[&str]) -> Option<String> {
    let format = value.trim().trim_start_matches('.').to_ascii_lowercase();
    if format.is_empty()
        || format.contains("..")
        || format.contains('/')
        || format.contains('\\')
        || !format
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
    {
        return None;
    }
    allowed_formats
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(&format))
        .then_some(format)
}

fn build_output_name(output_name: Option<&str>, stream_id: &str, output_format: &str) -> String {
    let base_name = output_name
        .and_then(sanitize_output_name)
        .unwrap_or_else(|| timestamped_name(stream_id));
    let base_name = Path::new(&base_name)
        .file_stem()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or(base_name);
    format!("{base_name}.{output_format}")
}

fn timestamped_name(stream_id: &str) -> String {
    let safe_stream = stream_id.replace('/', "_");
    format!("{}_{}", safe_stream, now_millis())
}

fn append_record_output_args(command: &mut Command, output_format: &str) {
    match output_format {
        "mp4" | "m4v" => {
            command.args(["-movflags", "+faststart"]);
        }
        "mov" => {
            command.args(["-movflags", "+faststart"]);
        }
        _ => {}
    }
}

fn media_input_url(state: &MediaApiState, stream_id: &str) -> Option<String> {
    let stream = StreamRegistry::global().read().get(stream_id)?;
    stream_input_url(state, &stream, stream_id)
}

fn stream_input_url(
    state: &MediaApiState,
    stream: &StreamInfo,
    full_stream_id: &str,
) -> Option<String> {
    if let Some(url) = stream.source_url.as_ref().filter(|url| !url.is_empty()) {
        return Some(url.clone());
    }
    if stream.stream_kind == StreamKind::Vod {
        if let Some(path) = stream.source_path.as_ref().filter(|path| !path.is_empty()) {
            return Some(path.clone());
        }
    }
    let protocol = stream
        .source_protocol
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if protocol.contains("rtsp") {
        return Some(format!(
            "rtsp://127.0.0.1:{}/{}",
            state.rtsp_port, full_stream_id
        ));
    }
    if protocol.contains("hls") {
        return Some(http_media_url(
            state.hls_port,
            &state.hls_path_prefix,
            full_stream_id,
            "index.m3u8",
        ));
    }
    if protocol.contains("flv") {
        return Some(http_media_url(
            state.flv_port,
            &state.flv_path_prefix,
            full_stream_id,
            ".flv",
        ));
    }
    if protocol.contains("fmp4") {
        return Some(http_media_url(
            state.fmp4_port,
            &state.fmp4_path_prefix,
            full_stream_id,
            ".mp4",
        ));
    }
    if protocol == "ts" || protocol.contains("http-ts") || protocol.contains("ws-ts") {
        return Some(http_media_url(
            state.ts_port,
            &state.ts_path_prefix,
            full_stream_id,
            ".ts",
        ));
    }
    Some(rtmp_input_url(state.rtmp_port, full_stream_id))
}

fn rtmp_input_url(rtmp_port: u16, stream_id: &str) -> String {
    format!("rtmp://127.0.0.1:{rtmp_port}/{stream_id}")
}

fn http_media_url(port: u16, prefix: &str, stream_id: &str, suffix: &str) -> String {
    let prefix = prefix.trim_matches('/');
    let stream_id = stream_id.trim_matches('/');
    let path = if suffix == "index.m3u8" {
        format!("{prefix}/{stream_id}/index.m3u8")
    } else {
        format!("{prefix}/{stream_id}{suffix}")
    };
    format!("http://127.0.0.1:{port}/{}", path.trim_start_matches('/'))
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{stream_input_url, MediaApiState};
    use crate::core::registry::{StreamInfo, StreamKind};

    fn state() -> MediaApiState {
        MediaApiState {
            record_dir: "record".to_string(),
            record_extensions: vec!["flv".to_string()],
            screenshot_dir: "screenshot".to_string(),
            default_screenshot: "logo.png".to_string(),
            rtmp_port: 1935,
            rtsp_port: 8554,
            hls_port: 8082,
            hls_path_prefix: "/hls".to_string(),
            flv_port: 8082,
            flv_path_prefix: "/flv".to_string(),
            ts_port: 8082,
            ts_path_prefix: "/ts".to_string(),
            fmp4_port: 8082,
            fmp4_path_prefix: "/fmp4".to_string(),
        }
    }

    fn stream(protocol: &str) -> StreamInfo {
        StreamInfo {
            app_id: "live".to_string(),
            stream_id: "test".to_string(),
            stream_kind: StreamKind::Live,
            publisher: "publisher".to_string(),
            source_protocol: Some(protocol.to_string()),
            source_transport: None,
            source_video_codec: None,
            source_audio_codec: None,
            source_path: None,
            source_url: None,
            duration_ms: None,
            online: 0,
            subscribers: Vec::new(),
            created_at: 0,
            video_codec: None,
            audio_codec: None,
            audio_sample_rate: None,
            audio_channels: None,
            width: None,
            height: None,
            fps: None,
            video_bitrate: None,
            audio_bitrate: None,
            gop: None,
            publisher_bytes: 0,
            subscriber_bytes: 0,
            transcodes: Vec::new(),
        }
    }

    #[test]
    fn media_input_url_uses_protocol_specific_local_playback() {
        let state = state();

        assert_eq!(
            stream_input_url(&state, &stream("rtsp"), "live/test").as_deref(),
            Some("rtsp://127.0.0.1:8554/live/test")
        );
        assert_eq!(
            stream_input_url(&state, &stream("hls"), "live/test").as_deref(),
            Some("http://127.0.0.1:8082/hls/live/test/index.m3u8")
        );
        assert_eq!(
            stream_input_url(&state, &stream("flv"), "live/test").as_deref(),
            Some("http://127.0.0.1:8082/flv/live/test.flv")
        );
        assert_eq!(
            stream_input_url(&state, &stream("ts"), "live/test").as_deref(),
            Some("http://127.0.0.1:8082/ts/live/test.ts")
        );
        assert_eq!(
            stream_input_url(&state, &stream("fmp4"), "live/test").as_deref(),
            Some("http://127.0.0.1:8082/fmp4/live/test.mp4")
        );
    }

    #[test]
    fn media_input_url_uses_vod_source_path() {
        let mut stream = stream("rtmp");
        stream.stream_kind = StreamKind::Vod;
        stream.source_path = Some("./www/record/test.mp4".to_string());

        assert_eq!(
            stream_input_url(&state(), &stream, "record/test").as_deref(),
            Some("./www/record/test.mp4")
        );
    }

    #[test]
    fn normalize_app_id_rejects_slashes_and_parent_dirs() {
        assert_eq!(super::normalize_app_id("live"), Some("live".to_string()));
        assert_eq!(super::normalize_app_id("live/app"), None);
        assert_eq!(super::normalize_app_id("../live"), None);
    }

    #[test]
    fn build_output_name_uses_name_and_format() {
        assert_eq!(
            super::build_output_name(Some("demo"), "live/test", "mp4"),
            "demo.mp4"
        );
        let generated = super::build_output_name(None, "live/test", "jpg");
        assert!(generated.starts_with("live_test_"));
        assert!(generated.ends_with(".jpg"));
    }
}
