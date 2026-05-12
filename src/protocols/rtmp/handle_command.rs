use super::amf0::Command;
use super::chunk::{
    send_command_message, send_control_message, send_set_chunk_size, OutboundPacket,
    DEFAULT_ACK_WINDOW, DEFAULT_OUT_CHUNK_SIZE,
};
use super::session_state::SessionState;
use crate::core::playback_kind::PlaybackKind;
use crate::media::get_media_stream_hub;
use crate::protocols::rtmp::handle_net_stream::close_net_stream;
use crate::protocols::rtmp::handle_play::handle_play;
use crate::protocols::rtmp::handle_publish::handle_publish_stream;
use crate::protocols::rtmp::play_request::PlayRequest;
use crate::protocols::rtmp::utils::{allocate_stream_id, send_snapshot};
use crate::protocols::rtmp::vod::restart_vod_playback;
use crate::protocols::utils::resolve_url::default_app_name;
use crate::protocols::vod::seek_out_come::SeekOutcome;
use crate::utils::config::RtmpConfig;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::debug;

pub async fn handle_command(
    command: Command,
    message_stream_id: u32,
    session: &mut SessionState,
    config: &RtmpConfig,
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
    peer_addr: Option<SocketAddr>,
) -> anyhow::Result<bool> {
    debug!(command_type = ?command, "Handling command message");

    match command {
        Command::Connect {
            transaction_id,
            app,
        } => {
            session.app = Some(default_app_name(&app).to_string());
            send_control_message::window_ack_size(outbound_tx, DEFAULT_ACK_WINDOW)?;
            send_control_message::set_peer_bandwidth(outbound_tx, DEFAULT_ACK_WINDOW, 2)?;
            send_set_chunk_size(outbound_tx, DEFAULT_OUT_CHUNK_SIZE as u32)?;
            send_control_message::stream_begin(outbound_tx, 0)?;
            send_command_message::connect_success(outbound_tx, transaction_id)?;
            send_command_message::on_bw_done(outbound_tx)?;
        }
        Command::Call {
            transaction_id,
            procedure_name,
        } => {
            if matches!(procedure_name.as_str(), "_checkbw" | "checkBandwidth") {
                send_command_message::simple_result(outbound_tx, transaction_id)?;
                send_command_message::on_bw_done(outbound_tx)?;
            } else {
                send_command_message::error(
                    outbound_tx,
                    transaction_id,
                    &format!("Unsupported remote procedure call: {procedure_name}"),
                )?;
            }
        }
        Command::Close => return Ok(true),
        Command::ReleaseStream { transaction_id, .. }
        | Command::FCPublish { transaction_id, .. }
        | Command::FCUnpublish { transaction_id, .. } => {
            send_command_message::simple_result(outbound_tx, transaction_id)?;
        }
        Command::CreateStream { transaction_id } => {
            let stream_id = allocate_stream_id(session);
            send_command_message::create_stream_success(
                outbound_tx,
                transaction_id,
                stream_id as f64,
            )?;
        }
        Command::Publish {
            stream_name,
            publishing_type,
            ..
        } => {
            handle_publish_stream(
                session,
                message_stream_id,
                stream_name,
                publishing_type,
                outbound_tx,
                peer_addr,
            )?;
        }
        Command::Play {
            stream_name,
            stream_query,
            start,
            duration,
            reset,
            ..
        } => {
            handle_play(
                session,
                config,
                message_stream_id,
                stream_name,
                PlayRequest {
                    start,
                    duration,
                    reset: reset.unwrap_or(true),
                    transition: false,
                    playback_rate: PlayRequest::playback_rate_from_query(stream_query.as_deref()),
                    video_codec: PlayRequest::video_codec_from_query(stream_query.as_deref()),
                    audio_codec: PlayRequest::audio_codec_from_query(stream_query.as_deref()),
                    transcode: PlayRequest::transcode_from_query(stream_query.as_deref()),
                },
                outbound_tx,
                peer_addr,
                "rtmp",
            )?;
        }
        Command::Play2 { stream_name, .. } => {
            if let Some(stream_name) = stream_name {
                send_command_message::on_status(
                    outbound_tx,
                    message_stream_id,
                    "status",
                    "NetStream.Play.Transition",
                    "Transitioning stream.",
                )?;
                handle_play(
                    session,
                    config,
                    message_stream_id,
                    stream_name,
                    PlayRequest {
                        start: None,
                        duration: None,
                        reset: false,
                        transition: true,
                        playback_rate: PlayRequest::NORMAL_PLAYBACK_RATE,
                        video_codec: None,
                        audio_codec: None,
                        transcode: PlayRequest::transcode_from_query(None),
                    },
                    outbound_tx,
                    peer_addr,
                    "rtmp",
                )?;
            }
        }
        Command::DeleteStream { stream_id } => {
            let target = stream_id.unwrap_or(message_stream_id);
            close_net_stream(session, target, outbound_tx, peer_addr)?;
        }
        Command::CloseStream => {
            close_net_stream(session, message_stream_id, outbound_tx, peer_addr)?;
        }
        Command::ReceiveAudio { enabled } => {
            session
                .streams
                .entry(message_stream_id)
                .or_default()
                .control
                .write()
                .receive_audio = enabled;
            if enabled {
                refresh_play_state(session, message_stream_id, outbound_tx, true)?;
            }
        }
        Command::ReceiveVideo { enabled } => {
            session
                .streams
                .entry(message_stream_id)
                .or_default()
                .control
                .write()
                .receive_video = enabled;
            if enabled {
                refresh_play_state(session, message_stream_id, outbound_tx, true)?;
            }
        }
        Command::Seek { offset_ms } => {
            if !config.vod.enable || !config.vod.allow_seek {
                send_command_message::on_status(
                    outbound_tx,
                    message_stream_id,
                    "error",
                    "NetStream.Seek.Failed",
                    "Seek is disabled for recorded playback.",
                )?;
            } else {
                match restart_vod_playback(
                    session,
                    config,
                    message_stream_id,
                    offset_ms,
                    outbound_tx,
                )? {
                    SeekOutcome::Restarted => {
                        send_command_message::on_status(
                            outbound_tx,
                            message_stream_id,
                            "status",
                            "NetStream.Seek.Notify",
                            "Seeking recorded stream.",
                        )?;
                    }
                    SeekOutcome::InvalidTime => {
                        send_command_message::on_status(
                            outbound_tx,
                            message_stream_id,
                            "error",
                            "NetStream.Seek.InvalidTime",
                            "Requested seek position exceeds stream duration.",
                        )?;
                    }
                    SeekOutcome::Unsupported => {
                        send_command_message::on_status(
                            outbound_tx,
                            message_stream_id,
                            "error",
                            "NetStream.Seek.Failed",
                            "Seek is unsupported for this stream.",
                        )?;
                    }
                }
            }
        }
        Command::Pause { pause, position_ms } => {
            let playback_kind = session
                .streams
                .get(&message_stream_id)
                .and_then(|state| state.playback_kind);

            if playback_kind == Some(PlaybackKind::Vod) {
                if pause {
                    if !config.vod.allow_pause {
                        send_command_message::on_status(
                            outbound_tx,
                            message_stream_id,
                            "error",
                            "NetStream.Pause.Notify",
                            "Pause is disabled for recorded playback.",
                        )?;
                    } else if let Some(state) = session.streams.get_mut(&message_stream_id) {
                        state.control.write().paused = true;
                        send_command_message::on_status(
                            outbound_tx,
                            message_stream_id,
                            "status",
                            "NetStream.Pause.Notify",
                            "Pausing recorded stream.",
                        )?;
                    }
                } else {
                    let mut seek_outcome = None;
                    if position_ms > 0 && config.vod.allow_seek {
                        seek_outcome = Some(restart_vod_playback(
                            session,
                            config,
                            message_stream_id,
                            position_ms,
                            outbound_tx,
                        )?);
                    }

                    if let Some(state) = session.streams.get_mut(&message_stream_id) {
                        state.control.write().paused = false;
                    }

                    if seek_outcome == Some(SeekOutcome::InvalidTime) {
                        send_command_message::on_status(
                            outbound_tx,
                            message_stream_id,
                            "error",
                            "NetStream.Seek.InvalidTime",
                            "Requested seek position exceeds stream duration.",
                        )?;
                    }
                    refresh_play_state(session, message_stream_id, outbound_tx, false)?;
                    send_command_message::on_status(
                        outbound_tx,
                        message_stream_id,
                        "status",
                        "NetStream.Unpause.Notify",
                        "Resuming recorded stream.",
                    )?;
                }
            } else {
                let state = session.streams.entry(message_stream_id).or_default();
                state.control.write().paused = pause;
                if !pause {
                    refresh_play_state(session, message_stream_id, outbound_tx, false)?;
                }
                send_command_message::on_status(
                    outbound_tx,
                    message_stream_id,
                    "status",
                    if pause {
                        "NetStream.Pause.Notify"
                    } else {
                        "NetStream.Unpause.Notify"
                    },
                    if pause {
                        "Pausing live stream."
                    } else {
                        "Resuming live stream."
                    },
                )?;
            }
        }
        Command::Unknown => {}
    }

    Ok(false)
}

fn refresh_play_state(
    session: &SessionState,
    message_stream_id: u32,
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
    resend_snapshot: bool,
) -> anyhow::Result<()> {
    // Live sessions can replay cached headers/GOP packets when the client
    // re-enables audio/video. Recorded sessions simply continue from ffmpeg.
    let Some(state) = session.streams.get(&message_stream_id) else {
        return Ok(());
    };
    if state.control.read().paused {
        return Ok(());
    }
    let Some(_stream_id) = state.subscribed_stream.as_deref() else {
        return Ok(());
    };

    if resend_snapshot && state.playback_kind == Some(PlaybackKind::Live) {
        if let Some(stream_id) = state.subscribed_stream.as_deref() {
            if let Some(hub) = get_media_stream_hub(stream_id) {
                send_snapshot(
                    outbound_tx,
                    message_stream_id,
                    &hub.snapshot(),
                    stream_id,
                    state.subscriber_id.as_deref(),
                    Arc::clone(&state.control),
                )?;
            }
        }
    }

    send_command_message::on_status(
        outbound_tx,
        message_stream_id,
        "status",
        "NetStream.Seek.Notify",
        "Stream state updated.",
    )?;
    send_command_message::on_status(
        outbound_tx,
        message_stream_id,
        "status",
        "NetStream.Play.Start",
        "Started playing stream.",
    )?;
    Ok(())
}
