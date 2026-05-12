use anyhow::{anyhow, Context};

use crate::media::codecs::{parse_aac_audio_specific_config, parse_avcc, split_avcc_nals};
use crate::media::{EncodedFrame, MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind};

const PAT_PID: u16 = 0x0000;
const PMT_PID: u16 = 0x1000;
const VIDEO_PID: u16 = 0x0100;
const AUDIO_PID: u16 = 0x0101;
const VIDEO_STREAM_ID: u8 = 0xe0;
const AUDIO_STREAM_ID: u8 = 0xc0;
const H264_STREAM_TYPE: u8 = 0x1b;
const AAC_STREAM_TYPE: u8 = 0x0f;
#[derive(Debug, Clone)]
pub struct TsMuxer {
    video_cc: u8,
    audio_cc: u8,
    pat_cc: u8,
    pmt_cc: u8,
    avcc_nal_length_size: usize,
    h264_parameter_sets: Vec<Vec<u8>>,
    aac_config: Option<AacAdtsConfig>,
}

#[derive(Debug, Clone, Copy)]
struct AacAdtsConfig {
    profile: u8,
    sample_rate_index: u8,
    channel_config: u8,
}

impl TsMuxer {
    pub fn new(descriptor: &StreamDescriptor) -> anyhow::Result<Self> {
        let video = descriptor
            .video()
            .ok_or_else(|| anyhow!("MPEG-TS muxer requires a video track"))?;
        if !matches!(video.codec, MediaCodec::Avc | MediaCodec::H264) {
            return Err(anyhow!("MPEG-TS muxer currently requires H.264 video"));
        }
        let (avcc_nal_length_size, h264_parameter_sets) =
            parse_avcc(&video.decoder_config).unwrap_or((4, Vec::new()));

        let aac_config = descriptor
            .audio()
            .filter(|track| track.codec == MediaCodec::Aac)
            .and_then(aac_adts_config);

        Ok(Self {
            video_cc: 0,
            audio_cc: 0,
            pat_cc: 0,
            pmt_cc: 0,
            avcc_nal_length_size,
            h264_parameter_sets,
            aac_config,
        })
    }

    pub fn write_pat_pmt(&mut self, out: &mut Vec<u8>, has_audio: bool) {
        let pat = pat_section();
        write_section(out, PAT_PID, &mut self.pat_cc, &pat);
        let pmt = pmt_section(has_audio);
        write_section(out, PMT_PID, &mut self.pmt_cc, &pmt);
    }

    pub fn write_frame(
        &mut self,
        descriptor: &StreamDescriptor,
        frame: &EncodedFrame,
        out: &mut Vec<u8>,
    ) -> anyhow::Result<bool> {
        let Some(track) = descriptor.track(frame.track_id) else {
            return Ok(false);
        };
        match (track.kind, track.codec) {
            (TrackKind::Video, MediaCodec::Avc | MediaCodec::H264) => {
                let payload = self.h264_annex_b(frame)?;
                let pts = millis_to_90khz(frame.pts_ms);
                let dts = millis_to_90khz(frame.dts_ms);
                let pes = pes_packet(VIDEO_STREAM_ID, pts, Some(dts), &payload, true);
                write_pes(
                    out,
                    VIDEO_PID,
                    &mut self.video_cc,
                    &pes,
                    Some(millis_to_90khz(frame.dts_ms)),
                );
                Ok(true)
            }
            (TrackKind::Audio, MediaCodec::Aac) => {
                let Some(config) = self.aac_config else {
                    return Ok(false);
                };
                let mut payload = Vec::with_capacity(frame.payload.len() + 7);
                payload.extend_from_slice(&adts_header(config, frame.payload.len()));
                payload.extend_from_slice(&frame.payload);
                let pts = millis_to_90khz(frame.pts_ms);
                let pes = pes_packet(AUDIO_STREAM_ID, pts, None, &payload, false);
                write_pes(out, AUDIO_PID, &mut self.audio_cc, &pes, None);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn h264_annex_b(&self, frame: &EncodedFrame) -> anyhow::Result<Vec<u8>> {
        let nals = split_avcc_nals(&frame.payload, self.avcc_nal_length_size)
            .context("split H.264 AVCC frame for HLS")?;
        let mut out = Vec::with_capacity(frame.payload.len() + 64);
        // Access Unit Delimiter helps players identify access-unit boundaries in TS.
        out.extend_from_slice(&[0, 0, 0, 1, 0x09, 0xf0]);
        if frame.keyframe {
            for nal in &self.h264_parameter_sets {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(nal);
            }
        }
        for nal in nals {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
        Ok(out)
    }
}

fn aac_adts_config(track: &TrackDescriptor) -> Option<AacAdtsConfig> {
    if track.decoder_config.len() < 2 {
        return None;
    }
    let audio_object_type = (track.decoder_config[0] >> 3) & 0x1f;
    let sample_rate_index =
        ((track.decoder_config[0] & 0x07) << 1) | (track.decoder_config[1] >> 7);
    let (_, channels) = parse_aac_audio_specific_config(&track.decoder_config)?;
    if sample_rate_index == 0x0f {
        return None;
    }
    Some(AacAdtsConfig {
        profile: audio_object_type.saturating_sub(1).min(3),
        sample_rate_index,
        channel_config: channels as u8,
    })
}

fn adts_header(config: AacAdtsConfig, payload_len: usize) -> [u8; 7] {
    let frame_len = (payload_len + 7).min(0x1fff);
    [
        0xff,
        0xf1,
        ((config.profile & 0x03) << 6)
            | ((config.sample_rate_index & 0x0f) << 2)
            | ((config.channel_config >> 2) & 0x01),
        ((config.channel_config & 0x03) << 6) | ((frame_len >> 11) as u8 & 0x03),
        ((frame_len >> 3) & 0xff) as u8,
        (((frame_len & 0x07) as u8) << 5) | 0x1f,
        0xfc,
    ]
}

fn millis_to_90khz(ms: u32) -> u64 {
    u64::from(ms) * 90
}

fn pat_section() -> Vec<u8> {
    let mut section = vec![
        0x00,
        0xb0,
        0x0d,
        0x00,
        0x01,
        0xc1,
        0x00,
        0x00,
        0x00,
        0x01,
        0xe0 | ((PMT_PID >> 8) as u8 & 0x1f),
        PMT_PID as u8,
    ];
    append_crc32(&mut section);
    section
}

fn pmt_section(has_audio: bool) -> Vec<u8> {
    let section_length = if has_audio { 23 } else { 18 };
    let mut section = vec![
        0x02,
        0xb0 | ((section_length >> 8) as u8 & 0x0f),
        section_length as u8,
        0x00,
        0x01,
        0xc1,
        0x00,
        0x00,
        0xe0 | ((VIDEO_PID >> 8) as u8 & 0x1f),
        VIDEO_PID as u8,
        0xf0,
        0x00,
        H264_STREAM_TYPE,
        0xe0 | ((VIDEO_PID >> 8) as u8 & 0x1f),
        VIDEO_PID as u8,
        0xf0,
        0x00,
    ];
    if has_audio {
        section.extend_from_slice(&[
            AAC_STREAM_TYPE,
            0xe0 | ((AUDIO_PID >> 8) as u8 & 0x1f),
            AUDIO_PID as u8,
            0xf0,
            0x00,
        ]);
    }
    append_crc32(&mut section);
    section
}

fn append_crc32(section: &mut Vec<u8>) {
    let crc = mpeg_crc32(section);
    section.extend_from_slice(&crc.to_be_bytes());
}

fn write_section(out: &mut Vec<u8>, pid: u16, cc: &mut u8, section: &[u8]) {
    let mut payload = Vec::with_capacity(section.len() + 1);
    payload.push(0);
    payload.extend_from_slice(section);
    write_ts_payload(out, pid, cc, &payload, true, None);
}

fn pes_packet(
    stream_id: u8,
    pts_90khz: u64,
    dts_90khz: Option<u64>,
    payload: &[u8],
    unbounded_len: bool,
) -> Vec<u8> {
    let has_dts = dts_90khz.is_some_and(|dts| dts != pts_90khz);
    let header_data_len = if has_dts { 10 } else { 5 };
    let pes_packet_len = if unbounded_len {
        0
    } else {
        (payload.len() + 3 + header_data_len).min(0xffff)
    };
    let mut pes = Vec::with_capacity(9 + header_data_len + payload.len());
    pes.extend_from_slice(&[0x00, 0x00, 0x01, stream_id]);
    pes.extend_from_slice(&(pes_packet_len as u16).to_be_bytes());
    pes.push(0x80);
    pes.push(if has_dts { 0xc0 } else { 0x80 });
    pes.push(header_data_len as u8);
    write_pts(&mut pes, if has_dts { 0x03 } else { 0x02 }, pts_90khz);
    if let Some(dts) = dts_90khz.filter(|dts| *dts != pts_90khz) {
        write_pts(&mut pes, 0x01, dts);
    }
    pes.extend_from_slice(payload);
    pes
}

fn write_pts(out: &mut Vec<u8>, prefix: u8, timestamp: u64) {
    let value = timestamp & 0x1ffffffff;
    out.push((prefix << 4) | (((value >> 30) as u8 & 0x07) << 1) | 0x01);
    out.push((value >> 22) as u8);
    out.push((((value >> 15) as u8 & 0x7f) << 1) | 0x01);
    out.push((value >> 7) as u8);
    out.push(((value as u8 & 0x7f) << 1) | 0x01);
}

fn write_pes(out: &mut Vec<u8>, pid: u16, cc: &mut u8, pes: &[u8], pcr_90khz: Option<u64>) {
    write_ts_payload(out, pid, cc, pes, true, pcr_90khz);
}

fn write_ts_payload(
    out: &mut Vec<u8>,
    pid: u16,
    cc: &mut u8,
    mut payload: &[u8],
    payload_unit_start: bool,
    mut pcr_90khz: Option<u64>,
) {
    let mut first = true;
    while !payload.is_empty() {
        let pcr = if first { pcr_90khz.take() } else { None };
        let min_adaptation_len = if pcr.is_some() { 7 } else { 1 };
        let need_adaptation = pcr.is_some() || payload.len() < 184;
        let payload_capacity = if need_adaptation {
            188 - 4 - 1 - min_adaptation_len
        } else {
            184
        };
        let take = payload.len().min(payload_capacity);
        let adaptation_len = if need_adaptation {
            188 - 4 - 1 - take
        } else {
            0
        };

        out.push(0x47);
        out.push(
            (if payload_unit_start && first {
                0x40
            } else {
                0x00
            }) | ((pid >> 8) as u8 & 0x1f),
        );
        out.push(pid as u8);
        out.push((if need_adaptation { 0x30 } else { 0x10 }) | (*cc & 0x0f));
        *cc = cc.wrapping_add(1) & 0x0f;

        if need_adaptation {
            out.push(adaptation_len as u8);
            out.push(if pcr.is_some() { 0x10 } else { 0x00 });
            if let Some(pcr_value) = pcr {
                out.extend_from_slice(&pcr_bytes(pcr_value));
            }
            let used = 1 + pcr.map(|_| 6).unwrap_or(0);
            out.extend(std::iter::repeat_n(
                0xff,
                adaptation_len.saturating_sub(used),
            ));
        }

        out.extend_from_slice(&payload[..take]);
        payload = &payload[take..];
        first = false;
    }
}

fn pcr_bytes(timestamp_90khz: u64) -> [u8; 6] {
    let base = timestamp_90khz % (1 << 33);
    [
        (base >> 25) as u8,
        (base >> 17) as u8,
        (base >> 9) as u8,
        (base >> 1) as u8,
        (((base & 1) as u8) << 7) | 0x7e,
        0,
    ]
}

fn mpeg_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in bytes {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::{pat_section, pmt_section, TsMuxer};
    use crate::media::{
        EncodedFrame, MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, AUDIO_TRACK_ID,
        VIDEO_TRACK_ID,
    };

    const TS_PACKET_SIZE: usize = 188;

    #[test]
    fn pat_and_pmt_sections_have_crc() {
        assert_eq!(pat_section().len(), 16);
        assert_eq!(pmt_section(true).len(), 26);
        assert_eq!(pmt_section(false).len(), 21);
    }

    #[test]
    fn muxer_outputs_ts_packets_for_h264_aac() {
        let descriptor = descriptor();
        let mut muxer = TsMuxer::new(&descriptor).expect("muxer");
        let mut out = Vec::new();
        muxer.write_pat_pmt(&mut out, true);
        muxer
            .write_frame(
                &descriptor,
                &EncodedFrame {
                    track_id: VIDEO_TRACK_ID,
                    dts_ms: 0,
                    pts_ms: 0,
                    keyframe: true,
                    payload: vec![0, 0, 0, 2, 0x65, 0x88],
                },
                &mut out,
            )
            .expect("write video");
        muxer
            .write_frame(
                &descriptor,
                &EncodedFrame {
                    track_id: AUDIO_TRACK_ID,
                    dts_ms: 0,
                    pts_ms: 0,
                    keyframe: false,
                    payload: vec![0x11, 0x22],
                },
                &mut out,
            )
            .expect("write audio");

        assert!(!out.is_empty());
        assert_eq!(out.len() % TS_PACKET_SIZE, 0);
        assert!(out.iter().step_by(TS_PACKET_SIZE).all(|byte| *byte == 0x47));
    }

    fn descriptor() -> StreamDescriptor {
        StreamDescriptor {
            stream_id: "live/test".to_string(),
            tracks: vec![
                TrackDescriptor {
                    track_id: VIDEO_TRACK_ID,
                    kind: TrackKind::Video,
                    codec: MediaCodec::Avc,
                    clock_rate: 90_000,
                    channels: None,
                    width: Some(640),
                    height: Some(360),
                    fps: Some(25),
                    bitrate: None,
                    decoder_config: vec![
                        1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 2, 0x67, 0x64, 1, 0, 2, 0x68, 0xee,
                    ],
                },
                TrackDescriptor {
                    track_id: AUDIO_TRACK_ID,
                    kind: TrackKind::Audio,
                    codec: MediaCodec::Aac,
                    clock_rate: 48_000,
                    channels: Some(2),
                    width: None,
                    height: None,
                    fps: None,
                    bitrate: None,
                    decoder_config: vec![0x11, 0x90],
                },
            ],
            ..StreamDescriptor::default()
        }
    }
}
