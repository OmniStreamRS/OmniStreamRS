use anyhow::Context;
use ffmpeg_next as ffmpeg;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::media::{
    EncodedFrame, MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, AUDIO_TRACK_ID,
    VIDEO_TRACK_ID,
};
use crate::protocols::vod::vod::{
    ensure_ffmpeg, find_vod_source, probe_media_info, probe_media_info_from_input,
    rescale_to_millis, TimeBase,
};
use crate::protocols::vod::vod_source::VodSource;
use crate::utils::config::VodConfig;

#[derive(Debug, Clone)]
struct VodTrack {
    stream_index: usize,
    track_id: u8,
    time_base: TimeBase,
    codec: MediaCodec,
}

#[derive(Debug, Clone, Default)]
struct VodLayout {
    video: Option<VodTrack>,
    audio: Option<VodTrack>,
}

pub(crate) fn find_rtsp_vod_source(config: &VodConfig, stream_id: &str) -> Option<VodSource> {
    let (app, stream_name) = stream_id.split_once('/')?;
    find_vod_source(config, app, stream_name)
}

pub(crate) fn probe_vod_descriptor(source: &VodSource) -> anyhow::Result<StreamDescriptor> {
    let media = probe_media_info(&source.path)?;
    descriptor_from_media(source.stream_id.clone(), media)
}

pub(crate) fn spawn_demux_task(
    source: VodSource,
    sender: mpsc::Sender<EncodedFrame>,
    start_ms: u32,
    duration_ms: Option<u32>,
) -> JoinHandle<anyhow::Result<()>> {
    tokio::task::spawn_blocking(move || demux_vod_frames(source, sender, start_ms, duration_ms))
}

fn demux_vod_frames(
    source: VodSource,
    sender: mpsc::Sender<EncodedFrame>,
    start_ms: u32,
    duration_ms: Option<u32>,
) -> anyhow::Result<()> {
    ensure_ffmpeg()?;
    let mut input = ffmpeg::format::input(&source.path)
        .with_context(|| format!("open RTSP VOD source {}", source.path.display()))?;
    let layout = probe_layout(&input)?;
    if start_ms > 0 {
        let position = i64::from(start_ms) * 1000;
        input.seek(position, ..position).context("seek RTSP VOD")?;
    }
    let mut origin_ms = None;
    for (stream, packet) in input.packets() {
        let Some(mut frame) = packet_to_frame(&layout, stream.index(), &stream, &packet) else {
            continue;
        };
        let origin = *origin_ms.get_or_insert(frame.dts_ms.min(frame.pts_ms));
        let relative_dts = frame.dts_ms.saturating_sub(origin);
        let relative_pts = frame.pts_ms.saturating_sub(origin);
        if let Some(duration_ms) = duration_ms {
            if relative_pts > duration_ms {
                break;
            }
        }
        frame.dts_ms = relative_dts;
        frame.pts_ms = relative_pts;
        if sender.blocking_send(frame).is_err() {
            break;
        }
    }
    Ok(())
}

fn probe_layout(input: &ffmpeg::format::context::Input) -> anyhow::Result<VodLayout> {
    let media = probe_media_info_from_input(input);
    let mut layout = VodLayout::default();

    if let Some(video) = media.video {
        if let Some(codec) = video_codec(&video.codec_name) {
            layout.video = Some(VodTrack {
                stream_index: video.stream_index,
                track_id: VIDEO_TRACK_ID,
                time_base: video.time_base,
                codec,
            });
        }
    }

    if let Some(audio) = media.audio {
        if let Some(codec) = audio_codec(&audio.codec_name) {
            layout.audio = Some(VodTrack {
                stream_index: audio.stream_index,
                track_id: AUDIO_TRACK_ID,
                time_base: audio.time_base,
                codec,
            });
        }
    }

    if layout.video.is_none() && layout.audio.is_none() {
        anyhow::bail!("recording does not contain an RTSP-supported stream");
    }
    Ok(layout)
}

fn descriptor_from_media(
    stream_id: String,
    media: crate::protocols::vod::vod::MediaInfo,
) -> anyhow::Result<StreamDescriptor> {
    let mut descriptor = StreamDescriptor {
        stream_id,
        ..StreamDescriptor::default()
    };

    if let Some(video) = media.video {
        if let Some(codec) = video_codec(&video.codec_name) {
            descriptor.tracks.push(TrackDescriptor {
                track_id: VIDEO_TRACK_ID,
                kind: TrackKind::Video,
                codec,
                clock_rate: 90_000,
                channels: None,
                width: Some(video.width),
                height: Some(video.height),
                fps: video.fps,
                bitrate: video.bitrate,
                decoder_config: video.extradata,
            });
        }
    }

    if let Some(audio) = media.audio {
        if let Some(codec) = audio_codec(&audio.codec_name) {
            descriptor.tracks.push(TrackDescriptor {
                track_id: AUDIO_TRACK_ID,
                kind: TrackKind::Audio,
                codec,
                clock_rate: if codec == MediaCodec::Opus {
                    48_000
                } else {
                    audio.sample_rate
                },
                channels: Some(audio.channels),
                width: None,
                height: None,
                fps: None,
                bitrate: audio.bitrate,
                decoder_config: audio.extradata,
            });
        }
    }

    if descriptor.tracks.is_empty() {
        anyhow::bail!("recording does not contain an RTSP-supported stream");
    }
    Ok(descriptor)
}

fn packet_to_frame(
    layout: &VodLayout,
    stream_index: usize,
    stream: &ffmpeg::format::stream::Stream<'_>,
    packet: &ffmpeg::Packet,
) -> Option<EncodedFrame> {
    if let Some(track) = layout
        .video
        .as_ref()
        .filter(|track| track.stream_index == stream_index)
    {
        let pts_ms = packet_timestamp_ms(packet, stream, track.time_base)?;
        let dts_ms = packet
            .dts()
            .map(|dts| rescale_to_millis(dts, track.time_base))
            .unwrap_or(pts_ms);
        let payload = video_payload(track.codec, packet.data()?)?;
        return Some(EncodedFrame {
            track_id: track.track_id,
            dts_ms,
            pts_ms,
            keyframe: packet.is_key(),
            payload,
        });
    }

    if let Some(track) = layout
        .audio
        .as_ref()
        .filter(|track| track.stream_index == stream_index)
    {
        let pts_ms = packet_timestamp_ms(packet, stream, track.time_base)?;
        return Some(EncodedFrame {
            track_id: track.track_id,
            dts_ms: pts_ms,
            pts_ms,
            keyframe: false,
            payload: packet.data()?.to_vec(),
        });
    }

    None
}

fn packet_timestamp_ms(
    packet: &ffmpeg::Packet,
    _stream: &ffmpeg::format::stream::Stream<'_>,
    time_base: TimeBase,
) -> Option<u32> {
    packet
        .pts()
        .or_else(|| packet.dts())
        .map(|timestamp| rescale_to_millis(timestamp, time_base))
}

fn video_payload(codec: MediaCodec, data: &[u8]) -> Option<Vec<u8>> {
    if matches!(codec, MediaCodec::Avc | MediaCodec::H264 | MediaCodec::Hevc) {
        if let Some(converted) = annexb_to_length_prefixed(data) {
            return Some(converted);
        }
    }
    Some(data.to_vec())
}

fn annexb_to_length_prefixed(data: &[u8]) -> Option<Vec<u8>> {
    let starts = annexb_start_codes(data);
    if starts.is_empty() {
        return None;
    }

    let mut out = Vec::with_capacity(data.len());
    for (index, (start, code_len)) in starts.iter().copied().enumerate() {
        let nal_start = start + code_len;
        let nal_end = starts
            .get(index + 1)
            .map(|(next_start, _)| *next_start)
            .unwrap_or(data.len());
        if nal_start >= nal_end {
            continue;
        }
        let nal = trim_trailing_zeros(&data[nal_start..nal_end]);
        if nal.is_empty() {
            continue;
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    (!out.is_empty()).then_some(out)
}

fn annexb_start_codes(data: &[u8]) -> Vec<(usize, usize)> {
    let mut starts = Vec::new();
    let mut index = 0usize;
    while index + 3 <= data.len() {
        if data[index..].starts_with(&[0, 0, 1]) {
            starts.push((index, 3));
            index += 3;
        } else if index + 4 <= data.len() && data[index..].starts_with(&[0, 0, 0, 1]) {
            starts.push((index, 4));
            index += 4;
        } else {
            index += 1;
        }
    }
    starts
}

fn trim_trailing_zeros(mut data: &[u8]) -> &[u8] {
    while data.last() == Some(&0) {
        data = &data[..data.len() - 1];
    }
    data
}

pub(crate) fn parse_range_header(value: Option<&str>) -> Option<(u32, Option<u32>)> {
    let value = value?.trim();
    let value = value.strip_prefix("npt=")?;
    let (start, end) = value.split_once('-').unwrap_or((value, ""));
    let start_ms = parse_npt_ms(start)?;
    let duration_ms = if end.trim().is_empty() {
        None
    } else {
        let end_ms = parse_npt_ms(end)?;
        Some(end_ms.saturating_sub(start_ms))
    };
    Some((start_ms, duration_ms))
}

pub(crate) fn parse_scale_header(value: Option<&str>) -> f64 {
    let Some(value) = value else {
        return 1.0;
    };
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
        .map(|value| value.clamp(0.25, 4.0))
        .unwrap_or(1.0)
}

fn parse_npt_ms(value: &str) -> Option<u32> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("now") {
        return Some(0);
    }
    let seconds = value.parse::<f64>().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    Some((seconds * 1000.0).round().min(u32::MAX as f64) as u32)
}

fn video_codec(name: &str) -> Option<MediaCodec> {
    match name {
        "AVC/H.264" => Some(MediaCodec::Avc),
        "HEVC/H.265" => Some(MediaCodec::Hevc),
        _ => None,
    }
}

fn audio_codec(name: &str) -> Option<MediaCodec> {
    match name {
        "AAC" => Some(MediaCodec::Aac),
        "OPUS" => Some(MediaCodec::Opus),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_range_header, parse_scale_header};

    #[test]
    fn parses_npt_range_header() {
        assert_eq!(parse_range_header(Some("npt=10.5-")), Some((10_500, None)));
        assert_eq!(
            parse_range_header(Some("npt=10-12.5")),
            Some((10_000, Some(2_500)))
        );
        assert_eq!(parse_range_header(Some("clock=abc")), None);
    }

    #[test]
    fn parses_scale_header_with_bounds() {
        assert_eq!(parse_scale_header(Some("2")), 2.0);
        assert_eq!(parse_scale_header(Some("8")), 4.0);
        assert_eq!(parse_scale_header(Some("0")), 1.0);
        assert_eq!(parse_scale_header(None), 1.0);
    }
}
