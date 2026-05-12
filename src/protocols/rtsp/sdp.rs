use base64::Engine;

use crate::media::codecs::{
    avcc_sample_entry, build_avcc, parse_aac_audio_specific_config, parse_hex, parse_hvcc,
};
use crate::media::{
    MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, AUDIO_TRACK_ID, VIDEO_TRACK_ID,
};

pub const H264_PAYLOAD_TYPE: u8 = 96;
pub const AAC_PAYLOAD_TYPE: u8 = 97;
pub const H265_PAYLOAD_TYPE: u8 = 98;
pub const OPUS_PAYLOAD_TYPE: u8 = 99;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtspTrack {
    pub track_id: u8,
    pub kind: TrackKind,
    pub codec: MediaCodec,
    pub payload_type: u8,
    pub clock_rate: u32,
    pub channels: Option<u16>,
    pub control: String,
}

pub fn supported_tracks(descriptor: &StreamDescriptor) -> Vec<RtspTrack> {
    descriptor
        .tracks
        .iter()
        .filter_map(track_from_descriptor)
        .collect()
}

pub fn build_sdp(
    descriptor: &StreamDescriptor,
    content_base: &str,
    duration_ms: Option<u32>,
) -> Option<(String, Vec<RtspTrack>)> {
    let tracks = supported_tracks(descriptor);
    if tracks.is_empty() {
        return None;
    }

    let mut out = String::new();
    out.push_str("v=0\r\n");
    out.push_str("o=- 0 0 IN IP4 0.0.0.0\r\n");
    out.push_str(&format!("s={}\r\n", descriptor.stream_id));
    out.push_str("c=IN IP4 0.0.0.0\r\n");
    out.push_str("t=0 0\r\n");
    out.push_str("a=control:*\r\n");
    out.push_str(&format!("a=range:{}\r\n", format_npt_range(0, duration_ms)));
    out.push_str(&format!(
        "a=tool:OmniStreamRS\r\na=type:broadcast\r\na=content-base:{}\r\n",
        content_base
    ));

    for track in &tracks {
        let descriptor_track = descriptor.track(track.track_id)?;
        match (track.kind, track.codec) {
            (TrackKind::Video, MediaCodec::Avc | MediaCodec::H264) => {
                append_h264_media(&mut out, descriptor_track, track)?
            }
            (TrackKind::Video, MediaCodec::Hevc) => {
                append_h265_media(&mut out, descriptor_track, track)
            }
            (TrackKind::Audio, MediaCodec::Aac) => {
                append_aac_media(&mut out, descriptor_track, track)?
            }
            (TrackKind::Audio, MediaCodec::Opus) => append_opus_media(&mut out, track),
            _ => return None,
        }
    }

    Some((out, tracks))
}

pub fn format_npt_range(start_ms: u32, duration_ms: Option<u32>) -> String {
    let start_secs = start_ms as f64 / 1000.0;
    match duration_ms {
        Some(duration_ms) => {
            let end_ms = start_ms.saturating_add(duration_ms);
            let end_secs = end_ms as f64 / 1000.0;
            format!("npt={start_secs:.3}-{end_secs:.3}")
        }
        None => format!("npt={start_secs:.3}-"),
    }
}

pub fn parse_announce_sdp(
    stream_id: &str,
    sdp: &str,
) -> Option<(StreamDescriptor, Vec<RtspTrack>)> {
    let mut descriptor = StreamDescriptor {
        stream_id: stream_id.to_string(),
        ..StreamDescriptor::default()
    };
    let mut tracks = Vec::new();
    let mut current = SdpMedia::default();
    let mut next_video_id = VIDEO_TRACK_ID;
    let mut next_audio_id = AUDIO_TRACK_ID;

    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("m=") {
            finish_sdp_media(
                &mut descriptor,
                &mut tracks,
                &mut current,
                &mut next_video_id,
                &mut next_audio_id,
            );
            current = SdpMedia::from_media_line(rest);
        } else if let Some(rest) = line.strip_prefix("a=rtpmap:") {
            current.apply_rtpmap(rest);
        } else if let Some(rest) = line.strip_prefix("a=fmtp:") {
            current.apply_fmtp(rest);
        } else if let Some(rest) = line.strip_prefix("a=control:") {
            current.control = Some(rest.trim().to_string());
        }
    }

    finish_sdp_media(
        &mut descriptor,
        &mut tracks,
        &mut current,
        &mut next_video_id,
        &mut next_audio_id,
    );

    (!descriptor.tracks.is_empty()).then_some((descriptor, tracks))
}

fn track_from_descriptor(track: &TrackDescriptor) -> Option<RtspTrack> {
    match (track.kind, track.codec) {
        (TrackKind::Video, MediaCodec::Avc | MediaCodec::H264) => Some(RtspTrack {
            track_id: track.track_id,
            kind: track.kind,
            codec: track.codec,
            payload_type: H264_PAYLOAD_TYPE,
            clock_rate: 90_000,
            channels: None,
            control: format!("trackID={}", track.track_id),
        }),
        (TrackKind::Video, MediaCodec::Hevc) => Some(RtspTrack {
            track_id: track.track_id,
            kind: track.kind,
            codec: track.codec,
            payload_type: H265_PAYLOAD_TYPE,
            clock_rate: 90_000,
            channels: None,
            control: format!("trackID={}", track.track_id),
        }),
        (TrackKind::Audio, MediaCodec::Aac) => Some(RtspTrack {
            track_id: track.track_id,
            kind: track.kind,
            codec: track.codec,
            payload_type: AAC_PAYLOAD_TYPE,
            clock_rate: track.clock_rate,
            channels: track.channels,
            control: format!("trackID={}", track.track_id),
        }),
        (TrackKind::Audio, MediaCodec::Opus) => Some(RtspTrack {
            track_id: track.track_id,
            kind: track.kind,
            codec: track.codec,
            payload_type: OPUS_PAYLOAD_TYPE,
            clock_rate: 48_000,
            channels: track.channels.or(Some(2)),
            control: format!("trackID={}", track.track_id),
        }),
        _ => None,
    }
}

#[derive(Debug, Default)]
struct SdpMedia {
    kind: Option<TrackKind>,
    payload_type: Option<u8>,
    encoding: Option<String>,
    clock_rate: Option<u32>,
    channels: Option<u16>,
    control: Option<String>,
    fmtp: HashMap<String, String>,
}

use std::collections::HashMap;

impl SdpMedia {
    fn from_media_line(line: &str) -> Self {
        let mut parts = line.split_whitespace();
        let kind = match parts.next() {
            Some("video") => Some(TrackKind::Video),
            Some("audio") => Some(TrackKind::Audio),
            _ => None,
        };
        let payload_type = parts.nth(2).and_then(|value| value.parse().ok());
        Self {
            kind,
            payload_type,
            ..Self::default()
        }
    }

    fn apply_rtpmap(&mut self, value: &str) {
        let Some((payload_type, spec)) = value.split_once(char::is_whitespace) else {
            return;
        };
        if self.payload_type.is_none() {
            self.payload_type = payload_type.trim().parse().ok();
        }
        let mut parts = spec.trim().split('/');
        self.encoding = parts.next().map(|value| value.to_ascii_uppercase());
        self.clock_rate = parts.next().and_then(|value| value.parse().ok());
        self.channels = parts.next().and_then(|value| value.parse().ok());
    }

    fn apply_fmtp(&mut self, value: &str) {
        let Some((_payload_type, params)) = value.split_once(char::is_whitespace) else {
            return;
        };
        for part in params.split(';') {
            if let Some((name, value)) = part.trim().split_once('=') {
                self.fmtp
                    .insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
            }
        }
    }
}

fn finish_sdp_media(
    descriptor: &mut StreamDescriptor,
    tracks: &mut Vec<RtspTrack>,
    current: &mut SdpMedia,
    next_video_id: &mut u8,
    next_audio_id: &mut u8,
) {
    let Some(kind) = current.kind else {
        return;
    };
    let Some(payload_type) = current.payload_type else {
        return;
    };
    let track_id = current
        .control
        .as_deref()
        .and_then(track_id_from_control)
        .unwrap_or_else(|| match kind {
            TrackKind::Video => {
                let value = *next_video_id;
                *next_video_id = next_video_id.saturating_add(2);
                value
            }
            TrackKind::Audio => {
                let value = *next_audio_id;
                *next_audio_id = next_audio_id.saturating_add(2);
                value
            }
        });

    let codec = match (kind, current.encoding.as_deref()) {
        (TrackKind::Video, Some("H264")) => MediaCodec::Avc,
        (TrackKind::Video, Some("H265" | "HEVC")) => MediaCodec::Hevc,
        (TrackKind::Audio, Some("MPEG4-GENERIC")) => MediaCodec::Aac,
        (TrackKind::Audio, Some("OPUS")) => MediaCodec::Opus,
        _ => return,
    };
    let decoder_config = match codec {
        MediaCodec::Avc => current
            .fmtp
            .get("sprop-parameter-sets")
            .and_then(|value| {
                let parameter_sets = value
                    .split(',')
                    .filter_map(|item| base64::engine::general_purpose::STANDARD.decode(item).ok())
                    .collect::<Vec<_>>();
                build_avcc(&parameter_sets)
            })
            .unwrap_or_default(),
        MediaCodec::Aac => current
            .fmtp
            .get("config")
            .and_then(|value| parse_hex(value))
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let clock_rate = current.clock_rate.unwrap_or(match kind {
        TrackKind::Video => 90_000,
        TrackKind::Audio => 44_100,
    });
    let channels = (kind == TrackKind::Audio).then_some(current.channels.unwrap_or(2));
    let control = current
        .control
        .clone()
        .unwrap_or_else(|| format!("trackID={track_id}"));

    descriptor.tracks.push(TrackDescriptor {
        track_id,
        kind,
        codec,
        clock_rate,
        channels,
        width: None,
        height: None,
        fps: None,
        bitrate: None,
        decoder_config,
    });
    tracks.push(RtspTrack {
        track_id,
        kind,
        codec,
        payload_type,
        clock_rate,
        channels,
        control,
    });
}

fn track_id_from_control(control: &str) -> Option<u8> {
    control
        .rsplit_once("trackID=")
        .and_then(|(_, id)| id.parse().ok())
        .or_else(|| control.rsplit('/').next()?.parse().ok())
}

fn append_h264_media(
    out: &mut String,
    descriptor_track: &TrackDescriptor,
    track: &RtspTrack,
) -> Option<()> {
    let (_, parameter_sets, profile_level_id) =
        avcc_sample_entry(&descriptor_track.decoder_config)?;
    let mut encoded_sets = Vec::new();
    for parameter_set in parameter_sets {
        encoded_sets.push(base64::engine::general_purpose::STANDARD.encode(parameter_set));
    }

    out.push_str(&format!("m=video 0 RTP/AVP {}\r\n", track.payload_type));
    out.push_str("b=AS:2000\r\n");
    out.push_str(&format!(
        "a=rtpmap:{} H264/{}\r\n",
        track.payload_type, track.clock_rate
    ));
    out.push_str(&format!(
        "a=fmtp:{} packetization-mode=1;profile-level-id={};sprop-parameter-sets={}\r\n",
        track.payload_type,
        profile_level_id,
        encoded_sets.join(",")
    ));
    out.push_str(&format!("a=control:{}\r\n", track.control));
    Some(())
}

fn append_aac_media(
    out: &mut String,
    descriptor_track: &TrackDescriptor,
    track: &RtspTrack,
) -> Option<()> {
    let (sample_rate, channels) = parse_aac_audio_specific_config(&descriptor_track.decoder_config)
        .unwrap_or((track.clock_rate, track.channels.unwrap_or(2)));
    let config = descriptor_track
        .decoder_config
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<String>();

    out.push_str(&format!("m=audio 0 RTP/AVP {}\r\n", track.payload_type));
    out.push_str(&format!(
        "a=rtpmap:{} MPEG4-GENERIC/{}/{}\r\n",
        track.payload_type, sample_rate, channels
    ));
    out.push_str(&format!(
        "a=fmtp:{} streamtype=5;profile-level-id=1;mode=AAC-hbr;config={};SizeLength=13;IndexLength=3;IndexDeltaLength=3\r\n",
        track.payload_type, config
    ));
    out.push_str(&format!("a=control:{}\r\n", track.control));
    Some(())
}

fn append_h265_media(out: &mut String, descriptor_track: &TrackDescriptor, track: &RtspTrack) {
    out.push_str(&format!("m=video 0 RTP/AVP {}\r\n", track.payload_type));
    out.push_str("b=AS:2500\r\n");
    out.push_str(&format!(
        "a=rtpmap:{} H265/{}\r\n",
        track.payload_type, track.clock_rate
    ));

    if let Some((_nal_length_size, parameter_sets)) = parse_hvcc(&descriptor_track.decoder_config) {
        let mut vps = Vec::new();
        let mut sps = Vec::new();
        let mut pps = Vec::new();
        for nal in parameter_sets {
            match hevc_nal_type(&nal) {
                Some(32) => vps.push(base64::engine::general_purpose::STANDARD.encode(nal)),
                Some(33) => sps.push(base64::engine::general_purpose::STANDARD.encode(nal)),
                Some(34) => pps.push(base64::engine::general_purpose::STANDARD.encode(nal)),
                _ => {}
            }
        }
        let mut fmtp = Vec::new();
        if !vps.is_empty() {
            fmtp.push(format!("sprop-vps={}", vps.join(",")));
        }
        if !sps.is_empty() {
            fmtp.push(format!("sprop-sps={}", sps.join(",")));
        }
        if !pps.is_empty() {
            fmtp.push(format!("sprop-pps={}", pps.join(",")));
        }
        if !fmtp.is_empty() {
            out.push_str(&format!(
                "a=fmtp:{} {}\r\n",
                track.payload_type,
                fmtp.join(";")
            ));
        }
    }

    out.push_str(&format!("a=control:{}\r\n", track.control));
}

fn append_opus_media(out: &mut String, track: &RtspTrack) {
    let channels = track.channels.unwrap_or(2);
    out.push_str(&format!("m=audio 0 RTP/AVP {}\r\n", track.payload_type));
    out.push_str(&format!(
        "a=rtpmap:{} opus/{}/{}\r\n",
        track.payload_type, track.clock_rate, channels
    ));
    if channels == 2 {
        out.push_str(&format!("a=fmtp:{} sprop-stereo=1\r\n", track.payload_type));
    }
    out.push_str(&format!("a=control:{}\r\n", track.control));
}

fn hevc_nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|byte| (byte >> 1) & 0x3f)
}

#[cfg(test)]
mod tests {
    use super::{format_npt_range, supported_tracks};
    use crate::media::{
        MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, AUDIO_TRACK_ID, VIDEO_TRACK_ID,
    };

    #[test]
    fn selects_rtsp_packetizable_tracks() {
        let descriptor = StreamDescriptor {
            stream_id: "live/test".to_string(),
            tracks: vec![
                TrackDescriptor {
                    track_id: VIDEO_TRACK_ID,
                    kind: TrackKind::Video,
                    codec: MediaCodec::Avc,
                    clock_rate: 90_000,
                    channels: None,
                    width: None,
                    height: None,
                    fps: None,
                    bitrate: None,
                    decoder_config: Vec::new(),
                },
                TrackDescriptor {
                    track_id: AUDIO_TRACK_ID,
                    kind: TrackKind::Audio,
                    codec: MediaCodec::Opus,
                    clock_rate: 48_000,
                    channels: Some(2),
                    width: None,
                    height: None,
                    fps: None,
                    bitrate: None,
                    decoder_config: Vec::new(),
                },
            ],
            ..StreamDescriptor::default()
        };

        let tracks = supported_tracks(&descriptor);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].track_id, VIDEO_TRACK_ID);
        assert_eq!(tracks[1].track_id, AUDIO_TRACK_ID);
    }

    #[test]
    fn selects_h265_for_rtsp_output() {
        let descriptor = StreamDescriptor {
            stream_id: "live/test".to_string(),
            tracks: vec![TrackDescriptor {
                track_id: VIDEO_TRACK_ID,
                kind: TrackKind::Video,
                codec: MediaCodec::Hevc,
                clock_rate: 90_000,
                channels: None,
                width: None,
                height: None,
                fps: None,
                bitrate: None,
                decoder_config: Vec::new(),
            }],
            ..StreamDescriptor::default()
        };

        let tracks = supported_tracks(&descriptor);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].codec, MediaCodec::Hevc);
    }

    #[test]
    fn formats_npt_range_with_duration() {
        assert_eq!(format_npt_range(0, Some(12_345)), "npt=0.000-12.345");
        assert_eq!(format_npt_range(2_500, Some(1_500)), "npt=2.500-4.000");
    }

    #[test]
    fn formats_npt_range_without_duration() {
        assert_eq!(format_npt_range(0, None), "npt=0.000-");
        assert_eq!(format_npt_range(2_500, None), "npt=2.500-");
    }
}
