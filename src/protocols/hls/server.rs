use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use once_cell::sync::OnceCell;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::core::registry::{MediaInfo as RegistryMediaInfo, StreamRegistry, SubscriberInfo};
use crate::media::transcode::{self, TranscodeRequest};
use crate::media::{get_media_stream_hub, MediaCodec, StreamDescriptor};
use crate::protocols::hls::segmenter::{
    get_existing_hls_live_stream, get_or_create_hls_live_stream_for_hub, stop_hls_live_stream,
    HlsLiveStream,
};
use crate::protocols::vod::vod::{
    find_vod_asset, normalize_app_name, VodAssetRecord, VodDeliveryMode, VodOutputKind,
    VodPackagingStatus,
};
use crate::utils::config::{HlsConfig, VodConfig};

static HLS_SUBSCRIBERS: OnceCell<RwLock<HashMap<String, HlsSubscriber>>> = OnceCell::new();
const HLS_TRANSCODE_DESCRIPTOR_TIMEOUT: Duration = Duration::from_secs(5);
const HLS_SEGMENT_WAIT_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone)]
struct HlsSubscriber {
    stream_id: String,
    variant_key: String,
    subscriber_id: String,
    last_seen_ms: u64,
}

pub async fn serve_hls_path(
    config: &HlsConfig,
    vod_configs: &[VodConfig],
    peer_addr: Option<SocketAddr>,
    raw_path: &str,
    query: Option<&str>,
) -> Result<Response, (StatusCode, String)> {
    if !config.enable {
        return Err((StatusCode::NOT_FOUND, "HLS service is disabled".to_string()));
    }
    let request = parse_hls_path(config, raw_path)?;
    if let Some(vod_config) = vod_config_for_stream(vod_configs, &request.stream_id) {
        return serve_hls_vod_path(config, vod_config, peer_addr, &request).await;
    }
    let prepared = prepare_hls_stream(&request.stream_id, config, query).await?;
    let subscriber_id = peer_addr.and_then(|addr| {
        touch_subscriber(
            &request.stream_id,
            &prepared.variant_key,
            addr,
            prepared.video_codec.clone(),
            prepared.audio_codec.clone(),
        )
    });

    match request.kind {
        HlsRequestKind::Playlist => {
            wait_for_first_segment(&prepared.stream, config)
                .await
                .map_err(|message| (StatusCode::SERVICE_UNAVAILABLE, message))?;
            let base_path = format!(
                "{}/{}",
                config.path_prefix.trim_end_matches('/'),
                request.stream_id
            );
            let playlist = prepared.stream.playlist(&base_path, query);
            let bytes = playlist.into_bytes();
            add_hls_bytes(
                &request.stream_id,
                subscriber_id.as_deref(),
                bytes.len() as u64,
            );
            Ok(response(
                StatusCode::OK,
                "application/vnd.apple.mpegurl",
                "no-cache, no-store, must-revalidate",
                bytes,
            ))
        }
        HlsRequestKind::Segment(sequence) => {
            let bytes = prepared.stream.segment(sequence).ok_or_else(|| {
                let detail = prepared
                    .stream
                    .last_error()
                    .map(|error| format!(" ({error})"))
                    .unwrap_or_default();
                (
                    StatusCode::NOT_FOUND,
                    format!("HLS segment not ready: {sequence}{detail}"),
                )
            })?;
            add_hls_bytes(
                &request.stream_id,
                subscriber_id.as_deref(),
                bytes.len() as u64,
            );
            Ok(response(
                StatusCode::OK,
                "video/mp2t",
                "public, max-age=30",
                bytes,
            ))
        }
        HlsRequestKind::StaticFile(_) => Err((
            StatusCode::BAD_REQUEST,
            "live HLS segment file must be <sequence>.ts".to_string(),
        )),
    }
}

pub fn path_matches_prefix(config: &HlsConfig, raw_path: &str) -> bool {
    let prefix = config.path_prefix.trim_matches('/');
    if prefix.is_empty() {
        return true;
    }
    let path = raw_path.trim_start_matches('/');
    path == prefix || path.starts_with(&format!("{prefix}/"))
}

async fn serve_hls_vod_path(
    config: &HlsConfig,
    vod_config: &VodConfig,
    peer_addr: Option<SocketAddr>,
    request: &HlsRequest,
) -> Result<Response, (StatusCode, String)> {
    let (app, stream_name) = split_stream_id(&request.stream_id).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "HLS VOD path must include app and stream".to_string(),
        )
    })?;
    let asset = find_vod_asset(vod_config, app, stream_name).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("HLS VOD asset not found for {}", request.stream_id),
        )
    })?;
    ensure_vod_ready(&asset)?;
    let playlist_path = hls_vod_playlist_path(&asset)?;
    let hls_dir = playlist_path.parent().ok_or_else(|| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid HLS VOD artifact path".to_string(),
        )
    })?;

    let subscriber_id = peer_addr.and_then(|addr| touch_vod_subscriber(&asset, addr));
    match &request.kind {
        HlsRequestKind::Playlist => {
            let playlist = tokio::fs::read_to_string(&playlist_path)
                .await
                .map_err(|error| {
                    (
                        StatusCode::NOT_FOUND,
                        format!("read HLS VOD playlist failed: {error}"),
                    )
                })?;
            let base_path = format!(
                "{}/{}",
                config.path_prefix.trim_end_matches('/'),
                asset.stream_id
            );
            let bytes = rewrite_vod_playlist(&playlist, &base_path).into_bytes();
            add_hls_bytes(
                &asset.stream_id,
                subscriber_id.as_deref(),
                bytes.len() as u64,
            );
            Ok(response(
                StatusCode::OK,
                "application/vnd.apple.mpegurl",
                "public, max-age=5",
                bytes,
            ))
        }
        HlsRequestKind::StaticFile(file_name) => {
            let path = hls_dir.join(file_name);
            let bytes = tokio::fs::read(&path).await.map_err(|error| {
                (
                    StatusCode::NOT_FOUND,
                    format!("read HLS VOD segment failed: {error}"),
                )
            })?;
            add_hls_bytes(
                &asset.stream_id,
                subscriber_id.as_deref(),
                bytes.len() as u64,
            );
            Ok(response(
                StatusCode::OK,
                vod_content_type(file_name),
                "public, max-age=3600",
                bytes,
            ))
        }
        HlsRequestKind::Segment(_) => Err((
            StatusCode::BAD_REQUEST,
            "numeric live segment request is not valid for HLS VOD".to_string(),
        )),
    }
}

fn ensure_vod_ready(asset: &VodAssetRecord) -> Result<(), (StatusCode, String)> {
    if asset.playback.hls_mode == VodDeliveryMode::Static
        && asset
            .static_artifacts
            .iter()
            .any(|artifact| artifact.kind == VodOutputKind::Hls && artifact.ready)
    {
        return Ok(());
    }
    let status = match asset.packaging_status {
        VodPackagingStatus::Packaging | VodPackagingStatus::SourceOnly => StatusCode::ACCEPTED,
        VodPackagingStatus::Failed => StatusCode::INTERNAL_SERVER_ERROR,
        VodPackagingStatus::PartialReady | VodPackagingStatus::Ready => StatusCode::NOT_FOUND,
    };
    Err((
        status,
        format!(
            "HLS VOD package is not ready for {}: {:?}",
            asset.stream_id, asset.packaging_status
        ),
    ))
}

fn hls_vod_playlist_path(asset: &VodAssetRecord) -> Result<PathBuf, (StatusCode, String)> {
    asset
        .static_artifacts
        .iter()
        .find(|artifact| artifact.kind == VodOutputKind::Hls && artifact.ready)
        .map(|artifact| PathBuf::from(&artifact.filesystem_path))
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!(
                    "HLS VOD playlist artifact not found for {}",
                    asset.stream_id
                ),
            )
        })
}

async fn wait_for_first_segment(stream: &HlsLiveStream, config: &HlsConfig) -> Result<(), String> {
    if stream.has_segments() {
        return Ok(());
    }
    let timeout_ms = config
        .segment_duration_ms
        .saturating_mul(4)
        .clamp(2_000, 10_000);
    let started_at = tokio::time::Instant::now();
    let timeout = Duration::from_millis(timeout_ms);
    loop {
        if stream.has_segments() {
            return Ok(());
        }
        if let Some(error) = stream.last_error() {
            return Err(format!(
                "HLS segmenter failed before first segment: {error}"
            ));
        }
        if !stream.is_running() {
            return Err("HLS segmenter stopped before first segment".to_string());
        }
        if started_at.elapsed() >= timeout {
            return Err("HLS segment not ready yet; wait for the next keyframe".to_string());
        }
        tokio::time::sleep(HLS_SEGMENT_WAIT_POLL).await;
    }
}

struct PreparedHlsStream {
    stream: Arc<HlsLiveStream>,
    variant_key: String,
    video_codec: Option<String>,
    audio_codec: Option<String>,
}

async fn prepare_hls_stream(
    stream_id: &str,
    config: &HlsConfig,
    query: Option<&str>,
) -> Result<PreparedHlsStream, (StatusCode, String)> {
    let source_hub = get_media_stream_hub(stream_id).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("media stream hub not found for {stream_id}"),
        )
    })?;
    let source_descriptor = source_hub.descriptor().ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("media descriptor not ready for {stream_id}"),
        )
    })?;
    let transcode_request = hls_transcode_request(&source_descriptor, query)?;
    let variant_key = hls_variant_key(stream_id, &transcode_request);
    if let Some(stream) =
        get_existing_hls_live_stream(&variant_key).filter(|stream| stream.is_running())
    {
        return Ok(PreparedHlsStream {
            stream,
            variant_key,
            video_codec: transcode_request.video_codec.clone(),
            audio_codec: transcode_request.audio_codec.clone(),
        });
    }

    if !transcode::request_needs_transcode(&source_descriptor, &transcode_request) {
        let stream = get_or_create_hls_live_stream_for_hub(
            &variant_key,
            stream_id,
            config,
            source_hub,
            None,
        )
        .map_err(internal_error)?;
        return Ok(PreparedHlsStream {
            stream,
            variant_key,
            video_codec: transcode_request.video_codec,
            audio_codec: transcode_request.audio_codec,
        });
    }

    let requested_video_codec = transcode_request.video_codec.clone();
    let requested_audio_codec = transcode_request.audio_codec.clone();
    let transcoded = transcode::get_or_create_transcoded_stream(stream_id, transcode_request)
        .map_err(|error| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("prepare HLS transcode failed: {error}"),
            )
        })?;
    let descriptor =
        transcode::wait_for_descriptor(&transcoded.hub, HLS_TRANSCODE_DESCRIPTOR_TIMEOUT)
            .await
            .map_err(|error| {
                transcode::release_transcoded_stream(&transcoded.key);
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("wait for HLS transcode descriptor failed: {error}"),
                )
            })?;
    if !descriptor_is_hls_compatible(&descriptor) {
        transcode::release_transcoded_stream(&transcoded.key);
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "transcoded stream is not HLS compatible".to_string(),
        ));
    }
    let stream = get_or_create_hls_live_stream_for_hub(
        &variant_key,
        stream_id,
        config,
        transcoded.hub,
        Some(transcoded.key),
    )
    .map_err(internal_error)?;
    Ok(PreparedHlsStream {
        stream,
        variant_key,
        video_codec: requested_video_codec,
        audio_codec: requested_audio_codec,
    })
}

#[derive(Debug, Clone)]
struct HlsRequest {
    stream_id: String,
    kind: HlsRequestKind,
}

#[derive(Debug, Clone)]
enum HlsRequestKind {
    Playlist,
    Segment(u64),
    StaticFile(String),
}

fn parse_hls_path(config: &HlsConfig, raw_path: &str) -> Result<HlsRequest, (StatusCode, String)> {
    let prefix = config.path_prefix.trim_matches('/');
    let mut path = raw_path.trim_matches('/');
    if !prefix.is_empty() {
        path = path
            .strip_prefix(prefix)
            .and_then(|value| value.strip_prefix('/').or(Some(value)))
            .ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    format!("path must start with /{}", prefix),
                )
            })?;
    }
    if path.is_empty() || path.contains("..") || path.contains('\\') {
        return Err((StatusCode::BAD_REQUEST, "invalid HLS path".to_string()));
    }
    if let Some(stream_id) = playlist_alias_stream_id(path) {
        validate_hls_stream_id(stream_id)?;
        return Ok(HlsRequest {
            stream_id: stream_id.to_string(),
            kind: HlsRequestKind::Playlist,
        });
    }
    let (stream_id, file_name) = path.rsplit_once('/').ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "HLS path must include stream and file".to_string(),
        )
    })?;
    validate_hls_stream_id(stream_id)?;
    if file_name == "index.m3u8" {
        return Ok(HlsRequest {
            stream_id: stream_id.to_string(),
            kind: HlsRequestKind::Playlist,
        });
    }
    if !valid_hls_file_name(file_name) {
        return Err((StatusCode::BAD_REQUEST, "invalid HLS file name".to_string()));
    }
    let kind = file_name
        .strip_suffix(".ts")
        .and_then(|value| value.parse::<u64>().ok())
        .map(HlsRequestKind::Segment)
        .unwrap_or_else(|| HlsRequestKind::StaticFile(file_name.to_string()));
    Ok(HlsRequest {
        stream_id: stream_id.to_string(),
        kind,
    })
}

fn playlist_alias_stream_id(path: &str) -> Option<&str> {
    if path.ends_with("/index.m3u8") {
        return None;
    }
    if let Some(stream_id) = path.strip_suffix(".m3u8") {
        return Some(stream_id.trim_matches('/'));
    }
    if !path
        .rsplit('/')
        .next()
        .is_some_and(|tail| tail.contains('.'))
    {
        return Some(path.trim_matches('/'));
    }
    None
}

fn validate_hls_stream_id(stream_id: &str) -> Result<(), (StatusCode, String)> {
    if stream_id.is_empty()
        || !stream_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '_' | '-' | '.'))
    {
        return Err((StatusCode::BAD_REQUEST, "invalid stream id".to_string()));
    }
    Ok(())
}

fn valid_hls_file_name(file_name: &str) -> bool {
    !file_name.is_empty()
        && file_name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}

fn vod_config_for_stream<'a>(configs: &'a [VodConfig], stream_id: &str) -> Option<&'a VodConfig> {
    let (app, _) = split_stream_id(stream_id)?;
    configs
        .iter()
        .find(|config| config.enable && normalize_app_name(&config.app) == normalize_app_name(app))
}

fn split_stream_id(stream_id: &str) -> Option<(&str, &str)> {
    stream_id
        .split_once('/')
        .filter(|(app, stream_name)| !app.is_empty() && !stream_name.is_empty())
}

fn rewrite_vod_playlist(playlist: &str, base_path: &str) -> String {
    let base_path = base_path.trim_end_matches('/');
    let mut out = String::with_capacity(playlist.len() + 64);
    for line in playlist.lines() {
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with("http://")
            || line.starts_with("https://")
        {
            out.push_str(line);
        } else {
            let file_name = line.rsplit('/').next().unwrap_or(line);
            out.push_str(base_path);
            out.push('/');
            out.push_str(file_name);
        }
        out.push('\n');
    }
    out
}

fn vod_content_type(file_name: &str) -> &'static str {
    if file_name.ends_with(".m3u8") {
        "application/vnd.apple.mpegurl"
    } else if file_name.ends_with(".ts") {
        "video/mp2t"
    } else {
        "application/octet-stream"
    }
}

fn response(
    status: StatusCode,
    content_type: &'static str,
    cache_control: &'static str,
    bytes: Vec<u8>,
) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, HeaderValue::from_static(content_type))
        .header(
            header::CACHE_CONTROL,
            HeaderValue::from_static(cache_control),
        )
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn touch_subscriber(
    stream_id: &str,
    variant_key: &str,
    peer_addr: SocketAddr,
    video_codec: Option<String>,
    audio_codec: Option<String>,
) -> Option<String> {
    let app = stream_id.split_once('/').map(|(app, _)| app);
    let subscriber = SubscriberInfo::new("hls", stream_id, app, 0, Some(peer_addr))
        .with_transport("http")
        .with_requested_codecs(video_codec, audio_codec);
    let subscriber_id = subscriber.id.clone();
    let subscribed = StreamRegistry::global()
        .write()
        .subscribe(stream_id, subscriber)
        .is_some();
    if !subscribed {
        return None;
    }
    hls_subscribers().write().insert(
        subscriber_key(stream_id, &subscriber_id),
        HlsSubscriber {
            stream_id: stream_id.to_string(),
            variant_key: variant_key.to_string(),
            subscriber_id: subscriber_id.clone(),
            last_seen_ms: now_ms(),
        },
    );
    Some(subscriber_id)
}

fn touch_vod_subscriber(asset: &VodAssetRecord, peer_addr: SocketAddr) -> Option<String> {
    let app = asset.stream_id.split_once('/').map(|(app, _)| app);
    {
        let mut registry = StreamRegistry::global().write();
        registry.register_vod(
            asset.stream_id.clone(),
            asset.source_path.clone(),
            asset.duration_ms,
            "hls",
        );
        registry.update_media_info(&asset.stream_id, registry_media_info_from_vod(asset));
    }
    let subscriber = SubscriberInfo::new("hls", &asset.stream_id, app, 0, Some(peer_addr))
        .with_transport("http");
    let subscriber_id = subscriber.id.clone();
    let subscribed = StreamRegistry::global()
        .write()
        .subscribe(&asset.stream_id, subscriber)
        .is_some();
    if !subscribed {
        return None;
    }
    hls_subscribers().write().insert(
        subscriber_key(&asset.stream_id, &subscriber_id),
        HlsSubscriber {
            stream_id: asset.stream_id.clone(),
            variant_key: format!("vod:{}", asset.stream_id),
            subscriber_id: subscriber_id.clone(),
            last_seen_ms: now_ms(),
        },
    );
    Some(subscriber_id)
}

fn registry_media_info_from_vod(asset: &VodAssetRecord) -> RegistryMediaInfo {
    RegistryMediaInfo {
        video_codec: asset
            .video_codec
            .clone()
            .unwrap_or_else(|| "unknown".to_string()),
        audio_codec: asset
            .audio_codec
            .clone()
            .unwrap_or_else(|| "unknown".to_string()),
        audio_sample_rate: 0,
        audio_channels: 0,
        width: asset.width.unwrap_or(0),
        height: asset.height.unwrap_or(0),
        fps: asset.fps.unwrap_or(0),
        video_bitrate: asset.video_bitrate.unwrap_or(0),
        audio_bitrate: asset.audio_bitrate.unwrap_or(0),
        gop: 0,
    }
}

fn add_hls_bytes(stream_id: &str, subscriber_id: Option<&str>, bytes: u64) {
    StreamRegistry::global()
        .write()
        .add_subscriber_bytes(stream_id, subscriber_id, bytes);
}

pub(crate) fn spawn_subscriber_cleanup(timeout_ms: u64) {
    let timeout_ms = timeout_ms.max(1_000);
    tokio::spawn(async move {
        let interval_ms = (timeout_ms / 2).max(1_000);
        let mut interval = tokio::time::interval(Duration::from_millis(interval_ms));
        loop {
            interval.tick().await;
            cleanup_stale_subscribers(timeout_ms);
        }
    });
}

fn cleanup_stale_subscribers(timeout_ms: u64) {
    let now = now_ms();
    let stale = {
        let subscribers = hls_subscribers().read();
        subscribers
            .iter()
            .filter(|(_, subscriber)| now.saturating_sub(subscriber.last_seen_ms) > timeout_ms)
            .map(|(key, subscriber)| {
                (
                    key.clone(),
                    subscriber.stream_id.clone(),
                    subscriber.variant_key.clone(),
                    subscriber.subscriber_id.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    if stale.is_empty() {
        return;
    }
    let mut subscribers = hls_subscribers().write();
    let mut registry = StreamRegistry::global().write();
    let mut stale_variants = Vec::new();
    for (key, stream_id, variant_key, subscriber_id) in stale {
        subscribers.remove(&key);
        registry.unsubscribe(&stream_id, Some(&subscriber_id));
        stale_variants.push(variant_key);
    }
    drop(registry);
    stale_variants.sort();
    stale_variants.dedup();
    for variant_key in stale_variants {
        let still_active = subscribers
            .values()
            .any(|subscriber| subscriber.variant_key == variant_key);
        if !still_active {
            stop_hls_live_stream(&variant_key);
        }
    }
}

fn subscriber_key(stream_id: &str, subscriber_id: &str) -> String {
    format!("{stream_id}|{subscriber_id}")
}

fn hls_subscribers() -> &'static RwLock<HashMap<String, HlsSubscriber>> {
    HLS_SUBSCRIBERS.get_or_init(|| RwLock::new(HashMap::new()))
}

fn now_ms() -> u64 {
    Utc::now().timestamp_millis() as u64
}

fn hls_transcode_request(
    descriptor: &StreamDescriptor,
    query: Option<&str>,
) -> Result<TranscodeRequest, (StatusCode, String)> {
    let mut request = TranscodeRequest::from_query(query);
    if let Some(codec) = request.video_codec.as_deref() {
        if !matches!(codec, "AVC/H.264") {
            return Err((
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "HLS currently supports H.264 video output only".to_string(),
            ));
        }
    }
    if let Some(codec) = request.audio_codec.as_deref() {
        if !matches!(codec, "AAC") {
            return Err((
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "HLS currently supports AAC audio output only".to_string(),
            ));
        }
    }
    if descriptor
        .video()
        .is_some_and(|track| !matches!(track.codec, MediaCodec::Avc | MediaCodec::H264))
    {
        request.video_codec = Some("AVC/H.264".to_string());
    }
    if descriptor
        .audio()
        .is_some_and(|track| track.codec != MediaCodec::Aac)
    {
        request.audio_codec = Some("AAC".to_string());
    }
    Ok(request.normalized())
}

fn descriptor_is_hls_compatible(descriptor: &StreamDescriptor) -> bool {
    descriptor
        .video()
        .is_some_and(|track| matches!(track.codec, MediaCodec::Avc | MediaCodec::H264))
        && descriptor
            .audio()
            .is_none_or(|track| track.codec == MediaCodec::Aac)
}

fn hls_variant_key(stream_id: &str, request: &TranscodeRequest) -> String {
    if request.is_empty() {
        return format!("{stream_id}#hls:passthrough");
    }
    format!(
        "{}#hls:v={}:a={}:profile={}:size={}x{}:fps={}:gop={}:vb={}:ab={}:preset={}",
        stream_id,
        request.video_codec.as_deref().unwrap_or("copy"),
        request.audio_codec.as_deref().unwrap_or("copy"),
        request.profile.as_deref().unwrap_or("-"),
        request
            .width
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string()),
        request
            .height
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string()),
        request
            .fps
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string()),
        request
            .gop
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string()),
        request.video_bitrate.as_deref().unwrap_or("-"),
        request.audio_bitrate.as_deref().unwrap_or("-"),
        request.preset.as_deref().unwrap_or("-")
    )
}

fn internal_error(error: anyhow::Error) -> (StatusCode, String) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("prepare HLS stream failed: {error}"),
    )
}

#[cfg(test)]
mod tests {
    use super::{hls_transcode_request, parse_hls_path, HlsRequestKind};
    use crate::media::{
        MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, AUDIO_TRACK_ID, VIDEO_TRACK_ID,
    };
    use crate::utils::config::HlsConfig;

    #[test]
    fn parses_playlist_path_with_prefix() {
        let config = HlsConfig {
            path_prefix: "/hls".to_string(),
            ..HlsConfig::default()
        };
        let request = parse_hls_path(&config, "hls/live/test/index.m3u8").expect("parse");

        assert_eq!(request.stream_id, "live/test");
        assert!(matches!(request.kind, HlsRequestKind::Playlist));
    }

    #[test]
    fn parses_playlist_path_without_index() {
        let config = HlsConfig {
            path_prefix: "/hls".to_string(),
            ..HlsConfig::default()
        };
        let request = parse_hls_path(&config, "hls/live/test").expect("parse");

        assert_eq!(request.stream_id, "live/test");
        assert!(matches!(request.kind, HlsRequestKind::Playlist));
    }

    #[test]
    fn parses_playlist_path_with_m3u8_suffix() {
        let config = HlsConfig {
            path_prefix: "/hls".to_string(),
            ..HlsConfig::default()
        };
        let request = parse_hls_path(&config, "hls/live/test.m3u8").expect("parse");

        assert_eq!(request.stream_id, "live/test");
        assert!(matches!(request.kind, HlsRequestKind::Playlist));
    }

    #[test]
    fn parses_segment_path_with_nested_stream() {
        let config = HlsConfig {
            path_prefix: "/hls".to_string(),
            ..HlsConfig::default()
        };
        let request = parse_hls_path(&config, "/hls/live/camera/000123.ts").expect("parse segment");

        assert_eq!(request.stream_id, "live/camera");
        assert!(matches!(request.kind, HlsRequestKind::Segment(123)));
    }

    #[test]
    fn parses_vod_static_segment_path() {
        let config = HlsConfig {
            path_prefix: "/hls".to_string(),
            ..HlsConfig::default()
        };
        let request =
            parse_hls_path(&config, "/hls/record/nested/clip/segment-000001.ts").expect("parse");

        assert_eq!(request.stream_id, "record/nested/clip");
        assert!(matches!(
            request.kind,
            HlsRequestKind::StaticFile(ref file_name) if file_name == "segment-000001.ts"
        ));
    }

    #[test]
    fn rewrites_vod_playlist_uris_under_hls_prefix() {
        let playlist = "#EXTM3U\n#EXTINF:4.000,\n/record/test/segment-000000.ts\n#EXTINF:4.000,\nsegment-000001.ts\n";

        let rewritten = super::rewrite_vod_playlist(playlist, "/hls/record/test");

        assert!(rewritten.contains("/hls/record/test/segment-000000.ts"));
        assert!(rewritten.contains("/hls/record/test/segment-000001.ts"));
    }

    #[test]
    fn hls_transcode_request_forces_hls_compatible_codecs() {
        let descriptor = descriptor(MediaCodec::Hevc, Some(MediaCodec::Opus));

        let request = hls_transcode_request(&descriptor, None).expect("request");

        assert_eq!(request.video_codec.as_deref(), Some("AVC/H.264"));
        assert_eq!(request.audio_codec.as_deref(), Some("AAC"));
    }

    #[test]
    fn hls_transcode_request_rejects_unsupported_target() {
        let descriptor = descriptor(MediaCodec::Avc, Some(MediaCodec::Aac));

        let error = hls_transcode_request(&descriptor, Some("vcodec=h265")).unwrap_err();

        assert_eq!(error.0, axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    fn descriptor(video_codec: MediaCodec, audio_codec: Option<MediaCodec>) -> StreamDescriptor {
        let mut tracks = vec![TrackDescriptor {
            track_id: VIDEO_TRACK_ID,
            kind: TrackKind::Video,
            codec: video_codec,
            clock_rate: 90_000,
            channels: None,
            width: Some(1280),
            height: Some(720),
            fps: Some(25),
            bitrate: None,
            decoder_config: Vec::new(),
        }];
        if let Some(codec) = audio_codec {
            tracks.push(TrackDescriptor {
                track_id: AUDIO_TRACK_ID,
                kind: TrackKind::Audio,
                codec,
                clock_rate: 48_000,
                channels: Some(2),
                width: None,
                height: None,
                fps: None,
                bitrate: None,
                decoder_config: Vec::new(),
            });
        }
        StreamDescriptor {
            stream_id: "live/test".to_string(),
            tracks,
            ..StreamDescriptor::default()
        }
    }
}
