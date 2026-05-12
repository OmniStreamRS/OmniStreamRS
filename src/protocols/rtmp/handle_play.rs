use crate::core::playback_kind::PlaybackKind;
use crate::core::registry::{StreamRegistry, SubscriberInfo};
use crate::media::transcode::{self as media_transcode, TranscodeRequest};
use crate::media::{get_media_stream_hub, MediaEvent, MediaStreamHub};
use crate::protocols::rtmp::chunk::{
    send_command_message, send_control_message, send_data_message, send_set_chunk_size,
    OutboundPacket, DEFAULT_OUT_CHUNK_SIZE,
};
use crate::protocols::rtmp::handle_stop_playback::stop_playback;
use crate::protocols::rtmp::handle_vod_play::start_vod_play;
use crate::protocols::rtmp::play_request::PlayRequest;
use crate::protocols::rtmp::session_state::SessionState;
use crate::protocols::rtmp::streams::{current_online, emit_stream_event};
use crate::protocols::rtmp::utils::{
    send_bootstrap_with_control, send_snapshot, should_forward_frame,
};
use crate::protocols::rtmp::vod::find_vod_source_rtmp;
use crate::protocols::utils::resolve_url::{default_app_name, resolve_stream_id};
use crate::utils::config::RtmpConfig;
use crate::webhook::event::EventData;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::mpsc;

#[allow(clippy::too_many_arguments)]
pub fn handle_play(
    session: &mut SessionState,
    config: &RtmpConfig,
    message_stream_id: u32,
    stream_name: String,
    request: PlayRequest,
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
    peer_addr: Option<SocketAddr>,
    protocol: &str,
) -> anyhow::Result<()> {
    // Playback first prefers an active live stream. If nothing is publishing,
    // we fall back to a recorded file under `record/`.
    if message_stream_id == 0 {
        send_command_message::on_status(
            outbound_tx,
            0,
            "error",
            "NetStream.Play.Failed",
            "Playback requires a valid NetStream.",
        )?;
        return Ok(());
    }

    let app = default_app_name(session.app.as_deref().unwrap_or("live"));
    let Some(full_stream_id) = resolve_stream_id(app, &stream_name) else {
        send_command_message::on_status(
            outbound_tx,
            message_stream_id,
            "error",
            "NetStream.Play.StreamNotFound",
            "The requested stream name is invalid.",
        )?;
        return Ok(());
    };

    if let Some(hub) = get_media_stream_hub(&full_stream_id) {
        if hub.is_published() {
            // Live always wins over VOD for the same stream key so publishers
            // can replace a recording transparently.
            switch_subscription(
                session,
                message_stream_id,
                &full_stream_id,
                hub,
                outbound_tx,
                request.reset,
                request.transition,
                request.transcode.clone(),
                peer_addr,
                protocol,
            )?;
            return Ok(());
        }
    }

    if let Some(source) = find_vod_source_rtmp(&config.vod, app, &stream_name) {
        start_vod_play(
            session,
            config,
            message_stream_id,
            source,
            request,
            outbound_tx,
            peer_addr,
            protocol,
        )?;
        return Ok(());
    }

    let Some(hub) = get_media_stream_hub(&full_stream_id) else {
        send_command_message::on_status(
            outbound_tx,
            message_stream_id,
            "error",
            "NetStream.Play.StreamNotFound",
            "The requested live stream or recording was not found.",
        )?;
        return Ok(());
    };

    if !hub.is_published() {
        send_command_message::on_status(
            outbound_tx,
            message_stream_id,
            "error",
            "NetStream.Play.StreamNotFound",
            "The requested live stream is not currently publishing, and no recording matched the request.",
        )?;
        return Ok(());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn switch_subscription(
    session: &mut SessionState,
    message_stream_id: u32,
    full_stream_id: &str,
    hub: Arc<MediaStreamHub>,
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
    reset: bool,
    transition: bool,
    transcode_request: TranscodeRequest,
    peer_addr: Option<SocketAddr>,
    protocol: &str,
) -> anyhow::Result<()> {
    // Live playback is fan-out from StreamHub plus a cached snapshot so a late
    // subscriber immediately receives metadata, sequence headers, and GOP data.
    let app = session.app.clone();
    let state = session.streams.entry(message_stream_id).or_default();
    stop_playback(state, Some(message_stream_id), Some(outbound_tx))?;

    let source_snapshot = hub.snapshot();
    let transcode_request = transcode_request.normalized();
    let video_codec = transcode_request.video_codec.clone();
    let audio_codec = transcode_request.audio_codec.clone();
    let requested_transcode = !transcode_request.is_empty();
    let mut playback_hub = hub;
    let needs_transcode = source_snapshot
        .descriptor
        .as_ref()
        .map(|descriptor| media_transcode::request_needs_transcode(descriptor, &transcode_request))
        .unwrap_or(requested_transcode);
    if needs_transcode {
        match media_transcode::get_or_create_transcoded_stream(
            full_stream_id,
            transcode_request.clone(),
        ) {
            Ok(transcoded) => {
                state.transcode_key = Some(transcoded.key);
                playback_hub = transcoded.hub;
            }
            Err(error) => {
                tracing::warn!(%error, stream_id = %full_stream_id, "failed to prepare shared RTMP live transcode");
                send_command_message::on_status(
                    outbound_tx,
                    message_stream_id,
                    "error",
                    "NetStream.Play.Failed",
                    "Live transcoding failed.",
                )?;
                return Ok(());
            }
        }
    }

    let mut receiver = playback_hub.subscribe();
    let snapshot = playback_hub.snapshot();
    state
        .control
        .write()
        .set_codecs(video_codec.clone(), audio_codec.clone());

    let subscriber = SubscriberInfo::new(
        protocol,
        full_stream_id,
        app.as_deref(),
        message_stream_id,
        peer_addr,
    )
    .with_transport("tcp")
    .with_requested_codecs(video_codec.clone(), audio_codec.clone());
    let subscriber_id = StreamRegistry::global()
        .write()
        .subscribe(full_stream_id, subscriber);
    state.subscribed_stream = Some(full_stream_id.to_string());
    state.subscriber_id = subscriber_id;
    state.playback_kind = Some(PlaybackKind::Live);
    // state.vod_source = None;
    state.vod_duration_ms = None;
    state.control.write().paused = false;

    send_set_chunk_size(outbound_tx, DEFAULT_OUT_CHUNK_SIZE as u32)?;
    send_control_message::stream_begin(outbound_tx, message_stream_id)?;
    send_data_message::sample_access(outbound_tx, message_stream_id, true, true)?;

    let tx = outbound_tx.clone();
    let control = Arc::clone(&state.control);
    let stream_id_for_task = full_stream_id.to_string();
    let subscriber_id_for_task = state.subscriber_id.clone();

    send_snapshot(
        outbound_tx,
        message_stream_id,
        &snapshot,
        full_stream_id,
        state.subscriber_id.as_deref(),
        Arc::clone(&state.control),
    )?;

    let mut current_descriptor = snapshot.descriptor.clone();
    let mut video_ready = snapshot
        .frames
        .iter()
        .any(|frame| frame.track_id == crate::media::VIDEO_TRACK_ID && frame.keyframe)
        || current_descriptor
            .as_ref()
            .and_then(crate::media::StreamDescriptor::video)
            .is_none();
    state.subscriber_task = Some(tokio::spawn(async move {
        loop {
            match receiver.recv().await {
                Ok(MediaEvent::Descriptor(descriptor)) => {
                    current_descriptor = Some(descriptor.clone());
                    if send_bootstrap_with_control(
                        &tx,
                        message_stream_id,
                        &stream_id_for_task,
                        subscriber_id_for_task.as_deref(),
                        &descriptor,
                        &control,
                    )
                    .is_err()
                    {
                        break;
                    }
                }
                Ok(MediaEvent::Closed) => {
                    let _ = send_control_message::stream_dry(&tx, message_stream_id);
                    let _ = send_command_message::on_status(
                        &tx,
                        message_stream_id,
                        "status",
                        "NetStream.Play.UnpublishNotify",
                        "The live stream was unpublished.",
                    );
                    let _ = send_control_message::stream_eof(&tx, message_stream_id);
                    break;
                }
                Ok(MediaEvent::Frame(frame)) => {
                    if frame.track_id == crate::media::VIDEO_TRACK_ID {
                        if frame.keyframe {
                            video_ready = true;
                        } else if !video_ready {
                            continue;
                        }
                    }
                    if should_forward_frame(&control, current_descriptor.as_ref(), &frame) {
                        let Some(descriptor) = current_descriptor.as_ref() else {
                            continue;
                        };
                        let Some(packet) =
                            crate::media::rtmp::message_from_frame(descriptor, &frame)
                        else {
                            continue;
                        };
                        if crate::protocols::rtmp::utils::send_counted_media_message(
                            &tx,
                            packet,
                            message_stream_id,
                            &stream_id_for_task,
                            subscriber_id_for_task.as_deref(),
                        )
                        .is_err()
                        {
                            break;
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    let _ = send_control_message::stream_dry(&tx, message_stream_id);
                    let _ = send_command_message::on_status(
                        &tx,
                        message_stream_id,
                        "status",
                        "NetStream.Play.UnpublishNotify",
                        "The live stream was unpublished.",
                    );
                    let _ = send_control_message::stream_eof(&tx, message_stream_id);
                    break;
                }
            }
        }
    }));

    send_live_play_started(outbound_tx, message_stream_id, transition, reset)?;

    emit_stream_event(
        "stream.subscribe",
        full_stream_id,
        EventData {
            publisher: None,
            online: Some(current_online(full_stream_id)),
        },
    );

    Ok(())
}

fn send_live_play_started(
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
    message_stream_id: u32,
    transition: bool,
    reset: bool,
) -> anyhow::Result<()> {
    if transition {
        send_command_message::on_status(
            outbound_tx,
            message_stream_id,
            "status",
            "NetStream.Play.Transition",
            "Transitioned to the requested stream.",
        )?;
    }
    if reset {
        send_command_message::on_status(
            outbound_tx,
            message_stream_id,
            "status",
            "NetStream.Play.Reset",
            "Playing and resetting stream.",
        )?;
    }
    send_command_message::on_status(
        outbound_tx,
        message_stream_id,
        "status",
        "NetStream.Play.Start",
        "Started playing stream.",
    )?;
    Ok(())
}
