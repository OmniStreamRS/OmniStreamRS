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
use crate::media::MediaEvent;
use crate::protocols::flv::server::{parse_flv_path, prepare_flv_stream, PreparedFlvStream};
use crate::protocols::flv::writer::{encode_bootstrap, encode_frame, FLV_HEADER};
use crate::protocols::vod::vod::{
    find_vod_asset, flv_vod_seek_offsets, load_flv_vod_index, normalize_app_name,
    write_flv_vod_index, VodAssetRecord, VodDeliveryMode, VodOutputKind, VodPackagingStatus,
};
use crate::utils::config::{FlvConfig, VodConfig, WsFlvConfig};

const WS_FLV_VOD_CHUNK_SIZE: usize = 64 * 1024;

pub async fn serve_ws_flv_path(
    config: &WsFlvConfig,
    vod_configs: &[VodConfig],
    peer_addr: Option<SocketAddr>,
    raw_path: &str,
    query: Option<&str>,
    ws: WebSocketUpgrade,
) -> Result<Response, (StatusCode, String)> {
    let request = parse_ws_flv_path(config, raw_path)?;
    if let Some(vod_config) = vod_config_for_stream(vod_configs, &request.stream_id) {
        let prepared = prepare_ws_flv_vod(vod_config, &request.stream_id, query).await?;
        return Ok(ws.on_upgrade(move |socket| run_ws_flv_vod_session(socket, prepared, peer_addr)));
    }
    let prepared = prepare_flv_stream(&request.stream_id, query).await?;
    let config = config.clone();
    Ok(ws.on_upgrade(move |socket| run_ws_flv_session(socket, config, prepared, peer_addr)))
}

pub fn path_matches_prefix(config: &WsFlvConfig, raw_path: &str) -> bool {
    let prefix = config.path_prefix.trim_matches('/');
    if prefix.is_empty() {
        return true;
    }
    let path = raw_path.trim_start_matches('/');
    path == prefix || path.starts_with(&format!("{prefix}/"))
}

fn parse_ws_flv_path(
    config: &WsFlvConfig,
    raw_path: &str,
) -> Result<crate::protocols::flv::server::FlvRequest, (StatusCode, String)> {
    let flv_config = FlvConfig {
        enable: config.enable,
        port: config.port,
        path_prefix: config.path_prefix.clone(),
        subscriber_timeout_ms: config.subscriber_timeout_ms,
    };
    parse_flv_path(&flv_config, raw_path)
}

#[derive(Debug, Clone)]
struct PreparedWsFlvVod {
    stream_id: String,
    source_path: String,
    duration_ms: Option<u32>,
    media_info: RegistryMediaInfo,
    artifact_path: PathBuf,
    prelude_end_offset: u64,
    start_offset: u64,
}

async fn prepare_ws_flv_vod(
    vod_config: &VodConfig,
    stream_id: &str,
    query: Option<&str>,
) -> Result<PreparedWsFlvVod, (StatusCode, String)> {
    let (app, stream_name) = split_stream_id(stream_id).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "WebSocket-FLV VOD path must include app and stream".to_string(),
        )
    })?;
    let asset = find_vod_asset(vod_config, app, stream_name).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("WebSocket-FLV VOD asset not found for {stream_id}"),
        )
    })?;
    ensure_vod_ready(&asset)?;
    let artifact_path = flv_vod_artifact_path(&asset)?;
    let start_ms = vod_start_ms_from_query(query);
    let (prelude_end_offset, start_offset) = if let Some(start_ms) = start_ms {
        let index = match load_flv_vod_index(&artifact_path) {
            Some(index) => index,
            None => write_flv_vod_index(&artifact_path).await.map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("build WebSocket-FLV VOD index failed: {error}"),
                )
            })?,
        };
        flv_vod_seek_offsets(&index, start_ms).unwrap_or((0, 0))
    } else {
        (0, 0)
    };
    Ok(PreparedWsFlvVod {
        stream_id: asset.stream_id.clone(),
        source_path: asset.source_path.clone(),
        duration_ms: asset.duration_ms,
        media_info: registry_media_info_from_vod(&asset),
        artifact_path,
        prelude_end_offset,
        start_offset,
    })
}

async fn run_ws_flv_vod_session(
    mut socket: WebSocket,
    prepared: PreparedWsFlvVod,
    peer_addr: Option<SocketAddr>,
) {
    let subscriber_id = peer_addr.and_then(|addr| touch_ws_flv_vod_subscriber(&prepared, addr));
    let result = async {
        let mut file = tokio::fs::File::open(&prepared.artifact_path).await?;
        if prepared.start_offset > 0 && prepared.prelude_end_offset > 0 {
            stream_ws_flv_file_range(
                &mut socket,
                &prepared.stream_id,
                subscriber_id.as_deref(),
                &mut file,
                0,
                prepared.prelude_end_offset,
            )
            .await?;
            stream_ws_flv_file_range(
                &mut socket,
                &prepared.stream_id,
                subscriber_id.as_deref(),
                &mut file,
                prepared.start_offset,
                u64::MAX,
            )
            .await?;
            let _ = socket.send(Message::Close(None)).await;
            return Ok::<(), std::io::Error>(());
        }
        let mut buffer = vec![0u8; WS_FLV_VOD_CHUNK_SIZE];
        loop {
            let n = file.read(&mut buffer).await?;
            if n == 0 {
                break;
            }
            let chunk = buffer[..n].to_vec();
            if !send_binary(
                &mut socket,
                &prepared.stream_id,
                subscriber_id.as_deref(),
                chunk,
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
            "WebSocket-FLV VOD streaming failed"
        );
    }
    cleanup_ws_flv_subscriber(&prepared.stream_id, subscriber_id.as_deref(), None);
}

async fn stream_ws_flv_file_range(
    socket: &mut WebSocket,
    stream_id: &str,
    subscriber_id: Option<&str>,
    file: &mut tokio::fs::File,
    start: u64,
    mut bytes_left: u64,
) -> std::io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    file.seek(std::io::SeekFrom::Start(start)).await?;
    let mut buffer = vec![0u8; WS_FLV_VOD_CHUNK_SIZE];
    while bytes_left > 0 {
        let read_len = if bytes_left == u64::MAX {
            buffer.len()
        } else {
            buffer.len().min(bytes_left as usize)
        };
        let n = file.read(&mut buffer[..read_len]).await?;
        if n == 0 {
            break;
        }
        if !send_binary(socket, stream_id, subscriber_id, buffer[..n].to_vec()).await {
            break;
        }
        if bytes_left != u64::MAX {
            bytes_left = bytes_left.saturating_sub(n as u64);
        }
    }
    Ok(())
}

async fn run_ws_flv_session(
    mut socket: WebSocket,
    config: WsFlvConfig,
    prepared: PreparedFlvStream,
    peer_addr: Option<SocketAddr>,
) {
    let stream_id = prepared.stream_id.clone();
    let subscriber_id = peer_addr.and_then(|addr| {
        touch_ws_flv_subscriber(
            &stream_id,
            addr,
            prepared.video_codec.clone(),
            prepared.audio_codec.clone(),
        )
    });
    let mut receiver = prepared.hub.subscribe();
    let snapshot = prepared.hub.snapshot();
    let Some(mut descriptor) = snapshot.descriptor else {
        cleanup_ws_flv_subscriber(
            &stream_id,
            subscriber_id.as_deref(),
            prepared.transcode_key.as_ref(),
        );
        return;
    };

    if !send_binary(
        &mut socket,
        &stream_id,
        subscriber_id.as_deref(),
        FLV_HEADER.to_vec(),
    )
    .await
    {
        cleanup_ws_flv_subscriber(
            &stream_id,
            subscriber_id.as_deref(),
            prepared.transcode_key.as_ref(),
        );
        return;
    }
    for chunk in encode_bootstrap(&descriptor) {
        if !send_binary(&mut socket, &stream_id, subscriber_id.as_deref(), chunk).await {
            cleanup_ws_flv_subscriber(
                &stream_id,
                subscriber_id.as_deref(),
                prepared.transcode_key.as_ref(),
            );
            return;
        }
    }
    for frame in snapshot.frames {
        let Some(chunk) = encode_frame(&descriptor, &frame) else {
            continue;
        };
        if !send_binary(&mut socket, &stream_id, subscriber_id.as_deref(), chunk).await {
            cleanup_ws_flv_subscriber(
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
                        for chunk in encode_bootstrap(&descriptor) {
                            if !send_binary(&mut socket, &stream_id, subscriber_id.as_deref(), chunk).await {
                                cleanup_ws_flv_subscriber(
                                    &stream_id,
                                    subscriber_id.as_deref(),
                                    prepared.transcode_key.as_ref(),
                                );
                                return;
                            }
                        }
                    }
                    Ok(MediaEvent::Frame(frame)) => {
                        let Some(chunk) = encode_frame(&descriptor, &frame) else {
                            continue;
                        };
                        if !send_binary(&mut socket, &stream_id, subscriber_id.as_deref(), chunk).await {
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
                            "WebSocket-FLV subscriber lagged behind media hub"
                        );
                    }
                }
            }
        }
    }
    cleanup_ws_flv_subscriber(
        &stream_id,
        subscriber_id.as_deref(),
        prepared.transcode_key.as_ref(),
    );
}

async fn send_binary(
    socket: &mut WebSocket,
    stream_id: &str,
    subscriber_id: Option<&str>,
    chunk: Vec<u8>,
) -> bool {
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

fn touch_ws_flv_subscriber(
    stream_id: &str,
    peer_addr: SocketAddr,
    video_codec: Option<String>,
    audio_codec: Option<String>,
) -> Option<String> {
    let app = stream_id.split_once('/').map(|(app, _)| app);
    let subscriber = SubscriberInfo::new("ws-flv", stream_id, app, 0, Some(peer_addr))
        .with_transport("websocket")
        .with_requested_codecs(video_codec, audio_codec);
    let subscriber_id = subscriber.id.clone();
    StreamRegistry::global()
        .write()
        .subscribe(stream_id, subscriber)
        .is_some()
        .then_some(subscriber_id)
}

fn cleanup_ws_flv_subscriber(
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

fn touch_ws_flv_vod_subscriber(
    prepared: &PreparedWsFlvVod,
    peer_addr: SocketAddr,
) -> Option<String> {
    let app = prepared.stream_id.split_once('/').map(|(app, _)| app);
    {
        let mut registry = StreamRegistry::global().write();
        registry.register_vod(
            prepared.stream_id.clone(),
            prepared.source_path.clone(),
            prepared.duration_ms,
            "ws-flv",
        );
        registry.update_media_info(&prepared.stream_id, prepared.media_info.clone());
    }
    let subscriber = SubscriberInfo::new("ws-flv", &prepared.stream_id, app, 0, Some(peer_addr))
        .with_transport("websocket");
    let subscriber_id = subscriber.id.clone();
    StreamRegistry::global()
        .write()
        .subscribe(&prepared.stream_id, subscriber)
        .is_some()
        .then_some(subscriber_id)
}

fn ensure_vod_ready(asset: &VodAssetRecord) -> Result<(), (StatusCode, String)> {
    if asset.playback.flv_mode == VodDeliveryMode::Static
        && asset
            .static_artifacts
            .iter()
            .any(|artifact| artifact.kind == VodOutputKind::Flv && artifact.ready)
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
            "WebSocket-FLV VOD package is not ready for {}: {:?}",
            asset.stream_id, asset.packaging_status
        ),
    ))
}

fn flv_vod_artifact_path(asset: &VodAssetRecord) -> Result<PathBuf, (StatusCode, String)> {
    asset
        .static_artifacts
        .iter()
        .find(|artifact| artifact.kind == VodOutputKind::Flv && artifact.ready)
        .map(|artifact| PathBuf::from(&artifact.filesystem_path))
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("FLV VOD artifact not found for {}", asset.stream_id),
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

fn vod_start_ms_from_query(query: Option<&str>) -> Option<u32> {
    let query = query?;
    url::form_urlencoded::parse(query.as_bytes()).find_map(|(key, value)| {
        matches!(
            key.as_ref(),
            "start_ms" | "startMs" | "start" | "seek_ms" | "seekMs"
        )
        .then(|| value.parse::<u32>().ok())
        .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::{
        parse_ws_flv_path, path_matches_prefix, vod_config_for_stream, vod_start_ms_from_query,
    };
    use crate::utils::config::{VodConfig, WsFlvConfig};

    #[test]
    fn parses_ws_flv_path() {
        let config = WsFlvConfig {
            path_prefix: "/ws-flv".to_string(),
            ..WsFlvConfig::default()
        };

        let request = parse_ws_flv_path(&config, "/ws-flv/live/test.flv").expect("parse");

        assert_eq!(request.stream_id, "live/test");
    }

    #[test]
    fn matches_ws_flv_prefix() {
        let config = WsFlvConfig {
            path_prefix: "/ws-flv".to_string(),
            ..WsFlvConfig::default()
        };

        assert!(path_matches_prefix(&config, "ws-flv/live/test.flv"));
        assert!(!path_matches_prefix(&config, "flv/live/test.flv"));
    }

    #[test]
    fn detects_vod_app_for_ws_flv_path() {
        let vod = VodConfig {
            enable: true,
            app: "record".to_string(),
            ..VodConfig::default()
        };
        let configs = [vod];

        let matched = vod_config_for_stream(&configs, "record/test").expect("vod");

        assert_eq!(matched.app, "record");
    }

    #[test]
    fn parses_vod_start_ms_query() {
        assert_eq!(vod_start_ms_from_query(Some("start_ms=12345")), Some(12345));
        assert_eq!(vod_start_ms_from_query(Some("seekMs=42")), Some(42));
        assert_eq!(vod_start_ms_from_query(Some("start_ms=nope")), None);
    }
}
