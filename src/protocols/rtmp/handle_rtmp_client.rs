use super::amf0::{parse_command_message, Command};
use super::chunk;
use super::chunk::{
    read_media_message, send_acknowledgement, ChunkReader, MSG_ACKNOWLEDGEMENT, MSG_AUDIO,
    MSG_COMMAND_AMF0, MSG_COMMAND_AMF3, MSG_DATA_AMF0, MSG_DATA_AMF3, MSG_SET_CHUNK_SIZE,
    MSG_USER_CONTROL, MSG_VIDEO, MSG_WINDOW_ACK_SIZE,
};
use super::handle_command::handle_command;
use super::handle_user_control::handle_user_control;
use super::handshake::perform_handshake;
use super::session_control::{
    next_session_id, sync_session, unregister_session, KickReport, SessionControlCommand,
};
use super::session_state::SessionState;
use crate::core::registry::StreamRegistry;
use crate::media::get_or_create_media_stream_hub;
use crate::protocols::rtmp::handle_cleanup_session::cleanup_session;
use crate::utils::config::RtmpConfig;
use anyhow::Context;
use std::sync::Arc;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tracing::{debug, error, info, trace, warn, Instrument};

pub async fn handle_rtmp_client(
    mut socket: TcpStream,
    config: Arc<RtmpConfig>,
) -> anyhow::Result<()> {
    info!("new RTMP client: {}", socket.peer_addr()?);
    perform_handshake(&mut socket).await?;
    let peer_addr = socket.peer_addr().ok();
    let span = tracing::info_span!("rtmp_session", peer_addr = ?peer_addr);
    async {
        info!("RTMP connection accepted");
        let (reader_half, writer_half) = socket.into_split();
        trace!("Socket split into read/write halves");

        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();
        let writer_handle = tokio::spawn(chunk::writer_task(writer_half, outbound_rx));
        trace!("Writer task spawned");

        let mut reader = ChunkReader::new(reader_half);
        let (control_tx, mut control_rx) = mpsc::unbounded_channel();
        let session_id = next_session_id();
        let mut session = SessionState::default();
        sync_session(session_id, &session, control_tx.clone());
        trace!("ChunkReader and session state initialized");
        loop {
            let read_result = tokio::select! {
                result = reader.read_message() => result,
                command = control_rx.recv() => {
                    if let Some(command) = command {
                        let should_close =
                            handle_control_command(command, &mut session, &outbound_tx, peer_addr);
                        sync_session(session_id, &session, control_tx.clone());
                        if should_close {
                            info!("Control command requested connection close, exiting loop");
                            break;
                        }
                    }
                    continue;
                }
            };
            let message = match read_result {
                Ok(message) => message,
                Err(error) => {
                    error!(%error, "failed to read RTMP message");
                    break;
                }
            };
            let Some(message) = message else {
                error!("Reader returned None, connection closed by peer");
                break;
            };
            // trace!(
            //     msg_type = message.message_type_id,
            //     stream_id = message.message_stream_id,
            //     len = message.payload.len(),
            //     "Received message"
            // );
            // Only check for acknowledgement if bytes have accumulated significantly
            if reader.should_send_ack() {
                if let Some(sequence) = reader.take_acknowledgement_due() {
                    trace!(sequence, "Sending acknowledgement");
                    send_acknowledgement(&outbound_tx, sequence)
                        .with_context(|| format!("Failed to send ack for sequence {}", sequence))?
                }
            }

            match message.message_type_id {
                MSG_SET_CHUNK_SIZE => {
                    if let Some(size) = read_media_message::chunk_size(&message.payload) {
                        reader.set_in_chunk_size(size as usize);
                    } else {
                        warn!("Invalid SET_CHUNK_SIZE payload, ignoring")
                    }
                }
                MSG_WINDOW_ACK_SIZE => {
                    if let Some(size) = read_media_message::chunk_size(&message.payload) {
                        debug!(window_size = size, "Setting acknowledgement window size");
                        reader.set_acknowledgement_window(size);
                    } else {
                        warn!("Invalid WINDOW_ACK_SIZE payload, ignoring");
                    }
                }
                MSG_USER_CONTROL => {
                    debug!("Handling user control message");
                    handle_user_control(&message.payload, &mut session, &outbound_tx)?;
                }
                MSG_COMMAND_AMF0 | MSG_COMMAND_AMF3 => {
                    let command = parse_command_message(message.message_type_id, &message.payload)
                        .unwrap_or(Command::Unknown);
                    let should_close = handle_command(
                        command,
                        message.message_stream_id,
                        &mut session,
                        config.as_ref(),
                        &outbound_tx,
                        peer_addr,
                    )
                    .await?;
                    if should_close {
                        info!("Command requested connection close, exiting loop");
                        break;
                    }
                }
                MSG_DATA_AMF0 | MSG_DATA_AMF3 | MSG_AUDIO | MSG_VIDEO => {
                    if let Some(state) = session.streams.get(&message.message_stream_id) {
                        if let Some(stream_id) = state.published_stream.as_deref() {
                            //trace!(stream_id, "Ingesting media/data message");
                            StreamRegistry::global()
                                .write()
                                .add_publisher_bytes(stream_id, message.payload.len() as u64);
                            let normalized = read_media_message::normalize(message);
                            let hub = get_or_create_media_stream_hub(stream_id);
                            // Update descriptor and get latest version
                            let descriptor_changed =
                                hub.update_descriptor(stream_id, |descriptor| {
                                    crate::media::rtmp::update_descriptor_from_message(
                                        descriptor,
                                        &normalized,
                                    )
                                });

                            // Extract and ingest frame in single operation
                            if let Some(descriptor) = hub.descriptor() {
                                if let Some(frame) =
                                    crate::media::rtmp::frame_from_message(&descriptor, &normalized)
                                {
                                    hub.ingest(frame);
                                }

                                // Update registry only on descriptor changes
                                if descriptor_changed {
                                    let media_info = crate::media::rtmp::media_info(&descriptor);
                                    let source_video_codec = Some(media_info.video_codec.clone());
                                    let source_audio_codec = Some(media_info.audio_codec.clone());
                                    let mut registry = StreamRegistry::global().write();
                                    registry.update_media_info(stream_id, media_info);
                                    registry.update_source_info(
                                        stream_id,
                                        "rtmp",
                                        source_video_codec,
                                        source_audio_codec,
                                    );
                                }
                            }
                        } else {
                            trace!(
                                "No published stream for stream_id {}, skipping ingest",
                                message.message_stream_id
                            );
                        }
                    } else {
                        trace!(
                            "No session state for stream_id {}, skipping",
                            message.message_stream_id
                        );
                    }
                }
                MSG_ACKNOWLEDGEMENT =>{
                    trace!("Received acknowledgement from client, ignoring as we don't track pending acks");
                }
                other => {
                    trace!(msg_type = other, "Unhandled message type, ignoring");
                }
            }
            sync_session(session_id, &session, control_tx.clone());
        }

        cleanup_session(session, peer_addr)?;
        unregister_session(session_id);
        drop(outbound_tx);
        let _ = writer_handle.await;
        Ok(())
    }
    .instrument(span)
    .await
}

fn handle_control_command(
    command: SessionControlCommand,
    session: &mut SessionState,
    outbound_tx: &mpsc::UnboundedSender<chunk::OutboundPacket>,
    peer_addr: Option<std::net::SocketAddr>,
) -> bool {
    match command {
        SessionControlCommand::KickStream {
            stream_id,
            include_publisher,
            include_subscribers,
            respond_to,
        } => {
            let mut targets = Vec::new();
            for (message_stream_id, state) in &session.streams {
                let publisher_match = include_publisher
                    && state.published_stream.as_deref() == Some(stream_id.as_str());
                let subscriber_match = include_subscribers
                    && state.subscribed_stream.as_deref() == Some(stream_id.as_str());
                if publisher_match || subscriber_match {
                    targets.push(*message_stream_id);
                }
            }

            let matched = targets.len();
            for message_stream_id in targets {
                let _ = crate::protocols::rtmp::handle_net_stream::close_net_stream(
                    session,
                    message_stream_id,
                    outbound_tx,
                    peer_addr,
                );
            }
            let _ = respond_to.send(KickReport {
                matched,
                message: if matched > 0 {
                    "stream kicked and session closed".to_string()
                } else {
                    "stream not found in session".to_string()
                },
            });
            matched > 0
        }
        SessionControlCommand::KickSubscriber {
            subscriber_id,
            respond_to,
        } => {
            let target = session
                .streams
                .iter()
                .find_map(|(message_stream_id, state)| {
                    (state.subscriber_id.as_deref() == Some(subscriber_id.as_str()))
                        .then_some(*message_stream_id)
                });

            if let Some(message_stream_id) = target {
                let _ = crate::protocols::rtmp::handle_net_stream::close_net_stream(
                    session,
                    message_stream_id,
                    outbound_tx,
                    peer_addr,
                );
            }
            let _ = respond_to.send(KickReport {
                matched: usize::from(target.is_some()),
                message: if target.is_some() {
                    "subscriber kicked and session closed".to_string()
                } else {
                    "subscriber not found in session".to_string()
                },
            });
            target.is_some()
        }
        SessionControlCommand::NotifyStreamClosed { stream_id } => {
            let targets = session
                .streams
                .iter()
                .filter_map(|(message_stream_id, state)| {
                    (state.subscribed_stream.as_deref() == Some(stream_id.as_str()))
                        .then_some(*message_stream_id)
                })
                .collect::<Vec<_>>();

            for message_stream_id in targets {
                if let Some(state) = session.streams.get_mut(&message_stream_id) {
                    let _ = crate::protocols::rtmp::handle_stop_playback::stop_playback(
                        state, None, None,
                    );
                    let _ = chunk::send_control_message::stream_dry(outbound_tx, message_stream_id);
                    let _ = chunk::send_command_message::on_status(
                        outbound_tx,
                        message_stream_id,
                        "status",
                        "NetStream.Play.UnpublishNotify",
                        "The live stream was unpublished.",
                    );
                    let _ = chunk::send_control_message::stream_eof(outbound_tx, message_stream_id);
                }
            }
            false
        }
    }
}
