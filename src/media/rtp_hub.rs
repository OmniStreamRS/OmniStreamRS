use once_cell::sync::OnceCell;
use parking_lot::RwLock;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tokio::sync::broadcast;

use crate::media::{MediaCodec, TrackKind};

pub const RTP_PACKET_CHANNEL_CAPACITY: usize = 1024;
pub const DEFAULT_RTP_GOP_CACHE_SIZE: usize = 512;

#[derive(Debug, Clone)]
pub struct RtpTrackDescriptor {
    pub track_id: u8,
    pub kind: TrackKind,
    pub codec: MediaCodec,
    pub payload_type: u8,
    pub clock_rate: u32,
    pub channels: Option<u16>,
    pub control: String,
}

#[derive(Debug, Clone, Default)]
pub struct RtpStreamDescriptor {
    pub stream_id: String,
    pub tracks: Vec<RtpTrackDescriptor>,
}

#[derive(Debug, Clone)]
pub struct RtpLivePacket {
    pub track_id: u8,
    pub packet: Arc<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub enum RtpEvent {
    Descriptor(RtpStreamDescriptor),
    Packet(RtpLivePacket),
    Closed,
}

#[derive(Debug, Clone, Default)]
pub struct RtpHubSnapshot {
    pub descriptor: Option<RtpStreamDescriptor>,
    pub packets: Vec<RtpLivePacket>,
}

#[derive(Debug)]
pub struct RtpStreamHub {
    sender: broadcast::Sender<RtpEvent>,
    descriptor: RwLock<Option<RtpStreamDescriptor>>,
    gop_cache: RwLock<RtpGopCache>,
}

#[derive(Debug, Default)]
struct RtpGopCache {
    publisher_active: bool,
    packets: VecDeque<RtpLivePacket>,
}

static RTP_HUBS: OnceCell<RwLock<HashMap<String, Arc<RtpStreamHub>>>> = OnceCell::new();

impl RtpStreamDescriptor {
    #[inline]
    pub fn track(&self, track_id: u8) -> Option<&RtpTrackDescriptor> {
        self.tracks.iter().find(|track| track.track_id == track_id)
    }
}

impl RtpStreamHub {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(RTP_PACKET_CHANNEL_CAPACITY);
        Self {
            sender,
            descriptor: RwLock::new(None),
            gop_cache: RwLock::new(RtpGopCache::default()),
        }
    }

    pub fn activate_publisher(&self, stream_id: &str, descriptor: RtpStreamDescriptor) -> bool {
        let mut gop = self.gop_cache.write();
        if gop.publisher_active {
            return false;
        }
        gop.publisher_active = true;
        gop.packets.clear();
        drop(gop);

        let mut descriptor = descriptor;
        if descriptor.stream_id.is_empty() {
            descriptor.stream_id = stream_id.to_string();
        }
        *self.descriptor.write() = Some(descriptor.clone());
        let _ = self.sender.send(RtpEvent::Descriptor(descriptor));
        true
    }

    pub fn deactivate_publisher(&self) {
        let mut gop = self.gop_cache.write();
        gop.publisher_active = false;
        gop.packets.clear();
        drop(gop);

        *self.descriptor.write() = None;
        let _ = self.sender.send(RtpEvent::Closed);
    }

    #[inline]
    pub fn is_published(&self) -> bool {
        self.gop_cache.read().publisher_active
    }

    #[inline]
    pub fn subscribe(&self) -> broadcast::Receiver<RtpEvent> {
        self.sender.subscribe()
    }

    pub fn snapshot(&self) -> RtpHubSnapshot {
        let descriptor = self.descriptor.read();
        let gop = self.gop_cache.read();
        RtpHubSnapshot {
            descriptor: descriptor.clone(),
            packets: gop.packets.iter().cloned().collect(),
        }
    }

    pub fn ingest(&self, packet: RtpLivePacket) {
        let should_clear_gop = self
            .descriptor
            .read()
            .as_ref()
            .and_then(|descriptor| descriptor.track(packet.track_id))
            .is_some_and(|track| is_keyframe_packet(track, &packet.packet));

        let mut gop = self.gop_cache.write();
        if should_clear_gop {
            gop.packets.clear();
        }
        if gop.packets.len() >= DEFAULT_RTP_GOP_CACHE_SIZE {
            gop.packets.pop_front();
        }
        gop.packets.push_back(packet.clone());
        drop(gop);

        let _ = self.sender.send(RtpEvent::Packet(packet));
    }
}

impl Default for RtpStreamHub {
    fn default() -> Self {
        Self::new()
    }
}

pub fn get_or_create_rtp_stream_hub(stream_id: &str) -> Arc<RtpStreamHub> {
    if let Some(hub) = rtp_hubs().read().get(stream_id) {
        return Arc::clone(hub);
    }

    let mut hubs = rtp_hubs().write();
    Arc::clone(
        hubs.entry(stream_id.to_string())
            .or_insert_with(|| Arc::new(RtpStreamHub::new())),
    )
}

pub fn get_rtp_stream_hub(stream_id: &str) -> Option<Arc<RtpStreamHub>> {
    rtp_hubs().read().get(stream_id).map(Arc::clone)
}

pub fn maybe_remove_rtp_stream_hub(stream_id: &str) {
    let should_remove = rtp_hubs()
        .read()
        .get(stream_id)
        .is_some_and(|hub| !hub.is_published());
    if should_remove {
        rtp_hubs().write().remove(stream_id);
    }
}

fn rtp_hubs() -> &'static RwLock<HashMap<String, Arc<RtpStreamHub>>> {
    RTP_HUBS.get_or_init(|| RwLock::new(HashMap::new()))
}

fn is_keyframe_packet(track: &RtpTrackDescriptor, packet: &[u8]) -> bool {
    match track.codec {
        MediaCodec::Avc | MediaCodec::H264 => h264_rtp_packet_is_keyframe(packet),
        MediaCodec::Hevc => h265_rtp_packet_is_keyframe(packet),
        _ => false,
    }
}

fn h264_rtp_packet_is_keyframe(packet: &[u8]) -> bool {
    let Some(payload) = rtp_payload(packet) else {
        return false;
    };
    let Some(first) = payload.first().copied() else {
        return false;
    };
    match first & 0x1f {
        5 => true,
        24 => stap_a_has_idr(payload),
        28 if payload.len() >= 2 => {
            let start = payload[1] & 0x80 != 0;
            start && (payload[1] & 0x1f) == 5
        }
        _ => false,
    }
}

fn rtp_payload(packet: &[u8]) -> Option<&[u8]> {
    if packet.len() < 12 || packet[0] >> 6 != 2 {
        return None;
    }
    let cc = usize::from(packet[0] & 0x0f);
    let extension = packet[0] & 0x10 != 0;
    let mut offset = 12 + cc * 4;
    if offset > packet.len() {
        return None;
    }
    if extension {
        if offset + 4 > packet.len() {
            return None;
        }
        let extension_len_words =
            u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]) as usize;
        offset += 4 + extension_len_words * 4;
        if offset > packet.len() {
            return None;
        }
    }
    Some(&packet[offset..])
}

fn stap_a_has_idr(mut payload: &[u8]) -> bool {
    if payload.is_empty() {
        return false;
    }
    payload = &payload[1..];
    while payload.len() >= 2 {
        let size = u16::from_be_bytes([payload[0], payload[1]]) as usize;
        payload = &payload[2..];
        if payload.len() < size {
            return false;
        }
        if payload.first().is_some_and(|header| (header & 0x1f) == 5) {
            return true;
        }
        payload = &payload[size..];
    }
    false
}

fn h265_rtp_packet_is_keyframe(packet: &[u8]) -> bool {
    let Some(payload) = rtp_payload(packet) else {
        return false;
    };
    if payload.len() < 2 {
        return false;
    }
    match h265_nal_type(payload) {
        Some(16..=21) => true,
        Some(48) => h265_ap_has_irap(payload),
        Some(49) if payload.len() >= 3 => {
            let start = payload[2] & 0x80 != 0;
            start && matches!(payload[2] & 0x3f, 16..=21)
        }
        _ => false,
    }
}

fn h265_ap_has_irap(mut payload: &[u8]) -> bool {
    if payload.len() < 2 {
        return false;
    }
    payload = &payload[2..];
    while payload.len() >= 2 {
        let size = u16::from_be_bytes([payload[0], payload[1]]) as usize;
        payload = &payload[2..];
        if payload.len() < size {
            return false;
        }
        if payload
            .get(..size)
            .and_then(h265_nal_type)
            .is_some_and(|nal_type| matches!(nal_type, 16..=21))
        {
            return true;
        }
        payload = &payload[size..];
    }
    false
}

fn h265_nal_type(payload: &[u8]) -> Option<u8> {
    payload.first().map(|byte| (byte >> 1) & 0x3f)
}

#[cfg(test)]
mod tests {
    use super::{h264_rtp_packet_is_keyframe, h265_rtp_packet_is_keyframe, RtpTrackDescriptor};
    use crate::media::{MediaCodec, TrackKind};

    #[test]
    fn detects_single_h264_idr_packet() {
        let packet = [0x80, 96, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2, 0x65, 0x88];
        assert!(h264_rtp_packet_is_keyframe(&packet));
    }

    #[test]
    fn detects_h264_fu_a_idr_start_packet() {
        let packet = [0x80, 96, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2, 0x7c, 0x85, 0x88];
        assert!(h264_rtp_packet_is_keyframe(&packet));
    }

    #[test]
    fn detects_single_h265_irap_packet() {
        let packet = [0x80, 98, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2, 0x26, 0x01, 0x88];
        assert!(h265_rtp_packet_is_keyframe(&packet));
    }

    #[test]
    fn detects_h265_fu_irap_start_packet() {
        let packet = [
            0x80, 98, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2, 0x62, 0x01, 0x93, 0x88,
        ];
        assert!(h265_rtp_packet_is_keyframe(&packet));
    }

    #[test]
    fn detects_h265_aggregation_packet_with_irap() {
        let packet = [
            0x80, 98, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2, 0x60, 0x01, 0, 3, 0x02, 0x01, 0xaa, 0, 3, 0x26,
            0x01, 0xbb,
        ];
        assert!(h265_rtp_packet_is_keyframe(&packet));
    }

    #[test]
    fn ignores_h265_non_irap_packet() {
        let packet = [0x80, 98, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2, 0x02, 0x01, 0x88];
        assert!(!h265_rtp_packet_is_keyframe(&packet));
    }

    #[test]
    fn track_descriptor_shape_is_protocol_neutral() {
        let track = RtpTrackDescriptor {
            track_id: 0,
            kind: TrackKind::Video,
            codec: MediaCodec::Avc,
            payload_type: 96,
            clock_rate: 90_000,
            channels: None,
            control: "trackID=0".to_string(),
        };
        assert_eq!(track.payload_type, 96);
    }
}
