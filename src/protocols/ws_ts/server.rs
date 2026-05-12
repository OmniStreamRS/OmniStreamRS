use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::Response;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::AsyncReadExt;

use crate::core::registry::{MediaInfo as RegistryMediaInfo, StreamRegistry, SubscriberInfo};
use crate::media::transcode;
use crate::media::{EncodedFrame, MediaEvent, StreamDescriptor, TrackKind};
use crate::protocols::hls::mpegts::TsMuxer;
use crate::protocols::ts::server::{parse_ts_path, prepare_ts_stream, PreparedTsStream, TsRequest};
use crate::protocols::vod::vod::{
    find_vod_asset, normalize_app_name, VodAssetRecord, VodDeliveryMode, VodOutputKind,
    VodPackagingStatus,
};
use crate::utils::config::{TsConfig, VodConfig, WsTsConfig};

const WS_TS_VOD_CHUNK_SIZE: usize = 64 * 1024;

pub async fn serve_ws_ts_path(
    config: &WsTsConfig,
    vod_configs: &[VodConfig],
    peer_addr: Option<SocketAddr>,
    raw_path: &str,
    query: Option<&str>,
    ws: WebSocketUpgrade,
) -> Result<Response, (StatusCode, String)> {
    let request = parse_ws_ts_path(config, raw_path)?;
    if let Some(vod_config) = vod_config_for_stream(vod_configs, &request.stream_id) {
        let prepared = prepare_ws_ts_vod(vod_config, &request.stream_id).await?;
        return Ok(ws.on_upgrade(move |socket| run_ws_ts_vod_session(socket, prepared, peer_addr)));
    }
    let prepared = prepare_ts_stream(&request.stream_id, query).await?;
    let config = config.clone();
    Ok(ws.on_upgrade(move |socket| run_ws_ts_session(socket, config, prepared, peer_addr)))
}

pub fn path_matches_prefix(config: &WsTsConfig, raw_path: &str) -> bool {
    let prefix = config.path_prefix.trim_matches('/');
    if prefix.is_empty() {
        return true;
    }
    let path = raw_path.trim_start_matches('/');
    path == prefix || path.starts_with(&format!("{prefix}/"))
}

fn parse_ws_ts_path(
    config: &WsTsConfig,
    raw_path: &str,
) -> Result<TsRequest, (StatusCode, String)> {
    let ts_config = TsConfig {
        enable: config.enable,
        port: config.port,
        path_prefix: config.path_prefix.clone(),
        subscriber_timeout_ms: config.subscriber_timeout_ms,
    };
    parse_ts_path(&ts_config, raw_path)
}

#[derive(Debug, Clone)]
struct PreparedWsTsVod {
    stream_id: String,
    source_path: String,
    duration_ms: Option<u32>,
    media_info: RegistryMediaInfo,
    artifact_path: PathBuf,
}

async fn prepare_ws_ts_vod(
    vod_config: &VodConfig,
    stream_id: &str,
) -> Result<PreparedWsTsVod, (StatusCode, String)> {
    let (app, stream_name) = split_stream_id(stream_id).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "WebSocket-TS VOD path must include app and stream".to_string(),
        )
    })?;
    let asset = find_vod_asset(vod_config, app, stream_name).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("WebSocket-TS VOD asset not found for {stream_id}"),
        )
    })?;
    ensure_vod_ready(&asset)?;
    let artifact_path = ts_vod_artifact_path(&asset)?;
    Ok(PreparedWsTsVod {
        stream_id: asset.stream_id.clone(),
        source_path: asset.source_path.clone(),
        duration_ms: asset.duration_ms,
        media_info: registry_media_info_from_vod(&asset),
        artifact_path,
    })
}

async fn run_ws_ts_vod_session(
    mut socket: WebSocket,
    prepared: PreparedWsTsVod,
    peer_addr: Option<SocketAddr>,
) {
    let subscriber_id = peer_addr.and_then(|addr| touch_ws_ts_vod_subscriber(&prepared, addr));
    let result = async {
        let mut file = tokio::fs::File::open(&prepared.artifact_path).await?;
        let mut buffer = vec![0u8; WS_TS_VOD_CHUNK_SIZE];
        loop {
            let n = file.read(&mut buffer).await?;
            if n == 0 {
                break;
            }
            if !send_binary(
                &mut socket,
                &prepared.stream_id,
                subscriber_id.as_deref(),
                buffer[..n].to_vec(),
            )
            .await
            {
                return Ok::<(), std::io::Error>(());
            }
        }
        let _ = socket.send(Message::Close(None)).await;
        Ok::<(), std::io::Error>(())
    }
    .await;

    if let Err(error) = result {
        tracing::warn!(
            stream_id = %prepared.stream_id,
            %error,
            "WebSocket-TS VOD streaming failed"
        );
    }
    cleanup_ws_ts_subscriber(&prepared.stream_id, subscriber_id.as_deref(), None);
}

async fn run_ws_ts_session(
    mut socket: WebSocket,
    config: WsTsConfig,
    prepared: PreparedTsStream,
    peer_addr: Option<SocketAddr>,
) {
    let stream_id = prepared.stream_id.clone();
    let subscriber_id = peer_addr.and_then(|addr| {
        touch_ws_ts_subscriber(
            &stream_id,
            addr,
            prepared.video_codec.clone(),
            prepared.audio_codec.clone(),
        )
    });
    let mut receiver = prepared.hub.subscribe();
    let snapshot = prepared.hub.snapshot();
    let Some(mut descriptor) = snapshot.descriptor else {
        cleanup_ws_ts_subscriber(
            &stream_id,
            subscriber_id.as_deref(),
            prepared.transcode_key.as_ref(),
        );
        return;
    };
    let mut muxer = match TsMuxer::new(&descriptor) {
        Ok(muxer) => muxer,
        Err(error) => {
            tracing::warn!(%stream_id, %error, "create WebSocket-TS muxer failed");
            cleanup_ws_ts_subscriber(
                &stream_id,
                subscriber_id.as_deref(),
                prepared.transcode_key.as_ref(),
            );
            return;
        }
    };
    if !send_pat_pmt(
        &mut socket,
        &mut muxer,
        &descriptor,
        &stream_id,
        subscriber_id.as_deref(),
    )
    .await
    {
        cleanup_ws_ts_subscriber(
            &stream_id,
            subscriber_id.as_deref(),
            prepared.transcode_key.as_ref(),
        );
        return;
    }
    for frame in snapshot.frames {
        if !send_ts_frame(
            &mut socket,
            &mut muxer,
            &descriptor,
            &frame,
            &stream_id,
            subscriber_id.as_deref(),
        )
        .await
        {
            cleanup_ws_ts_subscriber(
                &stream_id,
                subscriber_id.as_deref(),
                prepared.transcode_key.as_ref(),
            );
            return;
        }
    }

    let mut ping = tokio::time::interval(Duration::from_millis(config.ping_interval_ms.max(1000)));
    loop {
        tokio::select! {
            _ = ping.tick() => {
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
            event = receiver.recv() => {
                match event {
                    Ok(MediaEvent::Descriptor(next_descriptor)) => {
                        descriptor = next_descriptor;
                        muxer = match TsMuxer::new(&descriptor) {
                            Ok(muxer) => muxer,
                            Err(error) => {
                                tracing::warn!(%stream_id, %error, "recreate WebSocket-TS muxer failed");
                                break;
                            }
                        };
                        if !send_pat_pmt(
                            &mut socket,
                            &mut muxer,
                            &descriptor,
                            &stream_id,
                            subscriber_id.as_deref(),
                        )
                        .await
                        {
                            break;
                        }
                    }
                    Ok(MediaEvent::Frame(frame)) => {
                        if !send_ts_frame(
                            &mut socket,
                            &mut muxer,
                            &descriptor,
                            &frame,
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
                            "WebSocket-TS subscriber lagged behind media hub"
                        );
                    }
                }
            }
        }
    }
    cleanup_ws_ts_subscriber(
        &stream_id,
        subscriber_id.as_deref(),
        prepared.transcode_key.as_ref(),
    );
}

async fn send_pat_pmt(
    socket: &mut WebSocket,
    muxer: &mut TsMuxer,
    descriptor: &StreamDescriptor,
    stream_id: &str,
    subscriber_id: Option<&str>,
) -> bool {
    let mut out = Vec::new();
    muxer.write_pat_pmt(&mut out, descriptor.audio().is_some());
    send_binary(socket, stream_id, subscriber_id, out).await
}

async fn send_ts_frame(
    socket: &mut WebSocket,
    muxer: &mut TsMuxer,
    descriptor: &StreamDescriptor,
    frame: &EncodedFrame,
    stream_id: &str,
    subscriber_id: Option<&str>,
) -> bool {
    let mut out = Vec::new();
    if descriptor
        .track(frame.track_id)
        .is_some_and(|track| track.kind == TrackKind::Video && frame.keyframe)
    {
        muxer.write_pat_pmt(&mut out, descriptor.audio().is_some());
    }
    match muxer.write_frame(descriptor, frame, &mut out) {
        Ok(true) => send_binary(socket, stream_id, subscriber_id, out).await,
        Ok(false) => true,
        Err(error) => {
            tracing::warn!(%stream_id, %error, "write WebSocket-TS frame failed");
            true
        }
    }
}

async fn send_binary(
    socket: &mut WebSocket,
    stream_id: &str,
    subscriber_id: Option<&str>,
    chunk: Vec<u8>,
) -> bool {
    if chunk.is_empty() {
        return true;
    }
    let len = chunk.len() as u64;
    if socket
        .send(Message::Binary(Bytes::from(chunk)))
        .await
        .is_err()
    {
        return false;
    }
    StreamRegistry::global()
        .write()
        .add_subscriber_bytes(stream_id, subscriber_id, len);
    true
}

fn touch_ws_ts_subscriber(
    stream_id: &str,
    peer_addr: SocketAddr,
    video_codec: Option<String>,
    audio_codec: Option<String>,
) -> Option<String> {
    let app = stream_id.split_once('/').map(|(app, _)| app);
    let subscriber = SubscriberInfo::new("ws-ts", stream_id, app, 0, Some(peer_addr))
        .with_transport("websocket")
        .with_requested_codecs(video_codec, audio_codec);
    let subscriber_id = subscriber.id.clone();
    StreamRegistry::global()
        .write()
        .subscribe(stream_id, subscriber)
        .is_some()
        .then_some(subscriber_id)
}

fn touch_ws_ts_vod_subscriber(prepared: &PreparedWsTsVod, peer_addr: SocketAddr) -> Option<String> {
    let app = prepared.stream_id.split_once('/').map(|(app, _)| app);
    {
        let mut registry = StreamRegistry::global().write();
        registry.register_vod(
            prepared.stream_id.clone(),
            prepared.source_path.clone(),
            prepared.duration_ms,
            "ws-ts",
        );
        registry.update_media_info(&prepared.stream_id, prepared.media_info.clone());
    }
    let subscriber = SubscriberInfo::new("ws-ts", &prepared.stream_id, app, 0, Some(peer_addr))
        .with_transport("websocket");
    let subscriber_id = subscriber.id.clone();
    StreamRegistry::global()
        .write()
        .subscribe(&prepared.stream_id, subscriber)
        .is_some()
        .then_some(subscriber_id)
}

fn cleanup_ws_ts_subscriber(
    stream_id: &str,
    subscriber_id: Option<&str>,
    transcode_key: Option<&transcode::TranscodeKey>,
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

fn ensure_vod_ready(asset: &VodAssetRecord) -> Result<(), (StatusCode, String)> {
    if asset.playback.ts_mode == VodDeliveryMode::Static
        && asset
            .static_artifacts
            .iter()
            .any(|artifact| artifact.kind == VodOutputKind::Ts && artifact.ready)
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
            "WebSocket-TS VOD package is not ready for {}: {:?}",
            asset.stream_id, asset.packaging_status
        ),
    ))
}

fn ts_vod_artifact_path(asset: &VodAssetRecord) -> Result<PathBuf, (StatusCode, String)> {
    asset
        .static_artifacts
        .iter()
        .find(|artifact| artifact.kind == VodOutputKind::Ts && artifact.ready)
        .map(|artifact| PathBuf::from(&artifact.filesystem_path))
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("TS VOD artifact not found for {}", asset.stream_id),
            )
        })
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
    use super::{parse_ws_ts_path, path_matches_prefix, vod_config_for_stream};
    use crate::utils::config::{VodConfig, WsTsConfig};

    #[test]
    fn parses_ws_ts_path() {
        let config = WsTsConfig {
            path_prefix: "/ws-ts".to_string(),
            ..WsTsConfig::default()
        };

        let request = parse_ws_ts_path(&config, "/ws-ts/live/test.ts").expect("parse");

        assert_eq!(request.stream_id, "live/test");
    }

    #[test]
    fn matches_ws_ts_prefix() {
        let config = WsTsConfig {
            path_prefix: "/ws-ts".to_string(),
            ..WsTsConfig::default()
        };

        assert!(path_matches_prefix(&config, "ws-ts/live/test.ts"));
        assert!(!path_matches_prefix(&config, "ts/live/test.ts"));
    }

    #[test]
    fn detects_vod_app_for_ws_ts_path() {
        let vod = VodConfig {
            enable: true,
            app: "record".to_string(),
            ..VodConfig::default()
        };
        let configs = [vod];

        let matched = vod_config_for_stream(&configs, "record/test").expect("vod");

        assert_eq!(matched.app, "record");
    }
}
