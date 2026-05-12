use crate::core::registry::StreamRegistry;
use crate::media::hub::TrackKind;
use crate::protocols::rtmp::chunk::{send_media_message, OutboundPacket};
use crate::protocols::rtmp::session_state::SessionState;
use crate::protocols::rtmp::subscriber_control::{codec_matches, SubscriberControl};
use parking_lot::RwLock;
use std::sync::Arc;
use tokio::sync::mpsc;

pub fn send_bootstrap_with_control(
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
    message_stream_id: u32,
    stream_id: &str,
    subscriber_id: Option<&str>,
    descriptor: &crate::media::StreamDescriptor,
    control: &Arc<RwLock<SubscriberControl>>,
) -> anyhow::Result<()> {
    let control = control.read();
    let mut descriptor = descriptor.clone();
    descriptor.tracks.retain(|track| match track.kind {
        TrackKind::Video => {
            control.receive_video
                && control
                    .video_codec
                    .as_deref()
                    .is_none_or(|codec| codec_matches(track.codec, codec))
        }
        TrackKind::Audio => {
            control.receive_audio
                && control
                    .audio_codec
                    .as_deref()
                    .is_none_or(|codec| codec_matches(track.codec, codec))
        }
    });
    drop(control);

    for packet in crate::media::rtmp::bootstrap_messages(&descriptor) {
        send_counted_media_message(
            outbound_tx,
            packet,
            message_stream_id,
            stream_id,
            subscriber_id,
        )?;
    }
    Ok(())
}

pub fn send_counted_media_message(
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
    message: crate::protocols::rtmp::chunk::RtmpMessage,
    message_stream_id: u32,
    stream_id: &str,
    subscriber_id: Option<&str>,
) -> anyhow::Result<()> {
    let bytes = message.payload.len() as u64;
    send_media_message(outbound_tx, message, message_stream_id)?;
    StreamRegistry::global()
        .write()
        .add_subscriber_bytes(stream_id, subscriber_id, bytes);
    Ok(())
}

pub fn should_forward_frame(
    control: &Arc<RwLock<SubscriberControl>>,
    descriptor: Option<&crate::media::StreamDescriptor>,
    frame: &crate::media::EncodedFrame,
) -> bool {
    let control = control.read();
    if control.paused {
        return false;
    }
    match frame.track_id {
        crate::media::AUDIO_TRACK_ID => {
            control.receive_audio
                && control.audio_codec.as_deref().is_none_or(|codec| {
                    descriptor
                        .and_then(|descriptor| descriptor.track(frame.track_id))
                        .is_some_and(|track| codec_matches(track.codec, codec))
                })
        }
        crate::media::VIDEO_TRACK_ID => {
            control.receive_video
                && control.video_codec.as_deref().is_none_or(|codec| {
                    descriptor
                        .and_then(|descriptor| descriptor.track(frame.track_id))
                        .is_some_and(|track| codec_matches(track.codec, codec))
                })
        }
        _ => true,
    }
}

pub fn send_snapshot(
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
    message_stream_id: u32,
    snapshot: &crate::media::MediaHubSnapshot,
    stream_id: &str,
    subscriber_id: Option<&str>,
    control: Arc<RwLock<SubscriberControl>>,
) -> anyhow::Result<()> {
    if let Some(descriptor) = snapshot.descriptor.as_ref() {
        send_bootstrap_with_control(
            outbound_tx,
            message_stream_id,
            stream_id,
            subscriber_id,
            descriptor,
            &control,
        )?;
        for frame in &snapshot.frames {
            if should_forward_frame(&control, Some(descriptor), frame) {
                if let Some(packet) = crate::media::rtmp::message_from_frame(descriptor, frame) {
                    send_counted_media_message(
                        outbound_tx,
                        packet,
                        message_stream_id,
                        stream_id,
                        subscriber_id,
                    )?;
                }
            }
        }
    }
    Ok(())
}

pub fn allocate_stream_id(session: &mut SessionState) -> u32 {
    let stream_id = session.next_stream_id;
    session.next_stream_id += 1;
    session.streams.entry(stream_id).or_default();
    stream_id
}
