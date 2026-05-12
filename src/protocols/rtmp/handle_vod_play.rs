use crate::core::playback_kind::PlaybackKind;
use crate::core::registry::{StreamRegistry, SubscriberInfo};
use crate::protocols::rtmp::chunk::{
    send_command_message, send_control_message, send_data_message, send_set_chunk_size,
    OutboundPacket, DEFAULT_OUT_CHUNK_SIZE,
};
use crate::protocols::rtmp::handle_stop_playback::stop_playback;
use crate::protocols::rtmp::play_request::PlayRequest;
use crate::protocols::rtmp::session_state::SessionState;
use crate::protocols::rtmp::vod::spawn_vod_task;
use crate::protocols::vod::vod::{probe_media_info, registry_media_info_from_probe};
use crate::protocols::vod::vod_source::VodSource;
use crate::utils::config::RtmpConfig;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Start playback from a file in the `record/` directory.
#[allow(clippy::too_many_arguments)]
pub fn start_vod_play(
    session: &mut SessionState,
    config: &RtmpConfig,
    message_stream_id: u32,
    source: VodSource,
    request: PlayRequest,
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
    peer_addr: Option<SocketAddr>,
    protocol: &str,
) -> anyhow::Result<()> {
    let start_ms = request.start.filter(|value| *value >= 0.0).unwrap_or(0.0) as u32;
    if let Some(duration_ms) = source.duration_ms {
        if duration_ms > 0 && start_ms >= duration_ms {
            send_command_message::on_status(
                outbound_tx,
                message_stream_id,
                "error",
                "NetStream.Seek.InvalidTime",
                "Requested start position exceeds stream duration.",
            )?;
            return Ok(());
        }
    }

    let state = session.streams.entry(message_stream_id).or_default();
    stop_playback(state, Some(message_stream_id), Some(outbound_tx))?;

    let app = session.app.clone();
    let subscriber_id = {
        let mut registry = StreamRegistry::global().write();
        registry.register_vod(
            source.stream_id.clone(),
            source.path.display().to_string(),
            source.duration_ms,
            protocol,
        );
        if let Some(media_info) = source.media_info.clone() {
            let source_video_codec = Some(media_info.video_codec.clone());
            let source_audio_codec = Some(media_info.audio_codec.clone());
            registry.update_media_info(&source.stream_id, media_info);
            registry.update_source_info(
                &source.stream_id,
                protocol,
                source_video_codec,
                source_audio_codec,
            );
        } else {
            let stream_id = source.stream_id.clone();
            let source_path = source.path.clone();
            let protocol = protocol.to_string();
            tokio::spawn(async move {
                let probe = tokio::task::spawn_blocking(move || probe_media_info(&source_path))
                    .await
                    .ok()
                    .and_then(Result::ok);
                let Some(probe) = probe else {
                    return;
                };
                let Some(media_info) = registry_media_info_from_probe(&probe) else {
                    return;
                };
                let source_video_codec = Some(media_info.video_codec.clone());
                let source_audio_codec = Some(media_info.audio_codec.clone());
                let mut registry = StreamRegistry::global().write();
                registry.update_duration_ms(&stream_id, probe.duration_ms);
                registry.update_media_info(&stream_id, media_info);
                registry.update_source_info(
                    &stream_id,
                    protocol,
                    source_video_codec,
                    source_audio_codec,
                );
            });
        }
        let subscriber = SubscriberInfo::new(
            protocol,
            &source.stream_id,
            app.as_deref(),
            message_stream_id,
            peer_addr,
        )
        .with_transport("tcp")
        .with_requested_codecs(request.video_codec.clone(), request.audio_codec.clone());
        registry.subscribe(&source.stream_id, subscriber)
    };

    state.subscribed_stream = Some(source.stream_id.clone());
    state.subscriber_id = subscriber_id;
    state.playback_kind = Some(PlaybackKind::Vod);
    state.vod_duration_ms = source.duration_ms;
    state.vod_source = Some(source.clone());
    state.vod_playback_rate = PlayRequest::normalize_playback_rate(request.playback_rate);
    state
        .control
        .write()
        .set_codecs(request.video_codec.clone(), request.audio_codec.clone());
    state.control.write().paused = false;

    // VOD playback mirrors the control-plane signals real RTMP clients expect:
    // stream begin, recorded marker, sample access, then onStatus events.
    send_set_chunk_size(outbound_tx, DEFAULT_OUT_CHUNK_SIZE as u32)?;
    send_control_message::stream_begin(outbound_tx, message_stream_id)?;
    send_control_message::stream_is_recorded(outbound_tx, message_stream_id)?;
    send_data_message::sample_access(outbound_tx, message_stream_id, true, true)?;
    if request.transition {
        send_command_message::on_status(
            outbound_tx,
            message_stream_id,
            "status",
            "NetStream.Play.Transition",
            "Transitioned to the requested recording.",
        )?;
    }
    if request.reset {
        send_command_message::on_status(
            outbound_tx,
            message_stream_id,
            "status",
            "NetStream.Play.Reset",
            "Playing and resetting recorded stream.",
        )?;
    }
    send_command_message::on_status(
        outbound_tx,
        message_stream_id,
        "status",
        "NetStream.Play.Start",
        "Started playing recorded stream.",
    )?;

    let duration_ms = request
        .duration
        .filter(|value| *value >= 0.0)
        .map(|value| value as u32);
    // The spawned task owns FFmpeg demuxing and packet pacing while the main
    // RTMP session keeps processing control commands such as seek/pause.
    state.subscriber_task = Some(spawn_vod_task(
        config.vod.clone(),
        source,
        start_ms,
        duration_ms,
        state.vod_playback_rate,
        Arc::clone(&state.control),
        outbound_tx.clone(),
        message_stream_id,
        state.subscriber_id.clone(),
    ));

    Ok(())
}
