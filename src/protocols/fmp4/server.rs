use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use std::io::SeekFrom;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::core::registry::{MediaInfo as RegistryMediaInfo, StreamRegistry, SubscriberInfo};
use crate::media::transcode::{self, TranscodeKey, TranscodeRequest};
use crate::media::{
    get_media_stream_hub, MediaCodec, MediaEvent, MediaStreamHub, StreamDescriptor,
};
use crate::protocols::fmp4::writer::Fmp4Muxer;
use crate::protocols::vod::vod::{
    find_vod_asset, normalize_app_name, VodAssetRecord, VodDeliveryMode, VodOutputKind,
    VodPackagingStatus,
};
use crate::utils::config::{Fmp4Config, VodConfig};

const FMP4_TRANSCODE_DESCRIPTOR_TIMEOUT: Duration = Duration::from_secs(5);
const FMP4_VOD_CHUNK_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct Fmp4Request {
    pub stream_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ByteRange {
    start: u64,
    end: u64,
}

impl ByteRange {
    fn len(self) -> u64 {
        self.end.saturating_sub(self.start).saturating_add(1)
    }
}

#[derive(Debug)]
struct PreparedFmp4Stream {
    hub: Arc<MediaStreamHub>,
    stream_id: String,
    transcode_key: Option<TranscodeKey>,
    video_codec: Option<String>,
    audio_codec: Option<String>,
}

pub async fn serve_fmp4_path(
    config: &Fmp4Config,
    vod_configs: &[VodConfig],
    peer_addr: Option<SocketAddr>,
    raw_path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let request = parse_fmp4_path(config, raw_path)?;
    if let Some(vod_config) = vod_config_for_stream(vod_configs, &request.stream_id) {
        return serve_fmp4_vod_path(vod_config, peer_addr, &request, headers).await;
    }
    let prepared = prepare_fmp4_stream(&request.stream_id, query).await?;
    Ok(stream_live_fmp4(prepared, peer_addr))
}

pub fn path_matches_prefix(config: &Fmp4Config, raw_path: &str) -> bool {
    let prefix = config.path_prefix.trim_matches('/');
    if prefix.is_empty() {
        return true;
    }
    let path = raw_path.trim_start_matches('/');
    path == prefix || path.starts_with(&format!("{prefix}/"))
}

async fn serve_fmp4_vod_path(
    vod_config: &VodConfig,
    peer_addr: Option<SocketAddr>,
    request: &Fmp4Request,
    headers: &HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let (app, stream_name) = split_stream_id(&request.stream_id).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "fMP4 VOD path must include app and stream".to_string(),
        )
    })?;
    let asset = find_vod_asset(vod_config, app, stream_name).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("fMP4 VOD asset not found for {}", request.stream_id),
        )
    })?;
    ensure_vod_ready(&asset)?;
    let artifact_path = fmp4_vod_artifact_path(&asset)?;
    let file_size = tokio::fs::metadata(&artifact_path)
        .await
        .map_err(|error| {
            (
                StatusCode::NOT_FOUND,
                format!("read fMP4 VOD metadata failed: {error}"),
            )
        })?
        .len();
    let selected_range = parse_range_header(headers, file_size)?;
    let (status, start, bytes_to_send, content_range) =
        vod_response_range(selected_range, file_size);
    let subscriber_id = peer_addr.and_then(|addr| touch_vod_subscriber(&asset, addr));
    Ok(stream_vod_file_response(
        asset.stream_id.clone(),
        subscriber_id,
        artifact_path,
        status,
        start,
        bytes_to_send,
        content_range,
    ))
}

fn stream_vod_file_response(
    stream_id: String,
    subscriber_id: Option<String>,
    artifact_path: PathBuf,
    status: StatusCode,
    start: u64,
    bytes_to_send: u64,
    content_range: Option<String>,
) -> Response {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    tokio::spawn(async move {
        stream_vod_file_task(
            stream_id,
            subscriber_id,
            artifact_path,
            start,
            bytes_to_send,
            tx,
        )
        .await;
    });

    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"))
        .header(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=3600"),
        )
        .header(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"))
        .header(header::CONTENT_LENGTH, bytes_to_send.to_string());
    if let Some(content_range) = content_range {
        builder = builder.header(header::CONTENT_RANGE, content_range);
    }
    builder
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn stream_vod_file_task(
    stream_id: String,
    subscriber_id: Option<String>,
    artifact_path: PathBuf,
    start: u64,
    mut bytes_left: u64,
    tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
) {
    let result = async {
        let mut file = tokio::fs::File::open(&artifact_path).await?;
        if start > 0 {
            file.seek(SeekFrom::Start(start)).await?;
        }
        let mut buffer = vec![0u8; FMP4_VOD_CHUNK_SIZE];
        while bytes_left > 0 {
            let read_len = buffer.len().min(bytes_left as usize);
            let n = file.read(&mut buffer[..read_len]).await?;
            if n == 0 {
                break;
            }
            let chunk = Bytes::copy_from_slice(&buffer[..n]);
            if tx.send(Ok(chunk)).await.is_err() {
                return Ok::<(), std::io::Error>(());
            }
            add_fmp4_bytes(&stream_id, subscriber_id.as_deref(), n as u64);
            bytes_left = bytes_left.saturating_sub(n as u64);
        }
        Ok::<(), std::io::Error>(())
    }
    .await;

    if let Err(error) = result {
        let _ = tx.send(Err(error)).await;
    }
    if let Some(subscriber_id) = subscriber_id.as_deref() {
        StreamRegistry::global()
            .write()
            .unsubscribe(&stream_id, Some(subscriber_id));
    }
}

fn vod_response_range(
    selected_range: Option<ByteRange>,
    file_size: u64,
) -> (StatusCode, u64, u64, Option<String>) {
    if file_size == 0 {
        return (StatusCode::OK, 0, 0, None);
    }
    match selected_range {
        Some(range) => (
            StatusCode::PARTIAL_CONTENT,
            range.start,
            range.len(),
            Some(format!("bytes {}-{}/{}", range.start, range.end, file_size)),
        ),
        None => (StatusCode::OK, 0, file_size, None),
    }
}

fn parse_range_header(
    headers: &HeaderMap,
    file_size: u64,
) -> Result<Option<ByteRange>, (StatusCode, String)> {
    let Some(value) = headers.get(header::RANGE) else {
        return Ok(None);
    };
    let value = value.to_str().map_err(|_| {
        (
            StatusCode::RANGE_NOT_SATISFIABLE,
            "invalid Range header".to_string(),
        )
    })?;
    parse_range_value(value, file_size).map(Some)
}

fn parse_range_value(value: &str, file_size: u64) -> Result<ByteRange, (StatusCode, String)> {
    let spec = value.trim().strip_prefix("bytes=").ok_or_else(|| {
        (
            StatusCode::RANGE_NOT_SATISFIABLE,
            "Range must use bytes unit".to_string(),
        )
    })?;
    if spec.contains(',') || spec.is_empty() {
        return Err((
            StatusCode::RANGE_NOT_SATISFIABLE,
            "multiple or empty ranges are not supported".to_string(),
        ));
    }
    let (start, end) = spec.split_once('-').ok_or_else(|| {
        (
            StatusCode::RANGE_NOT_SATISFIABLE,
            "invalid byte range".to_string(),
        )
    })?;
    if file_size == 0 {
        return Err((
            StatusCode::RANGE_NOT_SATISFIABLE,
            "empty file has no satisfiable range".to_string(),
        ));
    }

    if start.is_empty() {
        let suffix_len = end.parse::<u64>().map_err(range_parse_error)?;
        if suffix_len == 0 {
            return Err((
                StatusCode::RANGE_NOT_SATISFIABLE,
                "invalid byte range".to_string(),
            ));
        }
        let start = file_size.saturating_sub(suffix_len);
        return Ok(ByteRange {
            start,
            end: file_size - 1,
        });
    }

    let start = start.parse::<u64>().map_err(range_parse_error)?;
    if start >= file_size {
        return Err((
            StatusCode::RANGE_NOT_SATISFIABLE,
            "range start is outside file".to_string(),
        ));
    }
    let end = if end.is_empty() {
        file_size - 1
    } else {
        end.parse::<u64>()
            .map_err(range_parse_error)?
            .min(file_size - 1)
    };
    if end < start {
        return Err((
            StatusCode::RANGE_NOT_SATISFIABLE,
            "range end is before start".to_string(),
        ));
    }
    Ok(ByteRange { start, end })
}

fn range_parse_error(_: std::num::ParseIntError) -> (StatusCode, String) {
    (
        StatusCode::RANGE_NOT_SATISFIABLE,
        "invalid byte range".to_string(),
    )
}

fn parse_fmp4_path(
    config: &Fmp4Config,
    raw_path: &str,
) -> Result<Fmp4Request, (StatusCode, String)> {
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
        return Err((StatusCode::BAD_REQUEST, "invalid fMP4 path".to_string()));
    }
    if !path
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '_' | '-' | '.'))
    {
        return Err((StatusCode::BAD_REQUEST, "invalid stream id".to_string()));
    }
    let stream_id = path
        .strip_suffix(".mp4")
        .unwrap_or(path)
        .trim_matches('/')
        .to_string();
    if stream_id.is_empty() || stream_id.split('/').any(str::is_empty) {
        return Err((StatusCode::BAD_REQUEST, "invalid stream id".to_string()));
    }
    Ok(Fmp4Request { stream_id })
}

async fn prepare_fmp4_stream(
    stream_id: &str,
    query: Option<&str>,
) -> Result<PreparedFmp4Stream, (StatusCode, String)> {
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
    let transcode_request = fmp4_transcode_request(&source_descriptor, query)?;
    let requested_video_codec = transcode_request.video_codec.clone();
    let requested_audio_codec = transcode_request.audio_codec.clone();

    if !transcode::request_needs_transcode(&source_descriptor, &transcode_request) {
        if !descriptor_is_fmp4_compatible(&source_descriptor) {
            return Err((
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "source stream is not fMP4 compatible".to_string(),
            ));
        }
        return Ok(PreparedFmp4Stream {
            hub: source_hub,
            stream_id: stream_id.to_string(),
            transcode_key: None,
            video_codec: requested_video_codec,
            audio_codec: requested_audio_codec,
        });
    }

    let transcoded = transcode::get_or_create_transcoded_stream(stream_id, transcode_request)
        .map_err(|error| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("prepare fMP4 transcode failed: {error}"),
            )
        })?;
    let descriptor =
        transcode::wait_for_descriptor(&transcoded.hub, FMP4_TRANSCODE_DESCRIPTOR_TIMEOUT)
            .await
            .map_err(|error| {
                transcode::release_transcoded_stream(&transcoded.key);
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("wait for fMP4 transcode descriptor failed: {error}"),
                )
            })?;
    if !descriptor_is_fmp4_compatible(&descriptor) {
        transcode::release_transcoded_stream(&transcoded.key);
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "transcoded stream is not fMP4 compatible".to_string(),
        ));
    }

    Ok(PreparedFmp4Stream {
        hub: transcoded.hub,
        stream_id: stream_id.to_string(),
        transcode_key: Some(transcoded.key),
        video_codec: requested_video_codec,
        audio_codec: requested_audio_codec,
    })
}

fn stream_live_fmp4(prepared: PreparedFmp4Stream, peer_addr: Option<SocketAddr>) -> Response {
    let subscriber_id = peer_addr.and_then(|addr| {
        touch_live_subscriber(
            &prepared.stream_id,
            addr,
            prepared.video_codec.clone(),
            prepared.audio_codec.clone(),
        )
    });
    let stream_id = prepared.stream_id.clone();
    let transcode_key = prepared.transcode_key.clone();
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(128);
    tokio::spawn(async move {
        stream_live_task(
            prepared.hub,
            stream_id.clone(),
            subscriber_id.clone(),
            transcode_key,
            tx,
        )
        .await;
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"))
        .header(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, no-store, must-revalidate"),
        )
        .header(header::CONNECTION, HeaderValue::from_static("keep-alive"))
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn stream_live_task(
    hub: Arc<MediaStreamHub>,
    stream_id: String,
    subscriber_id: Option<String>,
    transcode_key: Option<TranscodeKey>,
    tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
) {
    let snapshot = hub.snapshot();
    let Some(mut descriptor) = snapshot.descriptor else {
        cleanup_live_subscriber(&stream_id, subscriber_id.as_deref(), transcode_key.as_ref());
        return;
    };
    let mut muxer = match Fmp4Muxer::new(&descriptor) {
        Ok(muxer) => muxer,
        Err(error) => {
            tracing::warn!(%stream_id, %error, "create fMP4 muxer failed");
            cleanup_live_subscriber(&stream_id, subscriber_id.as_deref(), transcode_key.as_ref());
            return;
        }
    };
    match muxer.init_segment(&descriptor) {
        Ok(init) => {
            if !send_chunk(&tx, &stream_id, subscriber_id.as_deref(), init).await {
                cleanup_live_subscriber(
                    &stream_id,
                    subscriber_id.as_deref(),
                    transcode_key.as_ref(),
                );
                return;
            }
        }
        Err(error) => {
            tracing::warn!(%stream_id, %error, "write fMP4 init segment failed");
            cleanup_live_subscriber(&stream_id, subscriber_id.as_deref(), transcode_key.as_ref());
            return;
        }
    }
    for frame in snapshot.frames {
        if !send_fmp4_frame(
            &mut muxer,
            &descriptor,
            &frame,
            &tx,
            &stream_id,
            subscriber_id.as_deref(),
        )
        .await
        {
            cleanup_live_subscriber(&stream_id, subscriber_id.as_deref(), transcode_key.as_ref());
            return;
        }
    }

    let mut receiver = hub.subscribe();
    loop {
        match receiver.recv().await {
            Ok(MediaEvent::Descriptor(next_descriptor)) => {
                descriptor = next_descriptor;
                muxer = match Fmp4Muxer::new(&descriptor) {
                    Ok(muxer) => muxer,
                    Err(error) => {
                        tracing::warn!(%stream_id, %error, "recreate fMP4 muxer failed");
                        break;
                    }
                };
                match muxer.init_segment(&descriptor) {
                    Ok(init) => {
                        if !send_chunk(&tx, &stream_id, subscriber_id.as_deref(), init).await {
                            break;
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%stream_id, %error, "rewrite fMP4 init segment failed");
                        break;
                    }
                }
            }
            Ok(MediaEvent::Frame(frame)) => {
                if !send_fmp4_frame(
                    &mut muxer,
                    &descriptor,
                    &frame,
                    &tx,
                    &stream_id,
                    subscriber_id.as_deref(),
                )
                .await
                {
                    break;
                }
            }
            Ok(MediaEvent::Closed) | Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                break;
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                tracing::warn!(
                    stream_id = %stream_id,
                    skipped,
                    "fMP4 live subscriber lagged behind media hub"
                );
            }
        }
    }
    cleanup_live_subscriber(&stream_id, subscriber_id.as_deref(), transcode_key.as_ref());
}

async fn send_fmp4_frame(
    muxer: &mut Fmp4Muxer,
    descriptor: &StreamDescriptor,
    frame: &crate::media::EncodedFrame,
    tx: &mpsc::Sender<Result<Bytes, std::io::Error>>,
    stream_id: &str,
    subscriber_id: Option<&str>,
) -> bool {
    match muxer.write_frame(descriptor, frame) {
        Ok(Some(chunk)) => send_chunk(tx, stream_id, subscriber_id, chunk).await,
        Ok(None) => true,
        Err(error) => {
            tracing::warn!(%stream_id, %error, "write fMP4 frame failed");
            true
        }
    }
}

async fn send_chunk(
    tx: &mpsc::Sender<Result<Bytes, std::io::Error>>,
    stream_id: &str,
    subscriber_id: Option<&str>,
    chunk: Vec<u8>,
) -> bool {
    if chunk.is_empty() {
        return true;
    }
    let len = chunk.len() as u64;
    if tx.send(Ok(Bytes::from(chunk))).await.is_err() {
        return false;
    }
    add_fmp4_bytes(stream_id, subscriber_id, len);
    true
}

fn fmp4_transcode_request(
    descriptor: &StreamDescriptor,
    query: Option<&str>,
) -> Result<TranscodeRequest, (StatusCode, String)> {
    let mut request = TranscodeRequest::from_query(query);
    if let Some(codec) = request.video_codec.as_deref() {
        if !matches!(codec, "AVC/H.264") {
            return Err((
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "fMP4 currently supports H.264 video output only".to_string(),
            ));
        }
    }
    if let Some(codec) = request.audio_codec.as_deref() {
        if !matches!(codec, "AAC") {
            return Err((
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "fMP4 currently supports AAC audio output only".to_string(),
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

fn descriptor_is_fmp4_compatible(descriptor: &StreamDescriptor) -> bool {
    descriptor
        .video()
        .is_some_and(|track| matches!(track.codec, MediaCodec::Avc | MediaCodec::H264))
        && descriptor
            .audio()
            .is_none_or(|track| track.codec == MediaCodec::Aac)
}

fn ensure_vod_ready(asset: &VodAssetRecord) -> Result<(), (StatusCode, String)> {
    if asset.playback.fmp4_mode == VodDeliveryMode::Static
        && asset
            .static_artifacts
            .iter()
            .any(|artifact| artifact.kind == VodOutputKind::Fmp4 && artifact.ready)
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
            "fMP4 VOD package is not ready for {}: {:?}",
            asset.stream_id, asset.packaging_status
        ),
    ))
}

fn fmp4_vod_artifact_path(asset: &VodAssetRecord) -> Result<PathBuf, (StatusCode, String)> {
    asset
        .static_artifacts
        .iter()
        .find(|artifact| artifact.kind == VodOutputKind::Fmp4 && artifact.ready)
        .map(|artifact| PathBuf::from(&artifact.filesystem_path))
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("fMP4 VOD artifact not found for {}", asset.stream_id),
            )
        })
}

fn touch_live_subscriber(
    stream_id: &str,
    peer_addr: SocketAddr,
    video_codec: Option<String>,
    audio_codec: Option<String>,
) -> Option<String> {
    let app = stream_id.split_once('/').map(|(app, _)| app);
    let subscriber = SubscriberInfo::new("fmp4", stream_id, app, 0, Some(peer_addr))
        .with_transport("http")
        .with_requested_codecs(video_codec, audio_codec);
    let subscriber_id = subscriber.id.clone();
    StreamRegistry::global()
        .write()
        .subscribe(stream_id, subscriber)
        .is_some()
        .then_some(subscriber_id)
}

fn touch_vod_subscriber(asset: &VodAssetRecord, peer_addr: SocketAddr) -> Option<String> {
    let app = asset.stream_id.split_once('/').map(|(app, _)| app);
    {
        let mut registry = StreamRegistry::global().write();
        registry.register_vod(
            asset.stream_id.clone(),
            asset.source_path.clone(),
            asset.duration_ms,
            "fmp4",
        );
        registry.update_media_info(&asset.stream_id, registry_media_info_from_vod(asset));
    }
    let subscriber = SubscriberInfo::new("fmp4", &asset.stream_id, app, 0, Some(peer_addr))
        .with_transport("http");
    let subscriber_id = subscriber.id.clone();
    StreamRegistry::global()
        .write()
        .subscribe(&asset.stream_id, subscriber)
        .is_some()
        .then_some(subscriber_id)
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

fn add_fmp4_bytes(stream_id: &str, subscriber_id: Option<&str>, bytes: u64) {
    StreamRegistry::global()
        .write()
        .add_subscriber_bytes(stream_id, subscriber_id, bytes);
}

fn cleanup_live_subscriber(
    stream_id: &str,
    subscriber_id: Option<&str>,
    transcode_key: Option<&TranscodeKey>,
) {
    if let Some(subscriber_id) = subscriber_id {
        StreamRegistry::global()
            .write()
            .unsubscribe(stream_id, Some(subscriber_id));
    }
    if let Some(key) = transcode_key {
        transcode::release_transcoded_stream(key);
    }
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

#[cfg(test)]
mod tests {
    use super::{fmp4_transcode_request, parse_fmp4_path, parse_range_value};
    use crate::media::{
        MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, AUDIO_TRACK_ID, VIDEO_TRACK_ID,
    };
    use crate::utils::config::Fmp4Config;

    #[test]
    fn parses_fmp4_path_with_suffix() {
        let config = Fmp4Config {
            path_prefix: "/fmp4".to_string(),
            ..Fmp4Config::default()
        };
        let request = parse_fmp4_path(&config, "/fmp4/live/test.mp4").expect("parse");

        assert_eq!(request.stream_id, "live/test");
    }

    #[test]
    fn parses_fmp4_path_without_suffix() {
        let config = Fmp4Config {
            path_prefix: "/fmp4".to_string(),
            ..Fmp4Config::default()
        };
        let request = parse_fmp4_path(&config, "fmp4/live/camera").expect("parse");

        assert_eq!(request.stream_id, "live/camera");
    }

    #[test]
    fn fmp4_transcode_request_forces_compatible_codecs() {
        let descriptor = descriptor(MediaCodec::Hevc, Some(MediaCodec::Opus));

        let request = fmp4_transcode_request(&descriptor, None).expect("request");

        assert_eq!(request.video_codec.as_deref(), Some("AVC/H.264"));
        assert_eq!(request.audio_codec.as_deref(), Some("AAC"));
    }

    #[test]
    fn fmp4_transcode_request_rejects_unsupported_target() {
        let descriptor = descriptor(MediaCodec::Avc, Some(MediaCodec::Aac));

        let error = fmp4_transcode_request(&descriptor, Some("vcodec=h265")).unwrap_err();

        assert_eq!(error.0, axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    #[test]
    fn parses_fmp4_vod_range() {
        let range = parse_range_value("bytes=10-19", 100).expect("range");

        assert_eq!(range.start, 10);
        assert_eq!(range.end, 19);
        assert_eq!(range.len(), 10);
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
            decoder_config: vec![
                1, 100, 0, 31, 0xff, 0xe1, 0, 4, 0x67, 0x64, 0, 31, 1, 0, 4, 0x68, 0xeb, 0xe3, 0xcb,
            ],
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
                decoder_config: vec![0x11, 0x90],
            });
        }
        StreamDescriptor {
            stream_id: "live/test".to_string(),
            tracks,
            ..StreamDescriptor::default()
        }
    }
}
