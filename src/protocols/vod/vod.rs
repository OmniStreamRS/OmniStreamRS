use crate::protocols::vod::vod_backend::{
    read_vod_package_lease_snapshot, VodPackageClaim, VodPackagingCoordinator,
};
use crate::protocols::vod::vod_source::VodSource;
use crate::utils::config::{VodConfig, VodPackagingBackend};
use anyhow::{anyhow, Context};
use ffmpeg_next as ffmpeg;
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tokio::sync::Semaphore;

static FFMPEG_READY: OnceLock<Result<(), String>> = OnceLock::new();
static VOD_ASSET_INDEX: Lazy<RwLock<HashMap<String, VodAssetIndexEntry>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));
static VOD_PACKAGING_IN_PROGRESS: Lazy<RwLock<HashSet<String>>> =
    Lazy::new(|| RwLock::new(HashSet::new()));

/// Initialize ffmpeg once globally.
pub fn ensure_ffmpeg() -> anyhow::Result<()> {
    match FFMPEG_READY.get_or_init(|| ffmpeg::init().map_err(|e| e.to_string())) {
        Ok(()) => Ok(()),
        Err(e) => Err(anyhow!("failed to initialize ffmpeg-next: {}", e)),
    }
}

/// Time base representation: numerator / denominator seconds.
#[derive(Debug, Clone, Copy)]
pub struct TimeBase {
    pub num: i32,
    pub den: i32,
}

impl From<ffmpeg::Rational> for TimeBase {
    fn from(r: ffmpeg::Rational) -> Self {
        Self {
            num: r.numerator(),
            den: r.denominator().max(1),
        }
    }
}

impl TimeBase {
    pub fn as_ffmpeg_rational(&self) -> ffmpeg::Rational {
        ffmpeg::Rational::new(self.num, self.den)
    }
}

/// Raw video stream information extracted from a recording.
#[derive(Debug, Clone)]
pub struct VideoStreamInfo {
    pub stream_index: usize,
    pub time_base: TimeBase,
    pub codec_name: String,
    pub width: u32,
    pub height: u32,
    pub fps: Option<u32>,
    pub bitrate: Option<u32>,
    pub extradata: Vec<u8>, // AVCC extradata (SPS/PPS)
}

/// Raw audio stream information extracted from a recording.
#[derive(Debug, Clone)]
pub struct AudioStreamInfo {
    pub stream_index: usize,
    pub time_base: TimeBase,
    pub codec_name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub bitrate: Option<u32>,
    pub extradata: Vec<u8>, // AudioSpecificConfig
}

/// Media layout containing video and/or audio streams and duration.
#[derive(Debug, Clone, Default)]
pub struct MediaInfo {
    pub video: Option<VideoStreamInfo>,
    pub audio: Option<AudioStreamInfo>,
    pub duration_ms: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VodPackagingStatus {
    SourceOnly,
    Packaging,
    PartialReady,
    Ready,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VodDeliveryMode {
    Disabled,
    Dynamic,
    Static,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VodOutputKind {
    Hls,
    Flv,
    Ts,
    Fmp4,
}

#[derive(Debug, Clone, Serialize)]
pub struct VodStaticArtifact {
    pub kind: VodOutputKind,
    pub ready: bool,
    pub filesystem_path: String,
    pub public_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlvVodIndex {
    pub version: u8,
    pub file_size: u64,
    pub prelude_end_offset: u64,
    pub keyframes: Vec<FlvVodKeyframe>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlvVodKeyframe {
    pub timestamp_ms: u32,
    pub offset: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct VodPlaybackPlan {
    pub hls_url: String,
    pub flv_url: String,
    pub ts_url: String,
    pub fmp4_url: String,
    pub hls_mode: VodDeliveryMode,
    pub flv_mode: VodDeliveryMode,
    pub ts_mode: VodDeliveryMode,
    pub fmp4_mode: VodDeliveryMode,
}

#[derive(Debug, Clone, Serialize)]
pub struct VodPackageTask {
    pub asset_id: String,
    pub stream_id: String,
    pub source_path: String,
    pub output_root: String,
    pub requested_outputs: Vec<VodOutputKind>,
    pub state_file: String,
    pub failure_file: String,
    pub metadata_file: String,
    pub started_at_ms: Option<u64>,
    pub retry_count: u32,
    pub last_failure_ms: Option<u64>,
    pub next_retry_at_ms: Option<u64>,
    pub last_success_ms: Option<u64>,
    pub last_error: Option<String>,
    pub backend: VodPackagingBackend,
    pub lease_file: String,
    pub lease_owner: Option<String>,
    pub lease_expires_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VodAssetRecord {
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
    pub packaging_status: VodPackagingStatus,
    pub playback: VodPlaybackPlan,
    pub static_artifacts: Vec<VodStaticArtifact>,
    pub package_task: VodPackageTask,
}

#[derive(Debug, Clone, Serialize)]
pub struct VodAssetIndexSnapshot {
    pub cache_key: String,
    pub refreshed_at_ms: u64,
    pub asset_count: usize,
    pub pending_package_count: usize,
    pub assets: Vec<VodAssetRecord>,
    pub package_queue: Vec<VodPackageTask>,
}

#[derive(Debug, Clone)]
struct VodAssetIndexEntry {
    refreshed_at_ms: u64,
    assets: Vec<VodAssetRecord>,
    by_stream_name: HashMap<String, usize>,
}

#[derive(Debug, Clone, Default)]
struct VodPackageMeta {
    started_at_ms: Option<u64>,
    retry_count: u32,
    last_failure_ms: Option<u64>,
    next_retry_at_ms: Option<u64>,
    last_success_ms: Option<u64>,
    last_error: Option<String>,
}

// -----------------------------------------------------------------------------
// Path and file resolution
// -----------------------------------------------------------------------------

/// Normalize app name: strip leading/trailing slashes, default to "record".
pub fn normalize_app_name(app: &str) -> String {
    let trimmed = app.trim().trim_matches('/');
    if trimmed.is_empty() {
        "record".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Sanitize a relative path, rejecting parent dirs, root, or prefixes.
pub fn sanitize_relative_path(candidate: &str) -> Option<PathBuf> {
    let path = Path::new(candidate);
    let mut sanitized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => sanitized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) | Component::RootDir => return None,
        }
    }
    if sanitized.as_os_str().is_empty() {
        None
    } else {
        Some(sanitized)
    }
}

/// Generate candidate stream names for lookup.
pub fn stream_name_candidates(stream_name: &str) -> Vec<String> {
    let normalized = stream_name.trim().trim_matches('/');
    if normalized.is_empty() {
        return Vec::new();
    }

    let mut candidates = vec![normalized.to_string()];
    if let Some(base) = normalized.rsplit('/').next() {
        if !base.is_empty() && base != normalized {
            candidates.push(base.to_string());
        }
    }
    if let Some(stripped) = normalized.strip_prefix("record/") {
        candidates.push(stripped.to_string());
    }
    if let Some(stripped) = normalized.strip_prefix("vod/") {
        candidates.push(stripped.to_string());
    }

    candidates.sort();
    candidates.dedup();
    candidates
}

fn explicit_vod_stream_name(stream_name: &str) -> bool {
    let normalized = stream_name.trim().trim_matches('/');
    normalized
        .strip_prefix("record/")
        .or_else(|| normalized.strip_prefix("vod/"))
        .is_some_and(|stripped| !stripped.trim_matches('/').is_empty())
}

fn vod_lookup_allowed(config: &VodConfig, app: &str, stream_name: &str) -> bool {
    let request_app = normalize_app_name(app);
    let vod_app = normalize_app_name(&config.app);
    request_app == vod_app || (config.auto_fallback && explicit_vod_stream_name(stream_name))
}

/// Locate a recording file on disk.
pub fn locate_recording(config: &VodConfig, candidates: &[String]) -> Option<PathBuf> {
    for candidate in candidates {
        let sanitized = sanitize_relative_path(candidate)?;
        let direct = Path::new(&config.record_dir).join(&sanitized);
        if direct.is_file() {
            return Some(direct);
        }
    }

    for candidate in candidates {
        let sanitized = sanitize_relative_path(candidate)?;
        let base = Path::new(&config.record_dir).join(&sanitized);
        if base.extension().is_some() {
            continue;
        }

        for extension in &config.supported_extensions {
            let path = base.with_extension(extension);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    None
}

/// Find VOD source based on request app and stream name.
pub fn find_vod_source(config: &VodConfig, app: &str, stream_name: &str) -> Option<VodSource> {
    if !config.enable {
        return None;
    }

    if !vod_lookup_allowed(config, app, stream_name) {
        return None;
    }

    let vod_app = normalize_app_name(&config.app);
    let candidates = stream_name_candidates(stream_name);
    let path = locate_recording(config, &candidates)?;
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let cached_asset = cached_vod_asset(config, &path);
    let duration_ms = cached_asset.as_ref().and_then(|asset| asset.duration_ms);
    let media_info = cached_asset
        .as_ref()
        .and_then(vod_asset_registry_media_info);

    tracing::info!(
        app = %app,
        stream_name = %stream_name,
        resolved_path = %path.display(),
        duration_ms = ?duration_ms,
        "Located VOD source for request"
    );

    Some(VodSource {
        stream_id: format!("{}/{}", vod_app, stem),
        path,
        duration_ms,
        media_info,
    })
}

fn cached_vod_asset(config: &VodConfig, path: &Path) -> Option<VodAssetRecord> {
    let cache_key = vod_index_cache_key(config);
    let cache = VOD_ASSET_INDEX.read();
    let entry = cache.get(&cache_key)?;
    let path = path.to_string_lossy();
    entry
        .assets
        .iter()
        .find(|asset| asset.source_path == path)
        .cloned()
}

pub fn packaged_root(config: &VodConfig) -> PathBuf {
    Path::new(&config.record_dir).join("_packaged")
}

pub fn asset_output_root(config: &VodConfig, stream_name: &str) -> Option<PathBuf> {
    let sanitized = sanitize_relative_path(stream_name)?;
    Some(packaged_root(config).join(sanitized))
}

pub fn scan_vod_assets(config: &VodConfig) -> anyhow::Result<Vec<VodAssetRecord>> {
    if !config.enable {
        return Ok(Vec::new());
    }

    let root = Path::new(&config.record_dir);
    if !root.exists() {
        return Ok(Vec::new());
    }

    let packaged_root = packaged_root(config);
    let mut files = Vec::new();
    collect_record_files(
        root,
        root,
        &packaged_root,
        &config.supported_extensions,
        &mut files,
    )?;

    let mut assets = Vec::with_capacity(files.len());
    let app = normalize_app_name(&config.app);
    for path in files {
        let media_info = probe_media_info(&path).unwrap_or_else(|_| MediaInfo {
            duration_ms: probe_duration_ms(&path).unwrap_or(None),
            ..MediaInfo::default()
        });
        assets.push(build_vod_asset_record(
            config, root, &app, &path, media_info,
        ));
    }

    assets.sort_by(|a, b| a.stream_name.cmp(&b.stream_name));
    Ok(assets)
}

pub fn find_vod_asset(config: &VodConfig, app: &str, stream_name: &str) -> Option<VodAssetRecord> {
    match load_vod_asset_index(config) {
        Ok(snapshot) => find_vod_asset_in_snapshot(config, app, stream_name, &snapshot),
        Err(error) => {
            tracing::warn!(%error, "failed to load VOD asset index, falling back to direct lookup");
            find_vod_asset_uncached(config, app, stream_name)
        }
    }
}

pub fn load_vod_asset_index(config: &VodConfig) -> anyhow::Result<VodAssetIndexSnapshot> {
    if !config.enable {
        return Ok(VodAssetIndexSnapshot {
            cache_key: vod_index_cache_key(config),
            refreshed_at_ms: now_ms(),
            asset_count: 0,
            pending_package_count: 0,
            assets: Vec::new(),
            package_queue: Vec::new(),
        });
    }

    let cache_key = vod_index_cache_key(config);
    let ttl_ms = config.index_cache_ttl_ms.max(250);
    let now = now_ms();

    if let Some(snapshot) = {
        let cache = VOD_ASSET_INDEX.read();
        cache.get(&cache_key).and_then(|entry| {
            if now.saturating_sub(entry.refreshed_at_ms) <= ttl_ms {
                Some(snapshot_from_entry(cache_key.clone(), entry))
            } else {
                None
            }
        })
    } {
        return Ok(snapshot);
    }

    refresh_vod_asset_index(config)
}

pub fn refresh_vod_asset_index(config: &VodConfig) -> anyhow::Result<VodAssetIndexSnapshot> {
    let cache_key = vod_index_cache_key(config);
    let entry = build_vod_asset_index_entry(scan_vod_assets(config)?);
    let snapshot = snapshot_from_entry(cache_key.clone(), &entry);
    VOD_ASSET_INDEX.write().insert(cache_key, entry);
    Ok(snapshot)
}

pub fn invalidate_vod_asset_index(config: &VodConfig) {
    VOD_ASSET_INDEX.write().remove(&vod_index_cache_key(config));
}

pub fn list_pending_vod_package_tasks(config: &VodConfig) -> anyhow::Result<Vec<VodPackageTask>> {
    Ok(load_vod_asset_index(config)?.package_queue)
}

pub async fn request_vod_package_retry(
    config: &VodConfig,
    asset_id: &str,
) -> anyhow::Result<VodPackageTask> {
    let snapshot = load_vod_asset_index(config)?;
    let asset = snapshot
        .assets
        .into_iter()
        .find(|asset| asset.asset_id == asset_id)
        .ok_or_else(|| anyhow!("VOD asset not found: {asset_id}"))?;

    let mut meta = read_vod_package_meta(Path::new(&asset.package_task.metadata_file));
    meta.next_retry_at_ms = Some(now_ms());
    meta.last_error = None;
    write_vod_package_meta(&asset.package_task.metadata_file, &meta).await?;
    let _ = std::fs::remove_file(&asset.package_task.failure_file);
    let snapshot = refresh_vod_asset_index(config)?;
    snapshot
        .assets
        .into_iter()
        .find(|candidate| candidate.asset_id == asset_id)
        .map(|asset| asset.package_task)
        .ok_or_else(|| anyhow!("VOD asset disappeared after retry request: {asset_id}"))
}

pub(crate) async fn try_claim_vod_package_task(
    config: &VodConfig,
    task: &VodPackageTask,
) -> anyhow::Result<Option<VodPackageClaim>> {
    VodPackagingCoordinator::new(config).claim_task(task).await
}

pub(crate) async fn release_vod_package_task_claim(
    config: &VodConfig,
    task: &VodPackageTask,
    claim: &VodPackageClaim,
) -> anyhow::Result<()> {
    VodPackagingCoordinator::new(config)
        .release_task_claim(task, claim)
        .await
}

pub fn warm_vod_asset_index(config: VodConfig) {
    if !config.enable {
        return;
    }
    if !config.warm_index_on_start {
        return;
    }

    match refresh_vod_asset_index(&config) {
        Ok(snapshot) => {
            tracing::info!(
                record_dir = %config.record_dir,
                asset_count = snapshot.asset_count,
                pending_package_count = snapshot.pending_package_count,
                "Vod asset in"
            );
        }
        Err(error) => tracing::warn!(
            %error,
            record_dir = %config.record_dir,
            "failed to warm VOD asset index"
        ),
    }
}

pub fn start_vod_packaging_worker(config: VodConfig) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if !config.enable || !config.auto_package {
            return;
        }

        let semaphore = Arc::new(Semaphore::new(config.package_concurrency.max(1)));
        let poll_interval = Duration::from_millis(config.package_poll_interval_ms.max(250));

        loop {
            match refresh_vod_asset_index(&config) {
                Ok(snapshot) => {
                    for asset in snapshot
                        .assets
                        .into_iter()
                        .filter(|asset| should_auto_package_asset(asset, &config))
                    {
                        let Ok(permit) = semaphore.clone().try_acquire_owned() else {
                            break;
                        };
                        if !mark_vod_package_in_progress(&asset.asset_id) {
                            drop(permit);
                            continue;
                        }

                        let claim =
                            match try_claim_vod_package_task(&config, &asset.package_task).await {
                                Ok(Some(claim)) => claim,
                                Ok(None) => {
                                    clear_vod_package_in_progress(&asset.asset_id);
                                    drop(permit);
                                    continue;
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        %error,
                                        asset_id = %asset.asset_id,
                                        source_path = %asset.package_task.source_path,
                                        "failed to claim VOD package task"
                                    );
                                    clear_vod_package_in_progress(&asset.asset_id);
                                    drop(permit);
                                    continue;
                                }
                            };

                        let worker_config = config.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            let asset_id = asset.asset_id.clone();
                            let result =
                                package_vod_asset_task(&worker_config, &asset.package_task).await;
                            if let Err(error) = result {
                                tracing::warn!(
                                    %error,
                                    asset_id = %asset_id,
                                    source_path = %asset.package_task.source_path,
                                    "failed to package VOD asset"
                                );
                            }
                            if let Err(error) = release_vod_package_task_claim(
                                &worker_config,
                                &asset.package_task,
                                &claim,
                            )
                            .await
                            {
                                tracing::warn!(
                                    %error,
                                    asset_id = %asset_id,
                                    source_path = %asset.package_task.source_path,
                                    "failed to release VOD package task claim"
                                );
                            }
                            clear_vod_package_in_progress(&asset_id);
                        });
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, record_dir = %config.record_dir, "failed to refresh VOD asset index for packaging");
                }
            }

            tokio::time::sleep(poll_interval).await;
        }
    })
}

fn find_vod_asset_uncached(
    config: &VodConfig,
    app: &str,
    stream_name: &str,
) -> Option<VodAssetRecord> {
    if !vod_lookup_allowed(config, app, stream_name) {
        return None;
    }

    let vod_app = normalize_app_name(&config.app);
    let candidates = stream_name_candidates(stream_name);
    let path = locate_recording(config, &candidates)?;
    Some(build_vod_asset_record(
        config,
        Path::new(&config.record_dir),
        &vod_app,
        &path,
        probe_media_info(&path).unwrap_or_else(|_| MediaInfo {
            duration_ms: probe_duration_ms(&path).unwrap_or(None),
            ..MediaInfo::default()
        }),
    ))
}

pub async fn package_vod_asset_task(
    config: &VodConfig,
    task: &VodPackageTask,
) -> anyhow::Result<()> {
    begin_vod_package_task(task).await?;
    let result = package_vod_asset_task_inner(task).await;

    match result {
        Ok(()) => {
            finish_vod_package_task_success(task).await?;
            let _ = refresh_vod_asset_index(config);
            Ok(())
        }
        Err(error) => {
            finish_vod_package_task_failure(config, task, &error).await?;
            let _ = refresh_vod_asset_index(config);
            Err(error)
        }
    }
}

async fn package_vod_asset_task_inner(task: &VodPackageTask) -> anyhow::Result<()> {
    for output in missing_vod_outputs(task) {
        match output {
            VodOutputKind::Hls => package_hls_output(task).await?,
            VodOutputKind::Flv => package_flv_output(task).await?,
            VodOutputKind::Ts => package_ts_output(task).await?,
            VodOutputKind::Fmp4 => package_fmp4_output(task).await?,
        }
    }

    Ok(())
}

async fn begin_vod_package_task(task: &VodPackageTask) -> anyhow::Result<()> {
    let output_root = Path::new(&task.output_root);
    tokio::fs::create_dir_all(output_root)
        .await
        .with_context(|| format!("create VOD output root {}", output_root.display()))?;
    let _ = tokio::fs::remove_file(&task.failure_file).await;
    let started_at_ms = now_ms();
    tokio::fs::write(&task.state_file, format!("started_at_ms={started_at_ms}\n"))
        .await
        .with_context(|| format!("write VOD packaging state file {}", task.state_file))?;
    let mut meta = read_vod_package_meta(Path::new(&task.metadata_file));
    meta.started_at_ms = Some(started_at_ms);
    meta.next_retry_at_ms = None;
    write_vod_package_meta(&task.metadata_file, &meta).await?;
    Ok(())
}

async fn finish_vod_package_task_success(task: &VodPackageTask) -> anyhow::Result<()> {
    let _ = tokio::fs::remove_file(&task.state_file).await;
    let _ = tokio::fs::remove_file(&task.failure_file).await;
    let mut meta = read_vod_package_meta(Path::new(&task.metadata_file));
    meta.started_at_ms = None;
    meta.retry_count = 0;
    meta.last_failure_ms = None;
    meta.next_retry_at_ms = None;
    meta.last_success_ms = Some(now_ms());
    meta.last_error = None;
    write_vod_package_meta(&task.metadata_file, &meta).await?;
    Ok(())
}

async fn finish_vod_package_task_failure(
    config: &VodConfig,
    task: &VodPackageTask,
    error: &anyhow::Error,
) -> anyhow::Result<()> {
    let _ = tokio::fs::remove_file(&task.state_file).await;
    tokio::fs::write(&task.failure_file, format!("{error:#}\n"))
        .await
        .with_context(|| format!("write VOD failure file {}", task.failure_file))?;
    let mut meta = read_vod_package_meta(Path::new(&task.metadata_file));
    let failed_at_ms = now_ms();
    meta.started_at_ms = None;
    meta.retry_count = meta.retry_count.saturating_add(1);
    meta.last_failure_ms = Some(failed_at_ms);
    meta.next_retry_at_ms = Some(failed_at_ms + next_retry_backoff_ms(config, meta.retry_count));
    meta.last_error = Some(format!("{error:#}"));
    write_vod_package_meta(&task.metadata_file, &meta).await?;
    Ok(())
}

fn missing_vod_outputs(task: &VodPackageTask) -> Vec<VodOutputKind> {
    task.requested_outputs
        .iter()
        .filter(|kind| !vod_output_path(task, kind).is_file())
        .cloned()
        .collect()
}

fn vod_output_path(task: &VodPackageTask, kind: &VodOutputKind) -> PathBuf {
    match kind {
        VodOutputKind::Hls => Path::new(&task.output_root).join("hls").join("index.m3u8"),
        VodOutputKind::Flv => Path::new(&task.output_root).join("flv").join("archive.flv"),
        VodOutputKind::Ts => Path::new(&task.output_root).join("ts").join("archive.ts"),
        VodOutputKind::Fmp4 => Path::new(&task.output_root)
            .join("fmp4")
            .join("archive.mp4"),
    }
}

async fn package_hls_output(task: &VodPackageTask) -> anyhow::Result<()> {
    let output_dir = Path::new(&task.output_root).join("hls");
    if tokio::fs::try_exists(&output_dir).await.unwrap_or(false) {
        tokio::fs::remove_dir_all(&output_dir)
            .await
            .with_context(|| format!("remove stale HLS output dir {}", output_dir.display()))?;
    }
    tokio::fs::create_dir_all(&output_dir)
        .await
        .with_context(|| format!("create HLS output dir {}", output_dir.display()))?;

    let mut command = Command::new("ffmpeg");
    command
        .arg("-y")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(&task.source_path)
        .arg("-map")
        .arg("0:v:0?")
        .arg("-map")
        .arg("0:a:0?")
        .arg("-c:v")
        .arg("libx264")
        .arg("-preset")
        .arg("veryfast")
        .arg("-profile:v")
        .arg("high")
        .arg("-pix_fmt")
        .arg("yuv420p")
        .arg("-g")
        .arg("100")
        .arg("-keyint_min")
        .arg("100")
        .arg("-sc_threshold")
        .arg("0")
        .arg("-flags")
        .arg("+cgop")
        .arg("-force_key_frames")
        .arg("expr:gte(t,n_forced*4)")
        .arg("-c:a")
        .arg("aac")
        .arg("-b:a")
        .arg("128k")
        .arg("-start_number")
        .arg("0")
        .arg("-hls_time")
        .arg("4")
        .arg("-hls_list_size")
        .arg("0")
        .arg("-hls_playlist_type")
        .arg("vod")
        .arg("-hls_flags")
        .arg("independent_segments+temp_file")
        .arg("-hls_base_url")
        .arg(format!("/{}/", task.stream_id))
        .arg("-hls_segment_filename")
        .arg(output_dir.join("segment-%06d.ts"))
        .arg("-f")
        .arg("hls")
        .arg(output_dir.join("index.m3u8"));
    run_ffmpeg_packager(command, "HLS", task).await
}

async fn package_flv_output(task: &VodPackageTask) -> anyhow::Result<()> {
    let output_dir = Path::new(&task.output_root).join("flv");
    tokio::fs::create_dir_all(&output_dir)
        .await
        .with_context(|| format!("create FLV output dir {}", output_dir.display()))?;
    let output_path = output_dir.join("archive.flv");
    let _ = tokio::fs::remove_file(&output_path).await;

    let mut command = Command::new("ffmpeg");
    command
        .arg("-y")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(&task.source_path)
        .arg("-map")
        .arg("0:v:0?")
        .arg("-map")
        .arg("0:a:0?")
        .arg("-c")
        .arg("copy")
        .arg("-f")
        .arg("flv")
        .arg(&output_path);
    run_ffmpeg_packager(command, "FLV", task).await?;
    write_flv_vod_index(&output_path)
        .await
        .with_context(|| format!("write FLV VOD index for {}", output_path.display()))?;
    Ok(())
}

async fn package_ts_output(task: &VodPackageTask) -> anyhow::Result<()> {
    let output_dir = Path::new(&task.output_root).join("ts");
    tokio::fs::create_dir_all(&output_dir)
        .await
        .with_context(|| format!("create TS output dir {}", output_dir.display()))?;
    let output_path = output_dir.join("archive.ts");
    let _ = tokio::fs::remove_file(&output_path).await;

    let mut command = Command::new("ffmpeg");
    command
        .arg("-y")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(&task.source_path)
        .arg("-map")
        .arg("0:v:0?")
        .arg("-map")
        .arg("0:a:0?")
        .arg("-c:v")
        .arg("libx264")
        .arg("-preset")
        .arg("veryfast")
        .arg("-profile:v")
        .arg("high")
        .arg("-pix_fmt")
        .arg("yuv420p")
        .arg("-g")
        .arg("100")
        .arg("-keyint_min")
        .arg("100")
        .arg("-sc_threshold")
        .arg("0")
        .arg("-flags")
        .arg("+cgop")
        .arg("-force_key_frames")
        .arg("expr:gte(t,n_forced*4)")
        .arg("-c:a")
        .arg("aac")
        .arg("-b:a")
        .arg("128k")
        .arg("-f")
        .arg("mpegts")
        .arg(&output_path);
    run_ffmpeg_packager(command, "TS", task).await
}

async fn package_fmp4_output(task: &VodPackageTask) -> anyhow::Result<()> {
    let output_dir = Path::new(&task.output_root).join("fmp4");
    tokio::fs::create_dir_all(&output_dir)
        .await
        .with_context(|| format!("create fMP4 output dir {}", output_dir.display()))?;
    let output_path = output_dir.join("archive.mp4");
    let _ = tokio::fs::remove_file(&output_path).await;

    let mut command = Command::new("ffmpeg");
    command
        .arg("-y")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(&task.source_path)
        .arg("-map")
        .arg("0:v:0?")
        .arg("-map")
        .arg("0:a:0?")
        .arg("-c:v")
        .arg("libx264")
        .arg("-preset")
        .arg("veryfast")
        .arg("-profile:v")
        .arg("high")
        .arg("-pix_fmt")
        .arg("yuv420p")
        .arg("-g")
        .arg("100")
        .arg("-keyint_min")
        .arg("100")
        .arg("-sc_threshold")
        .arg("0")
        .arg("-force_key_frames")
        .arg("expr:gte(t,n_forced*4)")
        .arg("-c:a")
        .arg("aac")
        .arg("-b:a")
        .arg("128k")
        .arg("-movflags")
        .arg("+frag_keyframe+empty_moov+default_base_moof")
        .arg("-f")
        .arg("mp4")
        .arg(&output_path);
    run_ffmpeg_packager(command, "fMP4", task).await
}

async fn run_ffmpeg_packager(
    mut command: Command,
    label: &str,
    task: &VodPackageTask,
) -> anyhow::Result<()> {
    let output = command
        .output()
        .await
        .with_context(|| format!("spawn ffmpeg {label} packager for {}", task.source_path))?;
    if output.status.success() {
        return Ok(());
    }

    Err(anyhow!(
        "ffmpeg {label} packager failed for {}: {}",
        task.source_path,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

pub async fn write_flv_vod_index(artifact_path: &Path) -> anyhow::Result<FlvVodIndex> {
    let artifact_path = artifact_path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let index = build_flv_vod_index(&artifact_path)?;
        let index_path = flv_vod_index_path(&artifact_path);
        let bytes = serde_json::to_vec_pretty(&index).context("serialize FLV VOD index")?;
        std::fs::write(&index_path, bytes)
            .with_context(|| format!("write FLV VOD index {}", index_path.display()))?;
        Ok(index)
    })
    .await
    .context("join FLV VOD index writer")?
}

pub fn flv_vod_index_path(artifact_path: &Path) -> PathBuf {
    artifact_path.with_extension("flv.index.json")
}

pub fn load_flv_vod_index(artifact_path: &Path) -> Option<FlvVodIndex> {
    let index_path = flv_vod_index_path(artifact_path);
    let raw = std::fs::read(index_path).ok()?;
    serde_json::from_slice(&raw).ok()
}

pub fn flv_vod_seek_offsets(index: &FlvVodIndex, start_ms: u32) -> Option<(u64, u64)> {
    let keyframe = index
        .keyframes
        .iter()
        .take_while(|keyframe| keyframe.timestamp_ms <= start_ms)
        .last()
        .or_else(|| index.keyframes.first())?;
    Some((
        index.prelude_end_offset.min(keyframe.offset),
        keyframe.offset,
    ))
}

pub fn build_flv_vod_index(artifact_path: &Path) -> anyhow::Result<FlvVodIndex> {
    let mut file = std::fs::File::open(artifact_path)
        .with_context(|| format!("open FLV VOD artifact {}", artifact_path.display()))?;
    let file_size = file
        .metadata()
        .with_context(|| format!("stat FLV VOD artifact {}", artifact_path.display()))?
        .len();
    let mut header = [0u8; 9];
    file.read_exact(&mut header)
        .with_context(|| format!("read FLV header {}", artifact_path.display()))?;
    if &header[0..3] != b"FLV" {
        return Err(anyhow!("not an FLV file: {}", artifact_path.display()));
    }
    let data_offset = u32::from_be_bytes([header[5], header[6], header[7], header[8]]) as u64;
    let mut offset = data_offset.saturating_add(4);
    file.seek(SeekFrom::Start(offset))
        .with_context(|| format!("seek FLV tags {}", artifact_path.display()))?;

    let mut keyframes = Vec::new();
    let mut prelude_end_offset = offset;
    let mut seen_media = false;
    while offset.saturating_add(15) <= file_size {
        let mut tag_header = [0u8; 11];
        if file.read_exact(&mut tag_header).is_err() {
            break;
        }
        let tag_type = tag_header[0];
        let data_size =
            ((tag_header[1] as u32) << 16) | ((tag_header[2] as u32) << 8) | tag_header[3] as u32;
        let timestamp_ms = ((tag_header[7] as u32) << 24)
            | ((tag_header[4] as u32) << 16)
            | ((tag_header[5] as u32) << 8)
            | tag_header[6] as u32;
        let prefix_len = data_size.min(2) as usize;
        let mut payload_prefix = [0u8; 2];
        if prefix_len > 0 {
            file.read_exact(&mut payload_prefix[..prefix_len])
                .with_context(|| format!("read FLV tag payload {}", artifact_path.display()))?;
        }

        if !seen_media && !is_flv_bootstrap_tag(tag_type, &payload_prefix[..prefix_len]) {
            prelude_end_offset = offset;
            seen_media = true;
        }
        if is_flv_video_keyframe(tag_type, &payload_prefix[..prefix_len]) {
            keyframes.push(FlvVodKeyframe {
                timestamp_ms,
                offset,
            });
        }

        let skip = u64::from(data_size)
            .saturating_sub(prefix_len as u64)
            .saturating_add(4);
        file.seek(SeekFrom::Current(skip as i64))
            .with_context(|| format!("skip FLV tag {}", artifact_path.display()))?;
        offset = offset
            .saturating_add(11)
            .saturating_add(u64::from(data_size))
            .saturating_add(4);
    }

    Ok(FlvVodIndex {
        version: 1,
        file_size,
        prelude_end_offset,
        keyframes,
    })
}

fn is_flv_bootstrap_tag(tag_type: u8, payload_prefix: &[u8]) -> bool {
    match tag_type {
        18 => true,
        9 => payload_prefix.len() >= 2 && (payload_prefix[0] & 0x0F) == 7 && payload_prefix[1] == 0,
        8 => payload_prefix.len() >= 2 && (payload_prefix[0] >> 4) == 10 && payload_prefix[1] == 0,
        _ => false,
    }
}

fn is_flv_video_keyframe(tag_type: u8, payload_prefix: &[u8]) -> bool {
    tag_type == 9
        && payload_prefix.first().is_some_and(|byte| (byte >> 4) == 1)
        && !(payload_prefix.len() >= 2 && (payload_prefix[0] & 0x0F) == 7 && payload_prefix[1] == 0)
}

// -----------------------------------------------------------------------------
// Duration probing
// -----------------------------------------------------------------------------

/// Probe media duration in milliseconds.
pub fn probe_duration_ms(path: &Path) -> anyhow::Result<Option<u32>> {
    ensure_ffmpeg()?;
    let input = ffmpeg::format::input(path).context("open input to probe duration")?;
    Ok(format_duration_ms(&input))
}

/// Extract duration from an already opened input.
pub fn format_duration_ms(input: &ffmpeg::format::context::Input) -> Option<u32> {
    let duration = input.duration();
    if duration <= 0 {
        None
    } else {
        Some((duration / 1000).clamp(0, i64::from(u32::MAX)) as u32)
    }
}

// -----------------------------------------------------------------------------
// Media info probing
// -----------------------------------------------------------------------------

/// Probe media info from a file path.
pub fn probe_media_info(path: &Path) -> anyhow::Result<MediaInfo> {
    ensure_ffmpeg()?;
    let input = ffmpeg::format::input(path).context("open recording for VOD probe")?;
    Ok(probe_media_info_from_input(&input))
}

/// Probe media info from an already opened input.
pub fn probe_media_info_from_input(input: &ffmpeg::format::context::Input) -> MediaInfo {
    let mut info = MediaInfo::default();

    for stream in input.streams() {
        let parameters = stream.parameters();
        match parameters.medium() {
            ffmpeg::media::Type::Video if info.video.is_none() => {
                let codecpar = unsafe { (*stream.as_ptr()).codecpar };
                let codec_name = video_codec_name(parameters.id());
                if codec_name == "unknown" {
                    continue;
                }
                info.video = Some(VideoStreamInfo {
                    stream_index: stream.index(),
                    time_base: TimeBase::from(stream.time_base()),
                    codec_name: codec_name.to_string(),
                    width: unsafe { (*codecpar).width.max(0) as u32 },
                    height: unsafe { (*codecpar).height.max(0) as u32 },
                    fps: stream_fps(&stream),
                    bitrate: unsafe { positive_bitrate((*codecpar).bit_rate) },
                    extradata: unsafe { copy_extradata(codecpar) },
                });
            }
            ffmpeg::media::Type::Audio if info.audio.is_none() => {
                let codecpar = unsafe { (*stream.as_ptr()).codecpar };
                let codec_name = audio_codec_name(parameters.id());
                if codec_name == "unknown" {
                    continue;
                }
                info.audio = Some(AudioStreamInfo {
                    stream_index: stream.index(),
                    time_base: TimeBase::from(stream.time_base()),
                    codec_name: codec_name.to_string(),
                    sample_rate: unsafe { (*codecpar).sample_rate.max(0) as u32 },
                    channels: unsafe { (*codecpar).ch_layout.nb_channels.max(0) as u16 },
                    bitrate: unsafe { positive_bitrate((*codecpar).bit_rate) },
                    extradata: unsafe { copy_extradata(codecpar) },
                });
            }
            _ => {}
        }
    }

    info.duration_ms = format_duration_ms(input);
    info
}

fn video_codec_name(codec: ffmpeg::codec::Id) -> &'static str {
    match codec {
        ffmpeg::codec::Id::H264 => "AVC/H.264",
        ffmpeg::codec::Id::HEVC => "HEVC/H.265",
        ffmpeg::codec::Id::AV1 => "AV1",
        ffmpeg::codec::Id::VP9 => "VP9",
        _ => "unknown",
    }
}

fn audio_codec_name(codec: ffmpeg::codec::Id) -> &'static str {
    match codec {
        ffmpeg::codec::Id::AAC => "AAC",
        ffmpeg::codec::Id::OPUS => "OPUS",
        ffmpeg::codec::Id::MP3 => "MP3",
        _ => "unknown",
    }
}

fn positive_bitrate(value: i64) -> Option<u32> {
    (value > 0).then_some((value / 1000).clamp(0, i64::from(u32::MAX)) as u32)
}

fn stream_fps(stream: &ffmpeg::format::stream::Stream<'_>) -> Option<u32> {
    let rate = stream.avg_frame_rate();
    let den = rate.denominator();
    if den <= 0 {
        return None;
    }
    let fps = rate.numerator() as f64 / den as f64;
    (fps.is_finite() && fps > 0.0).then_some(fps.round().max(1.0) as u32)
}

fn vod_asset_registry_media_info(
    asset: &VodAssetRecord,
) -> Option<crate::core::registry::MediaInfo> {
    registry_media_info_from_probe(&MediaInfo {
        video: asset.video_codec.as_ref().map(|codec| VideoStreamInfo {
            stream_index: 0,
            time_base: TimeBase { num: 1, den: 1000 },
            codec_name: codec.clone(),
            width: asset.width.unwrap_or(0),
            height: asset.height.unwrap_or(0),
            fps: asset.fps,
            bitrate: asset.video_bitrate,
            extradata: Vec::new(),
        }),
        audio: asset.audio_codec.as_ref().map(|codec| AudioStreamInfo {
            stream_index: 0,
            time_base: TimeBase { num: 1, den: 1000 },
            codec_name: codec.clone(),
            sample_rate: 0,
            channels: 0,
            bitrate: asset.audio_bitrate,
            extradata: Vec::new(),
        }),
        duration_ms: asset.duration_ms,
    })
}

pub fn registry_media_info_from_probe(
    media: &MediaInfo,
) -> Option<crate::core::registry::MediaInfo> {
    if media.video.is_none() && media.audio.is_none() {
        return None;
    }

    Some(crate::core::registry::MediaInfo {
        video_codec: media
            .video
            .as_ref()
            .map(|video| video.codec_name.clone())
            .unwrap_or_else(|| "unknown".to_string()),
        audio_codec: media
            .audio
            .as_ref()
            .map(|audio| audio.codec_name.clone())
            .unwrap_or_else(|| "unknown".to_string()),
        audio_sample_rate: media
            .audio
            .as_ref()
            .map(|audio| audio.sample_rate)
            .unwrap_or(0),
        audio_channels: media
            .audio
            .as_ref()
            .map(|audio| audio.channels)
            .unwrap_or(0),
        width: media.video.as_ref().map(|video| video.width).unwrap_or(0),
        height: media.video.as_ref().map(|video| video.height).unwrap_or(0),
        fps: media
            .video
            .as_ref()
            .and_then(|video| video.fps)
            .unwrap_or(0),
        video_bitrate: media
            .video
            .as_ref()
            .and_then(|video| video.bitrate)
            .unwrap_or(0),
        audio_bitrate: media
            .audio
            .as_ref()
            .and_then(|audio| audio.bitrate)
            .unwrap_or(0),
        gop: 0,
    })
}

// -----------------------------------------------------------------------------
// FFmpeg helpers
// -----------------------------------------------------------------------------

/// Copy extradata from AVCodecParameters.
/// # Safety
/// Caller must ensure `codecpar` is valid and its extradata is accessible.
pub unsafe fn copy_extradata(codecpar: *const ffmpeg::ffi::AVCodecParameters) -> Vec<u8> {
    if codecpar.is_null() || (*codecpar).extradata.is_null() || (*codecpar).extradata_size <= 0 {
        return Vec::new();
    }
    std::slice::from_raw_parts((*codecpar).extradata, (*codecpar).extradata_size as usize).to_vec()
}

// -----------------------------------------------------------------------------
// Timestamp rescaling
// -----------------------------------------------------------------------------

/// Convert a timestamp from its time base to milliseconds.
pub fn rescale_to_millis(value: i64, time_base: TimeBase) -> u32 {
    rescale_timestamp(value, time_base, 1000)
}

/// Convert a timestamp from its time base to an arbitrary clock rate.
pub fn rescale_timestamp(value: i64, time_base: TimeBase, clock_rate: u32) -> u32 {
    let num = i128::from(time_base.num);
    let den = i128::from(time_base.den);
    let scaled = i128::from(value.max(0)) * num * i128::from(clock_rate) / den;
    scaled.clamp(0, i128::from(u32::MAX)) as u32
}

fn collect_record_files(
    root: &Path,
    dir: &Path,
    packaged_root: &Path,
    supported_extensions: &[String],
    files: &mut Vec<PathBuf>,
) -> anyhow::Result<()> {
    let supported: Vec<String> = supported_extensions
        .iter()
        .map(|value| value.to_ascii_lowercase())
        .collect();

    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path == packaged_root || path.starts_with(packaged_root) {
            continue;
        }
        if path.is_dir() {
            collect_record_files(root, &path, packaged_root, supported_extensions, files)?;
            continue;
        }

        let extension = path
            .extension()
            .map(|value| value.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if supported.contains(&extension) && path.starts_with(root) {
            files.push(path);
        }
    }

    Ok(())
}

fn build_vod_asset_record(
    config: &VodConfig,
    root: &Path,
    app: &str,
    path: &Path,
    media_info: MediaInfo,
) -> VodAssetRecord {
    let relative_path = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    let stream_name = path
        .strip_prefix(root)
        .ok()
        .and_then(|value| value.with_extension("").to_str().map(str::to_string))
        .or_else(|| {
            path.file_stem()
                .map(|value| value.to_string_lossy().to_string())
        })
        .unwrap_or_default()
        .replace('\\', "/");

    let extension = path
        .extension()
        .map(|value| value.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let size_bytes = std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    let stream_id = format!("{}/{}", app, stream_name);
    let hls_url = format!("/{stream_id}.m3u8");
    let flv_url = format!("/{stream_id}.flv");
    let ts_url = format!("/{stream_id}.ts");
    let fmp4_url = format!("/{stream_id}.mp4");
    let packaged = packaged_root(config);
    let output_root = asset_output_root(config, &stream_name)
        .unwrap_or_else(|| packaged.join(stream_name.replace('/', "_")));
    let hls_path = output_root.join("hls").join("index.m3u8");
    let flv_path = output_root.join("flv").join("archive.flv");
    let ts_path = output_root.join("ts").join("archive.ts");
    let fmp4_path = output_root.join("fmp4").join("archive.mp4");
    let state_file = output_root.join(".packaging");
    let failure_file = output_root.join(".failed");
    let metadata_file = output_root.join(".package-meta");
    let lease_file = output_root.join(".lease");
    let package_meta = read_vod_package_meta(&metadata_file);
    let (lease_owner, lease_expires_at_ms) = read_vod_package_lease_snapshot(&lease_file);
    let hls_ready = hls_path.is_file();
    let flv_ready = flv_path.is_file();
    let ts_ready = ts_path.is_file();
    let fmp4_ready = fmp4_path.is_file();
    let packaging_status = if failure_file.is_file() {
        VodPackagingStatus::Failed
    } else if state_file.is_file() {
        VodPackagingStatus::Packaging
    } else if hls_ready && flv_ready && ts_ready && fmp4_ready {
        VodPackagingStatus::Ready
    } else if hls_ready || flv_ready || ts_ready || fmp4_ready {
        VodPackagingStatus::PartialReady
    } else {
        VodPackagingStatus::SourceOnly
    };

    VodAssetRecord {
        asset_id: stream_id.replace('/', "__"),
        stream_id: stream_id.clone(),
        stream_name: stream_name.clone(),
        relative_path,
        source_path: path.to_string_lossy().to_string(),
        extension,
        size_bytes,
        duration_ms: media_info.duration_ms,
        video_codec: media_info
            .video
            .as_ref()
            .map(|video| video.codec_name.clone()),
        audio_codec: media_info
            .audio
            .as_ref()
            .map(|audio| audio.codec_name.clone()),
        width: media_info.video.as_ref().map(|video| video.width),
        height: media_info.video.as_ref().map(|video| video.height),
        fps: media_info.video.as_ref().and_then(|video| video.fps),
        video_bitrate: media_info.video.as_ref().and_then(|video| video.bitrate),
        audio_bitrate: media_info.audio.as_ref().and_then(|audio| audio.bitrate),
        packaging_status,
        playback: VodPlaybackPlan {
            hls_url,
            flv_url: flv_url.clone(),
            ts_url: ts_url.clone(),
            fmp4_url: fmp4_url.clone(),
            hls_mode: if hls_ready {
                VodDeliveryMode::Static
            } else {
                VodDeliveryMode::Disabled
            },
            flv_mode: if flv_ready {
                VodDeliveryMode::Static
            } else {
                VodDeliveryMode::Disabled
            },
            ts_mode: if ts_ready {
                VodDeliveryMode::Static
            } else {
                VodDeliveryMode::Disabled
            },
            fmp4_mode: if fmp4_ready {
                VodDeliveryMode::Static
            } else {
                VodDeliveryMode::Disabled
            },
        },
        static_artifacts: vec![
            VodStaticArtifact {
                kind: VodOutputKind::Hls,
                ready: hls_ready,
                filesystem_path: hls_path.to_string_lossy().to_string(),
                public_url: format!("/{stream_id}/index.m3u8"),
            },
            VodStaticArtifact {
                kind: VodOutputKind::Flv,
                ready: flv_ready,
                filesystem_path: flv_path.to_string_lossy().to_string(),
                public_url: flv_url,
            },
            VodStaticArtifact {
                kind: VodOutputKind::Ts,
                ready: ts_ready,
                filesystem_path: ts_path.to_string_lossy().to_string(),
                public_url: ts_url,
            },
            VodStaticArtifact {
                kind: VodOutputKind::Fmp4,
                ready: fmp4_ready,
                filesystem_path: fmp4_path.to_string_lossy().to_string(),
                public_url: fmp4_url,
            },
        ],
        package_task: VodPackageTask {
            asset_id: stream_id.replace('/', "__"),
            stream_id,
            source_path: path.to_string_lossy().to_string(),
            output_root: output_root.to_string_lossy().to_string(),
            requested_outputs: vec![
                VodOutputKind::Hls,
                VodOutputKind::Flv,
                VodOutputKind::Ts,
                VodOutputKind::Fmp4,
            ],
            state_file: state_file.to_string_lossy().to_string(),
            failure_file: failure_file.to_string_lossy().to_string(),
            metadata_file: metadata_file.to_string_lossy().to_string(),
            started_at_ms: package_meta.started_at_ms,
            retry_count: package_meta.retry_count,
            last_failure_ms: package_meta.last_failure_ms,
            next_retry_at_ms: package_meta.next_retry_at_ms,
            last_success_ms: package_meta.last_success_ms,
            last_error: package_meta.last_error,
            backend: config.package_backend,
            lease_file: lease_file.to_string_lossy().to_string(),
            lease_owner,
            lease_expires_at_ms,
        },
    }
}

fn read_vod_package_meta(path: &Path) -> VodPackageMeta {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return VodPackageMeta::default();
    };
    parse_vod_package_meta(&raw)
}

fn parse_vod_package_meta(raw: &str) -> VodPackageMeta {
    let mut meta = VodPackageMeta::default();
    for line in raw.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "started_at_ms" => meta.started_at_ms = value.trim().parse().ok(),
            "retry_count" => meta.retry_count = value.trim().parse().unwrap_or(0),
            "last_failure_ms" => meta.last_failure_ms = value.trim().parse().ok(),
            "next_retry_at_ms" => meta.next_retry_at_ms = value.trim().parse().ok(),
            "last_success_ms" => meta.last_success_ms = value.trim().parse().ok(),
            "last_error" => {
                let decoded = value.trim().replace("\\n", "\n");
                if !decoded.is_empty() {
                    meta.last_error = Some(decoded);
                }
            }
            _ => {}
        }
    }
    meta
}

async fn write_vod_package_meta(path: &str, meta: &VodPackageMeta) -> anyhow::Result<()> {
    let serialized = format!(
        "started_at_ms={}\nretry_count={}\nlast_failure_ms={}\nnext_retry_at_ms={}\nlast_success_ms={}\nlast_error={}\n",
        option_u64_text(meta.started_at_ms),
        meta.retry_count,
        option_u64_text(meta.last_failure_ms),
        option_u64_text(meta.next_retry_at_ms),
        option_u64_text(meta.last_success_ms),
        meta.last_error
            .as_deref()
            .unwrap_or_default()
            .replace('\n', "\\n")
    );
    if let Some(parent) = Path::new(path).parent() {
        tokio::fs::create_dir_all(parent).await.with_context(|| {
            format!("create VOD package metadata directory {}", parent.display())
        })?;
    }
    tokio::fs::write(path, serialized)
        .await
        .with_context(|| format!("write VOD package metadata file {path}"))?;
    Ok(())
}

fn option_u64_text(value: Option<u64>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

fn build_vod_asset_index_entry(assets: Vec<VodAssetRecord>) -> VodAssetIndexEntry {
    let mut by_stream_name = HashMap::with_capacity(assets.len());
    for (index, asset) in assets.iter().enumerate() {
        by_stream_name.insert(asset.stream_name.clone(), index);
    }

    VodAssetIndexEntry {
        refreshed_at_ms: now_ms(),
        assets,
        by_stream_name,
    }
}

fn snapshot_from_entry(cache_key: String, entry: &VodAssetIndexEntry) -> VodAssetIndexSnapshot {
    let package_queue = entry
        .assets
        .iter()
        .filter(|asset| needs_packaging(asset.packaging_status))
        .map(|asset| asset.package_task.clone())
        .collect::<Vec<_>>();

    VodAssetIndexSnapshot {
        cache_key,
        refreshed_at_ms: entry.refreshed_at_ms,
        asset_count: entry.assets.len(),
        pending_package_count: package_queue.len(),
        assets: entry.assets.clone(),
        package_queue,
    }
}

fn find_vod_asset_in_snapshot(
    config: &VodConfig,
    app: &str,
    stream_name: &str,
    snapshot: &VodAssetIndexSnapshot,
) -> Option<VodAssetRecord> {
    if !vod_lookup_allowed(config, app, stream_name) {
        return None;
    }

    let cache = VOD_ASSET_INDEX.read();
    let entry = cache.get(&snapshot.cache_key)?;
    for candidate in stream_name_candidates(stream_name) {
        if let Some(index) = entry.by_stream_name.get(&candidate) {
            return entry.assets.get(*index).cloned();
        }
    }
    None
}

fn needs_packaging(status: VodPackagingStatus) -> bool {
    matches!(
        status,
        VodPackagingStatus::SourceOnly
            | VodPackagingStatus::PartialReady
            | VodPackagingStatus::Failed
    )
}

fn should_auto_package_asset(asset: &VodAssetRecord, config: &VodConfig) -> bool {
    match asset.packaging_status {
        VodPackagingStatus::SourceOnly | VodPackagingStatus::PartialReady => true,
        VodPackagingStatus::Failed => {
            asset.package_task.retry_count < config.package_max_retries
                && asset
                    .package_task
                    .next_retry_at_ms
                    .is_none_or(|next_retry| next_retry <= now_ms())
        }
        VodPackagingStatus::Packaging | VodPackagingStatus::Ready => false,
    }
}

fn mark_vod_package_in_progress(asset_id: &str) -> bool {
    VOD_PACKAGING_IN_PROGRESS
        .write()
        .insert(asset_id.to_string())
}

fn clear_vod_package_in_progress(asset_id: &str) {
    VOD_PACKAGING_IN_PROGRESS.write().remove(asset_id);
}

fn next_retry_backoff_ms(config: &VodConfig, retry_count: u32) -> u64 {
    let exponent = retry_count.saturating_sub(1).min(16);
    let multiplier = 1u64.checked_shl(exponent).unwrap_or(u64::MAX);
    config
        .package_retry_backoff_ms
        .saturating_mul(multiplier)
        .min(
            config
                .package_retry_backoff_max_ms
                .max(config.package_retry_backoff_ms),
        )
}

fn vod_index_cache_key(config: &VodConfig) -> String {
    format!(
        "{}|{}|{}",
        normalize_app_name(&config.app),
        Path::new(&config.record_dir)
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase(),
        config
            .supported_extensions
            .iter()
            .map(|value| value.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod flv_index_tests {
    use super::{build_flv_vod_index, flv_vod_seek_offsets};

    #[test]
    fn builds_flv_vod_index_from_tags() {
        let path =
            std::env::temp_dir().join(format!("omnistreamrs-flv-index-{}.flv", std::process::id()));
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"FLV\x01\x05\0\0\0\x09");
        bytes.extend_from_slice(&0u32.to_be_bytes());
        push_tag(&mut bytes, 18, 0, &[0x02, 0x00]);
        push_tag(&mut bytes, 9, 0, &[0x17, 0x00, 0x01]);
        let first_keyframe_offset = bytes.len() as u64;
        push_tag(&mut bytes, 9, 1000, &[0x17, 0x01, 0x65]);
        push_tag(&mut bytes, 9, 1400, &[0x27, 0x01, 0x41]);
        let second_keyframe_offset = bytes.len() as u64;
        push_tag(&mut bytes, 9, 2000, &[0x17, 0x01, 0x65]);
        std::fs::write(&path, bytes).expect("write flv");

        let index = build_flv_vod_index(&path).expect("index");

        assert_eq!(index.prelude_end_offset, first_keyframe_offset);
        assert_eq!(index.keyframes.len(), 2);
        assert_eq!(index.keyframes[0].timestamp_ms, 1000);
        assert_eq!(index.keyframes[0].offset, first_keyframe_offset);
        assert_eq!(
            flv_vod_seek_offsets(&index, 1800),
            Some((first_keyframe_offset, first_keyframe_offset))
        );
        assert_eq!(
            flv_vod_seek_offsets(&index, 2500),
            Some((first_keyframe_offset, second_keyframe_offset))
        );

        let _ = std::fs::remove_file(path);
    }

    fn push_tag(out: &mut Vec<u8>, tag_type: u8, timestamp_ms: u32, payload: &[u8]) {
        let size = payload.len() as u32;
        out.push(tag_type);
        out.extend_from_slice(&[
            ((size >> 16) & 0xFF) as u8,
            ((size >> 8) & 0xFF) as u8,
            (size & 0xFF) as u8,
            ((timestamp_ms >> 16) & 0xFF) as u8,
            ((timestamp_ms >> 8) & 0xFF) as u8,
            (timestamp_ms & 0xFF) as u8,
            ((timestamp_ms >> 24) & 0xFF) as u8,
            0,
            0,
            0,
        ]);
        out.extend_from_slice(payload);
        out.extend_from_slice(&(11 + size).to_be_bytes());
    }
}
