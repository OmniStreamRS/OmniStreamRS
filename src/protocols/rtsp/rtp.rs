use anyhow::Context;
use tokio::io::{AsyncWrite, AsyncWriteExt};

use crate::media::codecs::split_avcc_nals;
use crate::media::{EncodedFrame, MediaCodec, StreamDescriptor, TrackKind};
use crate::protocols::rtsp::sdp::RtspTrack;

const RTP_VERSION: u8 = 2;
const MAX_RTP_PAYLOAD_SIZE: usize = 1200;

#[derive(Debug, Clone)]
pub struct RtpTrackState {
    pub track: RtspTrack,
    seq: u16,
    ssrc: u32,
}

#[derive(Debug, Clone)]
pub struct RtpPacket<'a> {
    #[allow(dead_code)]
    pub marker: bool,
    pub payload_type: u8,
    pub timestamp: u32,
    pub payload: &'a [u8],
}

#[derive(Debug, Clone, Default)]
pub struct RtpDepacketizer {
    fu_buffer: Vec<u8>,
    h264_au: Option<H264AccessUnit>,
}

#[derive(Debug, Clone)]
struct H264AccessUnit {
    timestamp: u32,
    payload: Vec<u8>,
    keyframe: bool,
}

impl RtpTrackState {
    pub fn new(track: RtspTrack, seed: u32) -> Self {
        Self {
            track,
            seq: (seed as u16).wrapping_add(1),
            ssrc: seed ^ 0x5254_5350,
        }
    }

    fn next_seq(&mut self) -> u16 {
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        seq
    }

    pub fn initial_seq(&self) -> u16 {
        self.seq
    }

    pub fn ssrc(&self) -> u32 {
        self.ssrc
    }
}

impl RtpDepacketizer {
    pub fn push(&mut self, track: &RtspTrack, packet: RtpPacket<'_>) -> Vec<EncodedFrame> {
        if packet.payload_type != track.payload_type {
            return Vec::new();
        }
        match track.codec {
            MediaCodec::Avc | MediaCodec::H264 => {
                self.push_h264(track, packet).into_iter().collect()
            }
            MediaCodec::Aac => self.push_aac(track, packet),
            MediaCodec::Opus => vec![frame_from_payload(
                track,
                rtp_ms(packet.timestamp, track.clock_rate),
                false,
                packet.payload.to_vec(),
            )],
            _ => Vec::new(),
        }
    }

    fn push_h264(&mut self, track: &RtspTrack, packet: RtpPacket<'_>) -> Option<EncodedFrame> {
        let payload = packet.payload;
        let nal_header = *payload.first()?;
        let nal_type = nal_header & 0x1f;
        match nal_type {
            1..=23 => self.push_h264_nal(track, packet.timestamp, packet.marker, payload),
            24 => {
                let mut cursor = 1usize;
                while cursor + 2 <= payload.len() {
                    let len = u16::from_be_bytes([payload[cursor], payload[cursor + 1]]) as usize;
                    cursor += 2;
                    if cursor + len > payload.len() {
                        return None;
                    }
                    let nal = &payload[cursor..cursor + len];
                    self.append_h264_nal(packet.timestamp, nal);
                    cursor += len;
                }
                packet
                    .marker
                    .then(|| self.flush_h264_access_unit(track))
                    .flatten()
            }
            28 => {
                if payload.len() < 2 {
                    return None;
                }
                let fu_indicator = payload[0];
                let fu_header = payload[1];
                let start = fu_header & 0x80 != 0;
                let end = fu_header & 0x40 != 0;
                let reconstructed_header = (fu_indicator & 0xe0) | (fu_header & 0x1f);
                if start {
                    self.fu_buffer.clear();
                    self.fu_buffer.push(reconstructed_header);
                } else if self.fu_buffer.is_empty() {
                    return None;
                }
                self.fu_buffer.extend_from_slice(&payload[2..]);
                if !end {
                    return None;
                }
                let nal = std::mem::take(&mut self.fu_buffer);
                self.push_h264_nal(track, packet.timestamp, packet.marker, &nal)
            }
            _ => None,
        }
    }

    fn push_h264_nal(
        &mut self,
        track: &RtspTrack,
        timestamp: u32,
        marker: bool,
        nal: &[u8],
    ) -> Option<EncodedFrame> {
        self.append_h264_nal(timestamp, nal);
        marker.then(|| self.flush_h264_access_unit(track)).flatten()
    }

    fn append_h264_nal(&mut self, timestamp: u32, nal: &[u8]) {
        if nal.is_empty() {
            return;
        }
        let reset = self
            .h264_au
            .as_ref()
            .is_some_and(|au| au.timestamp != timestamp);
        if reset {
            self.h264_au = None;
        }
        let au = self.h264_au.get_or_insert_with(|| H264AccessUnit {
            timestamp,
            payload: Vec::new(),
            keyframe: false,
        });
        au.payload
            .extend_from_slice(&(nal.len() as u32).to_be_bytes());
        au.payload.extend_from_slice(nal);
        au.keyframe |= nal.first().is_some_and(|byte| byte & 0x1f == 5);
    }

    fn flush_h264_access_unit(&mut self, track: &RtspTrack) -> Option<EncodedFrame> {
        let au = self.h264_au.take()?;
        if au.payload.is_empty() {
            return None;
        }
        Some(frame_from_payload(
            track,
            rtp_ms(au.timestamp, track.clock_rate),
            au.keyframe,
            au.payload,
        ))
    }

    fn push_aac(&mut self, track: &RtspTrack, packet: RtpPacket<'_>) -> Vec<EncodedFrame> {
        let payload = packet.payload;
        if payload.len() < 4 {
            return Vec::new();
        }
        let au_headers_len_bits = u16::from_be_bytes([payload[0], payload[1]]) as usize;
        let au_headers_len = au_headers_len_bits.div_ceil(8);
        let data_offset = 2 + au_headers_len;
        if data_offset > payload.len() || au_headers_len < 2 {
            return Vec::new();
        }
        let header_count = (au_headers_len_bits / 16).max(1);
        let mut sizes = Vec::with_capacity(header_count);
        let mut header_offset = 2usize;
        for _ in 0..header_count {
            if header_offset + 2 > data_offset {
                break;
            }
            let header = u16::from_be_bytes([payload[header_offset], payload[header_offset + 1]]);
            sizes.push(usize::from(header >> 3));
            header_offset += 2;
        }

        let data = &payload[data_offset..];
        if sizes.is_empty() || (sizes.len() == 1 && (sizes[0] == 0 || sizes[0] > data.len())) {
            return vec![frame_from_payload(
                track,
                rtp_ms(packet.timestamp, track.clock_rate),
                false,
                data.to_vec(),
            )];
        }

        let base_ms = rtp_ms(packet.timestamp, track.clock_rate);
        let mut cursor = 0usize;
        let mut frames = Vec::with_capacity(sizes.len());
        for (index, size) in sizes.into_iter().enumerate() {
            if size == 0 || cursor + size > data.len() {
                break;
            }
            let timestamp_ms = base_ms.saturating_add(aac_au_offset_ms(index, track.clock_rate));
            frames.push(frame_from_payload(
                track,
                timestamp_ms,
                false,
                data[cursor..cursor + size].to_vec(),
            ));
            cursor += size;
        }
        frames
    }
}

pub fn parse_rtp_packet(payload: &[u8]) -> Option<RtpPacket<'_>> {
    if payload.len() < 12 || payload[0] >> 6 != RTP_VERSION {
        return None;
    }
    let cc = usize::from(payload[0] & 0x0f);
    let extension = payload[0] & 0x10 != 0;
    let mut offset = 12 + cc * 4;
    if offset > payload.len() {
        return None;
    }
    if extension {
        if offset + 4 > payload.len() {
            return None;
        }
        let extension_len_words =
            u16::from_be_bytes([payload[offset + 2], payload[offset + 3]]) as usize;
        offset += 4 + extension_len_words * 4;
        if offset > payload.len() {
            return None;
        }
    }
    Some(RtpPacket {
        marker: payload[1] & 0x80 != 0,
        payload_type: payload[1] & 0x7f,
        timestamp: u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]),
        payload: &payload[offset..],
    })
}

pub async fn send_frame<W>(
    writer: &mut W,
    descriptor: &StreamDescriptor,
    state: &mut RtpTrackState,
    frame: &EncodedFrame,
    channel: u8,
) -> anyhow::Result<u64>
where
    W: AsyncWrite + Unpin,
{
    let packets = packetize_frame(descriptor, state, frame)?;
    let mut written = 0;
    for packet in packets {
        let mut interleaved = Vec::with_capacity(packet.len() + 4);
        interleaved.push(b'$');
        interleaved.push(channel);
        interleaved.extend_from_slice(&(packet.len() as u16).to_be_bytes());
        interleaved.extend_from_slice(&packet);
        writer.write_all(&interleaved).await?;
        written += interleaved.len() as u64;
    }
    Ok(written)
}

pub fn packetize_frame(
    descriptor: &StreamDescriptor,
    state: &mut RtpTrackState,
    frame: &EncodedFrame,
) -> anyhow::Result<Vec<Vec<u8>>> {
    let Some(track_descriptor) = descriptor.track(frame.track_id) else {
        return Ok(Vec::new());
    };
    match (track_descriptor.kind, track_descriptor.codec) {
        (TrackKind::Video, MediaCodec::Avc | MediaCodec::H264) => {
            packetize_h264_frame(state, frame)
        }
        (TrackKind::Video, MediaCodec::Hevc) => packetize_h265_frame(state, frame),
        (TrackKind::Audio, MediaCodec::Aac) => Ok(vec![rtp_packet(
            state,
            true,
            rtp_timestamp(frame.pts_ms, state.track.clock_rate),
            &aac_rtp_payload(frame),
        )]),
        (TrackKind::Audio, MediaCodec::Opus) => Ok(vec![rtp_packet(
            state,
            true,
            rtp_timestamp(frame.pts_ms, state.track.clock_rate),
            &frame.payload,
        )]),
        _ => Ok(Vec::new()),
    }
}

fn packetize_h264_frame(
    state: &mut RtpTrackState,
    frame: &EncodedFrame,
) -> anyhow::Result<Vec<Vec<u8>>> {
    let nals = split_avcc_nals(&frame.payload, 4).context("split AVCC NAL units for RTSP")?;
    let mut packets = Vec::new();
    for (index, nal) in nals.iter().enumerate() {
        if nal.is_empty() {
            continue;
        }
        let marker = index + 1 == nals.len();
        if nal.len() <= MAX_RTP_PAYLOAD_SIZE {
            packets.push(rtp_packet(
                state,
                marker,
                rtp_timestamp(frame.pts_ms, state.track.clock_rate),
                nal,
            ));
        } else {
            packetize_h264_fu_a(
                &mut packets,
                state,
                marker,
                rtp_timestamp(frame.pts_ms, state.track.clock_rate),
                nal,
            );
        }
    }
    Ok(packets)
}

fn packetize_h264_fu_a(
    packets: &mut Vec<Vec<u8>>,
    state: &mut RtpTrackState,
    frame_marker: bool,
    timestamp: u32,
    nal: &[u8],
) {
    let nal_header = nal[0];
    let nri = nal_header & 0x60;
    let nal_type = nal_header & 0x1f;
    let fu_indicator = nri | 28;
    let mut offset = 1usize;
    let payload_capacity = MAX_RTP_PAYLOAD_SIZE - 2;

    while offset < nal.len() {
        let remaining = nal.len() - offset;
        let take = remaining.min(payload_capacity);
        let end = offset + take >= nal.len();
        let fu_header =
            (if offset == 1 { 0x80 } else { 0 }) | (if end { 0x40 } else { 0 }) | nal_type;

        let mut payload = Vec::with_capacity(take + 2);
        payload.push(fu_indicator);
        payload.push(fu_header);
        payload.extend_from_slice(&nal[offset..offset + take]);

        packets.push(rtp_packet(state, frame_marker && end, timestamp, &payload));
        offset += take;
    }
}

fn packetize_h265_frame(
    state: &mut RtpTrackState,
    frame: &EncodedFrame,
) -> anyhow::Result<Vec<Vec<u8>>> {
    let nals = split_avcc_nals(&frame.payload, 4).context("split HEVC NAL units for RTSP")?;
    let mut packets = Vec::new();
    for (index, nal) in nals.iter().enumerate() {
        if nal.len() < 2 {
            continue;
        }
        let marker = index + 1 == nals.len();
        let timestamp = rtp_timestamp(frame.pts_ms, state.track.clock_rate);
        if nal.len() <= MAX_RTP_PAYLOAD_SIZE {
            packets.push(rtp_packet(state, marker, timestamp, nal));
        } else {
            packetize_h265_fu(&mut packets, state, marker, timestamp, nal);
        }
    }
    Ok(packets)
}

fn packetize_h265_fu(
    packets: &mut Vec<Vec<u8>>,
    state: &mut RtpTrackState,
    frame_marker: bool,
    timestamp: u32,
    nal: &[u8],
) {
    let nal_type = (nal[0] >> 1) & 0x3f;
    let fu_indicator0 = (nal[0] & 0x81) | (49 << 1);
    let fu_indicator1 = nal[1];
    let mut offset = 2usize;
    let payload_capacity = MAX_RTP_PAYLOAD_SIZE - 3;

    while offset < nal.len() {
        let remaining = nal.len() - offset;
        let take = remaining.min(payload_capacity);
        let end = offset + take >= nal.len();
        let fu_header =
            (if offset == 2 { 0x80 } else { 0 }) | (if end { 0x40 } else { 0 }) | nal_type;

        let mut payload = Vec::with_capacity(take + 3);
        payload.push(fu_indicator0);
        payload.push(fu_indicator1);
        payload.push(fu_header);
        payload.extend_from_slice(&nal[offset..offset + take]);

        packets.push(rtp_packet(state, frame_marker && end, timestamp, &payload));
        offset += take;
    }
}

fn aac_rtp_payload(frame: &EncodedFrame) -> Vec<u8> {
    let size = frame.payload.len().min(0x1fff);
    let au_header = (size as u16) << 3;
    let mut payload = Vec::with_capacity(frame.payload.len() + 4);
    payload.extend_from_slice(&16u16.to_be_bytes());
    payload.extend_from_slice(&au_header.to_be_bytes());
    payload.extend_from_slice(&frame.payload);
    payload
}

fn rtp_packet(state: &mut RtpTrackState, marker: bool, timestamp: u32, payload: &[u8]) -> Vec<u8> {
    let rtp_len = 12 + payload.len();
    let mut packet = Vec::with_capacity(rtp_len);
    packet.push(RTP_VERSION << 6);
    packet.push((if marker { 0x80 } else { 0 }) | (state.track.payload_type & 0x7f));
    packet.extend_from_slice(&state.next_seq().to_be_bytes());
    packet.extend_from_slice(&timestamp.to_be_bytes());
    packet.extend_from_slice(&state.ssrc.to_be_bytes());
    packet.extend_from_slice(payload);
    packet
}

fn rtp_timestamp(ms: u32, clock_rate: u32) -> u32 {
    ((ms as u64 * clock_rate as u64) / 1000) as u32
}

fn rtp_ms(timestamp: u32, clock_rate: u32) -> u32 {
    ((timestamp as u64 * 1000) / u64::from(clock_rate.max(1))) as u32
}

fn aac_au_offset_ms(index: usize, clock_rate: u32) -> u32 {
    ((index as u64 * 1024 * 1000) / u64::from(clock_rate.max(1))) as u32
}

fn frame_from_payload(
    track: &RtspTrack,
    pts_ms: u32,
    keyframe: bool,
    payload: Vec<u8>,
) -> EncodedFrame {
    EncodedFrame {
        track_id: track.track_id,
        dts_ms: pts_ms,
        pts_ms,
        keyframe,
        payload,
    }
}

#[cfg(test)]
mod tests {
    use super::{packetize_frame, parse_rtp_packet, rtp_timestamp, RtpDepacketizer, RtpTrackState};
    use crate::media::{EncodedFrame, MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind};
    use crate::protocols::rtsp::sdp::RtspTrack;

    #[test]
    fn converts_millis_to_rtp_clock() {
        assert_eq!(rtp_timestamp(1_000, 90_000), 90_000);
        assert_eq!(rtp_timestamp(23, 48_000), 1_104);
    }

    #[test]
    fn track_state_sequence_wraps() {
        let track = RtspTrack {
            track_id: 0,
            kind: TrackKind::Video,
            codec: MediaCodec::Avc,
            payload_type: 96,
            clock_rate: 90_000,
            channels: None,
            control: "trackID=0".to_string(),
        };
        let mut state = RtpTrackState::new(track, u32::from(u16::MAX));
        assert_eq!(state.next_seq(), 0);
        assert_eq!(state.next_seq(), 1);
    }

    #[test]
    fn parses_rtp_header() {
        let data = [0x80, 0xe0, 0, 1, 0, 0, 0x23, 0x28, 0, 0, 0, 1, 0x65, 0xaa];
        let packet = parse_rtp_packet(&data).expect("rtp packet");
        assert!(packet.marker);
        assert_eq!(packet.payload_type, 96);
        assert_eq!(packet.timestamp, 9000);
        assert_eq!(packet.payload, &[0x65, 0xaa]);
    }

    #[test]
    fn depacketizes_single_h264_nal_to_avcc() {
        let track = RtspTrack {
            track_id: 0,
            kind: TrackKind::Video,
            codec: MediaCodec::Avc,
            payload_type: 96,
            clock_rate: 90_000,
            channels: None,
            control: "trackID=0".to_string(),
        };
        let packet =
            parse_rtp_packet(&[0x80, 0xe0, 0, 1, 0, 0, 0x23, 0x28, 0, 0, 0, 1, 0x65, 0xaa])
                .expect("rtp packet");
        let frames = RtpDepacketizer::default().push(&track, packet);
        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert!(frame.keyframe);
        assert_eq!(frame.pts_ms, 100);
        assert_eq!(frame.payload, vec![0, 0, 0, 2, 0x65, 0xaa]);
    }

    #[test]
    fn depacketizes_h264_access_unit_until_marker() {
        let track = RtspTrack {
            track_id: 0,
            kind: TrackKind::Video,
            codec: MediaCodec::Avc,
            payload_type: 96,
            clock_rate: 90_000,
            channels: None,
            control: "trackID=0".to_string(),
        };
        let first = parse_rtp_packet(&[0x80, 0x60, 0, 1, 0, 0, 0x23, 0x28, 0, 0, 0, 1, 0x67, 0xaa])
            .expect("first rtp packet");
        let second =
            parse_rtp_packet(&[0x80, 0xe0, 0, 2, 0, 0, 0x23, 0x28, 0, 0, 0, 1, 0x65, 0xbb])
                .expect("second rtp packet");
        let mut depacketizer = RtpDepacketizer::default();

        assert!(depacketizer.push(&track, first).is_empty());
        let frames = depacketizer.push(&track, second);

        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert!(frame.keyframe);
        assert_eq!(
            frame.payload,
            vec![0, 0, 0, 2, 0x67, 0xaa, 0, 0, 0, 2, 0x65, 0xbb]
        );
    }

    #[test]
    fn depacketizes_h264_fu_a_into_access_unit() {
        let track = RtspTrack {
            track_id: 0,
            kind: TrackKind::Video,
            codec: MediaCodec::Avc,
            payload_type: 96,
            clock_rate: 90_000,
            channels: None,
            control: "trackID=0".to_string(),
        };
        let start = parse_rtp_packet(&[
            0x80, 0x60, 0, 1, 0, 0, 0x23, 0x28, 0, 0, 0, 1, 0x7c, 0x85, 0xaa, 0xbb,
        ])
        .expect("start rtp packet");
        let end = parse_rtp_packet(&[
            0x80, 0xe0, 0, 2, 0, 0, 0x23, 0x28, 0, 0, 0, 1, 0x7c, 0x45, 0xcc, 0xdd,
        ])
        .expect("end rtp packet");
        let mut depacketizer = RtpDepacketizer::default();

        assert!(depacketizer.push(&track, start).is_empty());
        let frames = depacketizer.push(&track, end);

        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert!(frame.keyframe);
        assert_eq!(
            frame.payload,
            vec![0, 0, 0, 5, 0x65, 0xaa, 0xbb, 0xcc, 0xdd]
        );
    }

    #[test]
    fn depacketizes_multiple_aac_aus() {
        let track = RtspTrack {
            track_id: 1,
            kind: TrackKind::Audio,
            codec: MediaCodec::Aac,
            payload_type: 97,
            clock_rate: 48_000,
            channels: Some(2),
            control: "trackID=1".to_string(),
        };
        let packet = parse_rtp_packet(&[
            0x80, 0xe1, 0, 1, 0, 0, 0xbb, 0x80, 0, 0, 0, 1, 0x00, 0x20, 0x00, 0x10, 0x00, 0x18,
            0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        ])
        .expect("rtp packet");
        let frames = RtpDepacketizer::default().push(&track, packet);

        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].pts_ms, 1000);
        assert_eq!(frames[0].payload, vec![0xaa, 0xbb]);
        assert_eq!(frames[1].pts_ms, 1021);
        assert_eq!(frames[1].payload, vec![0xcc, 0xdd, 0xee]);
    }

    #[test]
    fn packetizes_h265_single_nal() {
        let track = RtspTrack {
            track_id: 0,
            kind: TrackKind::Video,
            codec: MediaCodec::Hevc,
            payload_type: 98,
            clock_rate: 90_000,
            channels: None,
            control: "trackID=0".to_string(),
        };
        let mut state = RtpTrackState::new(track, 1);
        let descriptor = StreamDescriptor {
            tracks: vec![TrackDescriptor {
                track_id: 0,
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
        let frame = EncodedFrame {
            track_id: 0,
            dts_ms: 100,
            pts_ms: 100,
            keyframe: true,
            payload: vec![0, 0, 0, 3, 0x26, 0x01, 0xaa],
        };

        let packets = packetize_frame(&descriptor, &mut state, &frame).expect("packetize");
        assert_eq!(packets.len(), 1);
        let rtp = parse_rtp_packet(&packets[0]).expect("rtp");
        assert_eq!(rtp.payload_type, 98);
        assert_eq!(rtp.payload, &[0x26, 0x01, 0xaa]);
    }

    #[test]
    fn packetizes_opus_frame() {
        let track = RtspTrack {
            track_id: 1,
            kind: TrackKind::Audio,
            codec: MediaCodec::Opus,
            payload_type: 99,
            clock_rate: 48_000,
            channels: Some(2),
            control: "trackID=1".to_string(),
        };
        let mut state = RtpTrackState::new(track, 1);
        let descriptor = StreamDescriptor {
            tracks: vec![TrackDescriptor {
                track_id: 1,
                kind: TrackKind::Audio,
                codec: MediaCodec::Opus,
                clock_rate: 48_000,
                channels: Some(2),
                width: None,
                height: None,
                fps: None,
                bitrate: None,
                decoder_config: Vec::new(),
            }],
            ..StreamDescriptor::default()
        };
        let frame = EncodedFrame {
            track_id: 1,
            dts_ms: 20,
            pts_ms: 20,
            keyframe: false,
            payload: vec![0xf8, 0xff, 0xfe],
        };

        let packets = packetize_frame(&descriptor, &mut state, &frame).expect("packetize");
        assert_eq!(packets.len(), 1);
        let rtp = parse_rtp_packet(&packets[0]).expect("rtp");
        assert_eq!(rtp.payload_type, 99);
        assert_eq!(rtp.payload, &[0xf8, 0xff, 0xfe]);
    }
}
