use crate::core::playback_kind::PlaybackKind;
use crate::core::registry::StreamRegistry;
use crate::media::transcode;
use crate::protocols::rtmp::chunk::{send_command_message, send_control_message, OutboundPacket};
use crate::protocols::rtmp::net_stream_state::NetStreamState;
use crate::protocols::rtmp::streams::{current_online, emit_stream_event};
use crate::webhook::event::EventData;
use tokio::sync::mpsc;

/// Stop the current playback backend attached to a NetStream.
pub fn stop_playback(
    state: &mut NetStreamState,
    message_stream_id: Option<u32>,
    outbound_tx: Option<&mpsc::UnboundedSender<OutboundPacket>>,
) -> anyhow::Result<()> {
    if let Some(task) = state.subscriber_task.take() {
        task.abort();
    }
    if let Some(key) = state.transcode_key.take() {
        transcode::release_transcoded_stream(&key);
    }

    if let Some(stream_id) = state.subscribed_stream.take() {
        if matches!(
            state.playback_kind,
            Some(PlaybackKind::Live) | Some(PlaybackKind::Vod)
        ) {
            let subscriber_id = state.subscriber_id.take();
            {
                let mut registry = StreamRegistry::global().write();
                registry.unsubscribe(&stream_id, subscriber_id.as_deref());
                registry.remove_if_idle_transient(&stream_id);
            }
            if state.playback_kind == Some(PlaybackKind::Live) {
                emit_stream_event(
                    "stream.unsubscribe",
                    &stream_id,
                    EventData {
                        publisher: None,
                        online: Some(current_online(&stream_id)),
                    },
                );
            }
        }

        if let (Some(message_stream_id), Some(outbound_tx)) = (message_stream_id, outbound_tx) {
            send_command_message::on_status(
                outbound_tx,
                message_stream_id,
                "status",
                "NetStream.Play.Stop",
                "Stopped playing stream.",
            )?;
            send_control_message::stream_eof(outbound_tx, message_stream_id)?;
        }
    }

    state.subscriber_id = None;
    state.playback_kind = None;
    state.vod_source = None;
    state.vod_duration_ms = None;
    state.vod_playback_rate = 1.0;
    state.control.write().set_codecs(None, None);
    Ok(())
}
