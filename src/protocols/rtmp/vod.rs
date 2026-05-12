//! RTMP VOD playback backed by `ffmpeg-next`.
//!
//! The VOD path opens a local recording with FFmpeg, demuxes H.264/AAC packets,
//! converts them into RTMP/FLV payloads, and paces them out like a normal RTMP
//! playback session.
//! RTMP VOD playback backed by `ffmpeg-next`.
//!
//! The VOD path opens a local recording with FFmpeg, demuxes H.264/AAC packets,
//! converts them into RTMP/FLV payloads, and paces them out like a normal RTMP
//! playback session.

use super::amf0::{encode_values, Amf0Value};
use super::chunk::{
    send_command_message, send_control_message, OutboundPacket, RtmpMessage, MSG_AUDIO,
    MSG_DATA_AMF0, MSG_VIDEO,
};

use crate::core::playback_kind::PlaybackKind;
use crate::media::hub::MediaCodec;
use crate::protocols::rtmp::session_state::SessionState;
use crate::protocols::rtmp::subscriber_control::{codec_matches, SubscriberControl};
use crate::protocols::rtmp::transcode::{
    stream_vod_transcoded, vod_request_needs_transcode, TranscodeOptions,
};
use crate::protocols::rtmp::utils::send_counted_media_message;
use crate::protocols::vod::seek_out_come::SeekOutcome;
use crate::protocols::vod::vod::{
    ensure_ffmpeg, find_vod_source, load_vod_asset_index, probe_media_info_from_input,
    rescale_to_millis, TimeBase,
};
use crate::protocols::vod::vod_source::VodSource;
use crate::utils::config::{RtmpConfig, VodConfig};
use anyhow::{anyhow, Context};
use ffmpeg_next as ffmpeg;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

#[derive(Clone)]
struct VideoStream {
    index: usize,
    time_base: ffmpeg::Rational,
    width: u32,
    height: u32,
    extradata: Vec<u8>,
}

#[derive(Clone)]
struct AudioStream {
    index: usize,
    time_base: ffmpeg::Rational,
    sample_rate: u32,
    channels: u16,
    extradata: Vec<u8>,
}

#[derive(Clone, Default)]
struct MediaLayout {
    video: Option<VideoStream>,
    audio: Option<AudioStream>,
    duration_ms: Option<u32>,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct VodAsset {
    pub stream_id: String,
    pub stream_name: String,
    pub relative_path: String,
    pub extension: String,
    pub size_bytes: u64,
    pub duration_ms: Option<u32>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    pub video_bitrate: Option<u32>,
    pub audio_bitrate: Option<u32>,
}

pub(crate) fn find_vod_source_rtmp(
    config: &VodConfig,
    app: &str,
    stream_name: &str,
) -> Option<VodSource> {
    find_vod_source(config, app, stream_name)
}

#[allow(dead_code)]
pub fn list_vod_assets(config: &VodConfig) -> anyhow::Result<Vec<VodAsset>> {
    Ok(load_vod_asset_index(config)?
        .assets
        .into_iter()
        .map(|asset| VodAsset {
            stream_id: asset.stream_id,
            stream_name: asset.stream_name,
            relative_path: asset.relative_path,
            extension: asset.extension,
            size_bytes: asset.size_bytes,
            duration_ms: asset.duration_ms,
            video_codec: asset.video_codec,
            audio_codec: asset.audio_codec,
            width: asset.width,
            height: asset.height,
            fps: asset.fps,
            video_bitrate: asset.video_bitrate,
            audio_bitrate: asset.audio_bitrate,
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_vod_task(
    config: VodConfig,
    source: VodSource,
    start_ms: u32,
    duration_ms: Option<u32>,
    playback_rate: f64,
    control: Arc<RwLock<SubscriberControl>>,
    tx: mpsc::UnboundedSender<OutboundPacket>,
    message_stream_id: u32,
    subscriber_id: Option<String>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let worker_source = source.clone();
        let worker_tx = tx.clone();
        let task = tokio::task::spawn_blocking(move || {
            stream_recording(
                &config,
                &worker_source,
                start_ms,
                duration_ms,
                playback_rate,
                Arc::clone(&control),
                worker_tx,
                message_stream_id,
                subscriber_id.clone(),
            )
        });

        match task.await {
            Ok(Ok(())) => {
                let _ = send_command_message::on_status(
                    &tx,
                    message_stream_id,
                    "status",
                    "NetStream.Play.Complete",
                    "Playback completed.",
                );
            }
            Ok(Err(error)) => {
                tracing::warn!(
                    %error,
                    path = %source.path.display(),
                    "failed to stream recorded asset"
                );
                let _ = send_command_message::on_status(
                    &tx,
                    message_stream_id,
                    "error",
                    "NetStream.Play.Failed",
                    "Failed to play recorded stream.",
                );
            }
            Err(error) => {
                tracing::warn!(%error, "recorded playback task panicked");
                let _ = send_command_message::on_status(
                    &tx,
                    message_stream_id,
                    "error",
                    "NetStream.Play.Failed",
                    "Recorded playback worker crashed.",
                );
            }
        }

        let _ = send_command_message::on_status(
            &tx,
            message_stream_id,
            "status",
            "NetStream.Play.Stop",
            "Stopped playing stream.",
        );
        let _ = send_control_message::stream_eof(&tx, message_stream_id);
    })
}

#[allow(clippy::too_many_arguments)]
fn stream_recording(
    _config: &VodConfig,
    source: &VodSource,
    start_ms: u32,
    duration_ms: Option<u32>,
    playback_rate: f64,
    control: Arc<RwLock<SubscriberControl>>,
    tx: mpsc::UnboundedSender<OutboundPacket>,
    message_stream_id: u32,
    subscriber_id: Option<String>,
) -> anyhow::Result<()> {
    ensure_ffmpeg()?;

    let mut input =
        ffmpeg::format::input(&source.path).context("open recording with ffmpeg-next")?;
    let control_snapshot = control.read().clone();
    if vod_request_needs_transcode(
        control_snapshot.video_codec.as_deref(),
        control_snapshot.audio_codec.as_deref(),
    ) {
        return stream_vod_transcoded(
            &source.path,
            start_ms,
            duration_ms,
            TranscodeOptions {
                video_codec: control_snapshot.video_codec,
                audio_codec: control_snapshot.audio_codec,
                receive_video: control_snapshot.receive_video,
                receive_audio: control_snapshot.receive_audio,
                playback_rate,
            },
            control,
            tx,
            message_stream_id,
            &source.stream_id,
            subscriber_id.as_deref(),
        );
    }
    let layout = probe_layout(&mut input)?;

    if start_ms > 0 {
        let position = i64::from(start_ms) * 1000;
        input.seek(position, ..position).context("seek recording")?;
    }

    send_bootstrap_messages(
        &layout,
        &control,
        &tx,
        message_stream_id,
        &source.stream_id,
        subscriber_id.as_deref(),
    )?;

    let mut playback_origin = None;
    let mut wall_origin = None;
    let mut paused_total = Duration::ZERO;

    for (stream, packet) in input.packets() {
        let Some(mut message) = packet_to_message(&layout, &stream, &packet) else {
            continue;
        };

        if playback_origin.is_none() {
            playback_origin = Some(message.timestamp);
            wall_origin = Some(Instant::now());
        }
        let base_timestamp = playback_origin.unwrap_or_default();
        let media_timestamp = message.timestamp.saturating_sub(base_timestamp);

        if let Some(max_duration) = duration_ms {
            if media_timestamp > max_duration {
                break;
            }
        }

        message.timestamp = scale_playback_timestamp(media_timestamp, playback_rate);

        wait_until_resumed(&control, &mut paused_total);
        pace_packet(
            message.timestamp,
            wall_origin.expect("wall origin"),
            paused_total,
        );

        if should_forward(&control, &message) {
            send_counted_media_message(
                &tx,
                message,
                message_stream_id,
                &source.stream_id,
                subscriber_id.as_deref(),
            )?;
        }
    }

    Ok(())
}

fn send_bootstrap_messages(
    layout: &MediaLayout,
    control: &Arc<RwLock<SubscriberControl>>,
    tx: &mpsc::UnboundedSender<OutboundPacket>,
    message_stream_id: u32,
    stream_id: &str,
    subscriber_id: Option<&str>,
) -> anyhow::Result<()> {
    let control = control.read().clone();
    if let Some(metadata) = metadata_message(layout, &control) {
        send_counted_media_message(tx, metadata, message_stream_id, stream_id, subscriber_id)?;
    }
    if control.receive_video
        && control
            .video_codec
            .as_deref()
            .is_none_or(|codec| codec_matches(MediaCodec::Avc, codec))
    {
        if let Some(video) = &layout.video {
            send_counted_media_message(
                tx,
                video_sequence_header(video),
                message_stream_id,
                stream_id,
                subscriber_id,
            )?;
        }
    }
    if control.receive_audio
        && control
            .audio_codec
            .as_deref()
            .is_none_or(|codec| codec_matches(MediaCodec::Aac, codec))
    {
        if let Some(audio) = &layout.audio {
            send_counted_media_message(
                tx,
                audio_sequence_header(audio),
                message_stream_id,
                stream_id,
                subscriber_id,
            )?;
        }
    }
    Ok(())
}

fn metadata_message(layout: &MediaLayout, control: &SubscriberControl) -> Option<RtmpMessage> {
    let mut data = HashMap::new();

    if let Some(duration_ms) = layout.duration_ms {
        data.insert(
            "duration".to_string(),
            Amf0Value::Number(duration_ms as f64 / 1000.0),
        );
    }
    if control.receive_video
        && control
            .video_codec
            .as_deref()
            .is_none_or(|codec| codec_matches(MediaCodec::Avc, codec))
    {
        if let Some(video) = &layout.video {
            data.insert("width".to_string(), Amf0Value::Number(video.width as f64));
            data.insert("height".to_string(), Amf0Value::Number(video.height as f64));
            data.insert("videocodecid".to_string(), Amf0Value::Number(7.0));
        }
    }
    if control.receive_audio
        && control
            .audio_codec
            .as_deref()
            .is_none_or(|codec| codec_matches(MediaCodec::Aac, codec))
    {
        if let Some(audio) = &layout.audio {
            data.insert(
                "audiosamplerate".to_string(),
                Amf0Value::Number(audio.sample_rate as f64),
            );
            data.insert(
                "audiochannels".to_string(),
                Amf0Value::Number(audio.channels as f64),
            );
            data.insert("audiocodecid".to_string(), Amf0Value::Number(10.0));
        }
    }

    if data.is_empty() {
        return None;
    }

    Some(RtmpMessage {
        timestamp: 0,
        message_type_id: MSG_DATA_AMF0,
        message_stream_id: 0,
        payload: encode_values(&[
            Amf0Value::String("@setDataFrame".into()),
            Amf0Value::String("onMetaData".into()),
            Amf0Value::EcmaArray(data),
        ]),
    })
}

fn video_sequence_header(video: &VideoStream) -> RtmpMessage {
    let mut payload = Vec::with_capacity(5 + video.extradata.len());
    payload.push(0x17);
    payload.push(0x00);
    payload.extend_from_slice(&[0x00, 0x00, 0x00]);
    payload.extend_from_slice(&video.extradata);

    RtmpMessage {
        timestamp: 0,
        message_type_id: MSG_VIDEO,
        message_stream_id: 0,
        payload,
    }
}

fn audio_sequence_header(audio: &AudioStream) -> RtmpMessage {
    let mut payload = Vec::with_capacity(2 + audio.extradata.len());
    payload.push(aac_sound_header(audio.sample_rate, audio.channels));
    payload.push(0x00);
    payload.extend_from_slice(&audio.extradata);

    RtmpMessage {
        timestamp: 0,
        message_type_id: MSG_AUDIO,
        message_stream_id: 0,
        payload,
    }
}

fn packet_to_message(
    layout: &MediaLayout,
    stream: &ffmpeg::format::stream::Stream<'_>,
    packet: &ffmpeg::Packet,
) -> Option<RtmpMessage> {
    let data = packet.data()?.to_vec();

    if let Some(video) = &layout.video {
        if stream.index() == video.index {
            let dts_ms =
                rescale_to_millis_rtmp(packet.dts().or_else(|| packet.pts())?, video.time_base);
            let pts_ms =
                rescale_to_millis_rtmp(packet.pts().or_else(|| packet.dts())?, video.time_base);
            let composition_time = (pts_ms as i64 - dts_ms as i64).clamp(-8_388_608, 8_388_607);

            let mut payload = Vec::with_capacity(5 + data.len());
            payload.push(if packet.is_key() { 0x17 } else { 0x27 });
            payload.push(0x01);
            payload.extend_from_slice(&signed_i24(composition_time as i32));
            payload.extend_from_slice(&data);

            return Some(RtmpMessage {
                timestamp: dts_ms,
                message_type_id: MSG_VIDEO,
                message_stream_id: 0,
                payload,
            });
        }
    }

    if let Some(audio) = &layout.audio {
        if stream.index() == audio.index {
            let timestamp =
                rescale_to_millis_rtmp(packet.pts().or_else(|| packet.dts())?, audio.time_base);
            let mut payload = Vec::with_capacity(2 + data.len());
            payload.push(aac_sound_header(audio.sample_rate, audio.channels));
            payload.push(0x01);
            payload.extend_from_slice(&data);

            return Some(RtmpMessage {
                timestamp,
                message_type_id: MSG_AUDIO,
                message_stream_id: 0,
                payload,
            });
        }
    }

    None
}

fn probe_layout(input: &mut ffmpeg::format::context::Input) -> anyhow::Result<MediaLayout> {
    let media: crate::protocols::vod::vod::MediaInfo = probe_media_info_from_input(input);
    let mut layout = MediaLayout::default();

    if let Some(video) = media.video.filter(|video| video.codec_name == "AVC/H.264") {
        layout.video = Some(VideoStream {
            index: video.stream_index,
            time_base: video.time_base.as_ffmpeg_rational(),
            width: video.width,
            height: video.height,
            extradata: video.extradata,
        });
    }

    if let Some(audio) = media.audio.filter(|audio| audio.codec_name == "AAC") {
        layout.audio = Some(AudioStream {
            index: audio.stream_index,
            time_base: audio.time_base.as_ffmpeg_rational(),
            sample_rate: audio.sample_rate,
            channels: audio.channels,
            extradata: audio.extradata,
        });
    }

    if layout.video.is_none() && layout.audio.is_none() {
        return Err(anyhow!(
            "recording does not contain a supported H.264 video or AAC audio stream"
        ));
    }

    layout.duration_ms = media.duration_ms;
    Ok(layout)
}

fn rescale_to_millis_rtmp(value: i64, time_base: ffmpeg::Rational) -> u32 {
    let common_tb = TimeBase {
        num: time_base.numerator(),
        den: time_base.denominator(),
    };
    rescale_to_millis(value, common_tb)
}

fn pace_packet(timestamp_ms: u32, started_at: Instant, paused_total: Duration) {
    let target = Duration::from_millis(timestamp_ms as u64);
    let elapsed = started_at.elapsed().saturating_sub(paused_total);
    if target > elapsed {
        thread::sleep(target - elapsed);
    }
}

fn scale_playback_timestamp(timestamp_ms: u32, playback_rate: f64) -> u32 {
    let rate = if playback_rate.is_finite() && playback_rate > 0.0 {
        playback_rate
    } else {
        1.0
    };
    ((timestamp_ms as f64) / rate)
        .round()
        .clamp(0.0, u32::MAX as f64) as u32
}

fn wait_until_resumed(control: &Arc<RwLock<SubscriberControl>>, paused_total: &mut Duration) {
    let mut pause_started = None;
    let mut sleep_ms = 1u64;
    const MAX_SLEEP_MS: u64 = 10;

    while control.read().paused {
        if pause_started.is_none() {
            pause_started = Some(Instant::now());
        }
        thread::sleep(Duration::from_millis(sleep_ms));
        // Exponential backoff: 1ms -> 2ms -> 4ms -> 8ms -> 10ms
        sleep_ms = (sleep_ms * 2).min(MAX_SLEEP_MS);
    }

    if let Some(started_at) = pause_started {
        *paused_total += started_at.elapsed();
    }
}

fn should_forward(control: &Arc<RwLock<SubscriberControl>>, packet: &RtmpMessage) -> bool {
    let control = control.read();
    match packet.message_type_id {
        MSG_AUDIO => {
            control.receive_audio
                && control
                    .audio_codec
                    .as_deref()
                    .is_none_or(|codec| codec_matches(MediaCodec::Aac, codec))
        }
        MSG_VIDEO => {
            control.receive_video
                && control
                    .video_codec
                    .as_deref()
                    .is_none_or(|codec| codec_matches(MediaCodec::Avc, codec))
        }
        _ => true,
    }
}

fn aac_sound_header(sample_rate: u32, channels: u16) -> u8 {
    let rate_bits = if sample_rate >= 44_000 {
        0b11
    } else if sample_rate >= 22_000 {
        0b10
    } else if sample_rate >= 11_000 {
        0b01
    } else {
        0b00
    };
    let channel_bit = u8::from(channels > 1);
    (10 << 4) | (rate_bits << 2) | (1 << 1) | channel_bit
}

fn signed_i24(value: i32) -> [u8; 3] {
    [
        ((value >> 16) & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        (value & 0xFF) as u8,
    ]
}

/// Restart a recorded-file playback session from a new absolute timestamp.
pub fn restart_vod_playback(
    session: &mut SessionState,
    config: &RtmpConfig,
    message_stream_id: u32,
    offset_ms: u32,
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
) -> anyhow::Result<SeekOutcome> {
    let Some(state) = session.streams.get_mut(&message_stream_id) else {
        return Ok(SeekOutcome::Unsupported);
    };
    if state.playback_kind != Some(PlaybackKind::Vod) {
        return Ok(SeekOutcome::Unsupported);
    }

    let Some(source) = state.vod_source.clone() else {
        return Ok(SeekOutcome::Unsupported);
    };
    if let Some(duration_ms) = state.vod_duration_ms {
        if duration_ms > 0 && offset_ms >= duration_ms {
            return Ok(SeekOutcome::InvalidTime);
        }
    }
    if let Some(task) = state.subscriber_task.take() {
        task.abort();
    }

    state.control.write().paused = false;
    state.subscriber_task = Some(spawn_vod_task(
        config.vod.clone(),
        source,
        offset_ms,
        None,
        state.vod_playback_rate,
        Arc::clone(&state.control),
        outbound_tx.clone(),
        message_stream_id,
        state.subscriber_id.clone(),
    ));
    Ok(SeekOutcome::Restarted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocols::rtmp::chunk::{MSG_AUDIO, MSG_DATA_AMF0, MSG_VIDEO};
    use parking_lot::RwLock;
    use std::path::Path;
    use std::sync::Arc;
    use tokio::sync::mpsc;

    #[test]
    fn find_vod_source_resolves_record_file() {
        if !Path::new("record/test.mp4").is_file() {
            return;
        }

        let config = VodConfig {
            enable: true,
            ..VodConfig::default()
        };
        let source =
            find_vod_source_rtmp(&config, "record", "test").expect("expected test recording");

        assert_eq!(source.stream_id, "record/test");
        assert!(source.path.ends_with(Path::new("record").join("test.mp4")));
        assert!(source.duration_ms.is_some());
    }

    #[test]
    fn stream_recording_emits_bootstrap_packets() {
        if !Path::new("record/test.mp4").is_file() {
            return;
        }

        let (tx, mut rx) = mpsc::unbounded_channel();
        let result = stream_recording(
            &VodConfig::default(),
            &VodSource {
                stream_id: "record/test".into(),
                path: Path::new("record/test.mp4").to_path_buf(),
                duration_ms: None,
                media_info: None,
            },
            1_000,
            Some(0),
            1.0,
            Arc::new(RwLock::new(SubscriberControl::default())),
            tx,
            1,
            None,
        );

        assert!(result.is_ok(), "stream_recording failed: {result:?}");

        let packets: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(
            packets.iter().any(|packet| matches!(
                packet.message_type_id,
                MSG_DATA_AMF0 | MSG_AUDIO | MSG_VIDEO
            )),
            "expected bootstrap metadata or sequence headers"
        );
    }

    #[test]
    fn scale_playback_timestamp_applies_vod_rate() {
        assert_eq!(scale_playback_timestamp(2_000, 2.0), 1_000);
        assert_eq!(scale_playback_timestamp(2_000, 0.5), 4_000);
        assert_eq!(scale_playback_timestamp(2_000, 0.0), 2_000);
    }

    #[test]
    fn list_vod_assets_returns_duration_metadata() {
        if !Path::new("record/test.mp4").is_file() {
            return;
        }

        let config = VodConfig {
            enable: true,
            ..VodConfig::default()
        };
        let assets = list_vod_assets(&config).expect("list vod assets");
        let maybe_test = assets.iter().find(|v| v.stream_name == "test");
        assert!(maybe_test.is_some(), "expected test recording in VOD list");
        let test = maybe_test.expect("checked above");
        assert_eq!(test.stream_id, "record/test");
        assert!(!test.relative_path.is_empty());
        assert!(!test.extension.is_empty());
        assert!(test.size_bytes > 0);
        assert!(test.duration_ms.is_some());
        assert!(test.video_codec.is_some() || test.audio_codec.is_some());
        let _ = (
            test.width,
            test.height,
            test.fps,
            test.video_bitrate,
            test.audio_bitrate,
        );
    }
}
