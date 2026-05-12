use once_cell::sync::OnceCell;
use parking_lot::RwLock;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tokio::sync::broadcast;

pub const VIDEO_TRACK_ID: u8 = 0;
pub const AUDIO_TRACK_ID: u8 = 1;

/// Maximum GOP cache frames per stream hub
/// Adjust based on typical frame rates: 25fps (high latency) to 60fps (normal)
/// 512 frames @ 30fps ≈ 17 seconds of buffered GOP
pub const DEFAULT_GOP_CACHE_SIZE: usize = 512;

/// Broadcast channel capacity for MediaEvent distribution
/// Typical load: 30fps video + 48kHz audio ≈ 30 + 47 events/sec
/// Capacity of 1024 provides ~34 seconds buffer at 30fps, allowing slow subscribers
pub const MEDIA_EVENT_CHANNEL_CAPACITY: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCodec {
    //////////rtmp
    //VP9,
    /// Sorenson H.263
    SorensonH263,
    /// Screen Video
    ScreenVideo,
    /// VP6
    VP6,
    /// VP6 with Alpha
    VP6Alpha,
    /// Screen Video v2
    ScreenVideoV2,
    /// H.264/AVC
    Avc,
    /// H.265/HEVC
    Hevc,
    /// AV1
    Av1,
    /// VP9
    Vp9,

    LinearPcm,
    Adpcm,
    Mp3,
    /// AAC - supported
    Aac,
    Opus,
    //////////rtmp
    H264,
}

#[derive(Debug, Clone)]
pub struct TrackDescriptor {
    pub track_id: u8,
    pub kind: TrackKind,
    pub codec: MediaCodec,
    pub clock_rate: u32,
    pub channels: Option<u16>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    pub bitrate: Option<u32>,
    pub decoder_config: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct MetaData {
    pub duration: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub videodatarate: Option<u32>,
    pub framerate: Option<u32>,
    pub videocodecid: Option<u32>,
    pub audiodatarate: Option<u32>,
    pub audiosamplerate: Option<u32>,
    pub audiosamplesize: Option<u32>,
    pub stereo: Option<bool>,
    pub audiocodecid: Option<u32>,
    pub major_brand: Option<String>,
    pub minor_version: Option<String>,
    pub compatible_brands: Option<Vec<String>>,
    pub encoder: Option<String>,
    pub filesize: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct StreamDescriptor {
    pub stream_id: String,
    pub tracks: Vec<TrackDescriptor>,
    pub metadata: MetaData,
}

#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub track_id: u8,
    pub dts_ms: u32,
    pub pts_ms: u32,
    pub keyframe: bool,
    pub payload: Vec<u8>,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum MediaEvent {
    Descriptor(StreamDescriptor),
    Frame(EncodedFrame),
    Closed,
}

#[derive(Debug, Clone, Default)]
pub struct MediaHubSnapshot {
    pub descriptor: Option<StreamDescriptor>,
    pub frames: Vec<EncodedFrame>,
}

#[derive(Debug)]
pub struct MediaStreamHub {
    sender: broadcast::Sender<MediaEvent>,
    descriptor: RwLock<DescriptorCache>,
    gop_cache: RwLock<GopCache>,
}

#[derive(Debug, Default)]
struct DescriptorCache {
    descriptor: Option<StreamDescriptor>,
    descriptor_version: u64,
}

#[derive(Debug, Default)]
struct GopCache {
    publisher_active: bool,
    frames: VecDeque<EncodedFrame>,
}

static MEDIA_HUBS: OnceCell<RwLock<HashMap<String, Arc<MediaStreamHub>>>> = OnceCell::new();

impl StreamDescriptor {
    /// Find a track by ID - fast path for common case
    #[inline]
    pub fn track(&self, track_id: u8) -> Option<&TrackDescriptor> {
        self.tracks.iter().find(|track| track.track_id == track_id)
    }

    /// Get video track - fast path for common case
    #[inline]
    pub fn video(&self) -> Option<&TrackDescriptor> {
        self.tracks
            .iter()
            .find(|track| track.kind == TrackKind::Video)
    }

    /// Get audio track - fast path for common case
    #[inline]
    pub fn audio(&self) -> Option<&TrackDescriptor> {
        self.tracks
            .iter()
            .find(|track| track.kind == TrackKind::Audio)
    }
}

impl MediaStreamHub {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(MEDIA_EVENT_CHANNEL_CAPACITY);
        Self {
            sender,
            descriptor: RwLock::new(DescriptorCache::default()),
            gop_cache: RwLock::new(GopCache::default()),
        }
    }

    pub fn activate_publisher(
        &self,
        stream_id: &str,
        descriptor: Option<StreamDescriptor>,
    ) -> bool {
        let mut gop = self.gop_cache.write();
        if gop.publisher_active {
            return false;
        }
        gop.publisher_active = true;
        gop.frames.clear();
        drop(gop);

        let mut desc = self.descriptor.write();
        desc.descriptor = descriptor.map(|mut descriptor| {
            if descriptor.stream_id.is_empty() {
                descriptor.stream_id = stream_id.to_string();
            }
            descriptor
        });
        true
    }

    pub fn deactivate_publisher(&self) {
        let mut gop = self.gop_cache.write();
        gop.publisher_active = false;
        gop.frames.clear();
        drop(gop);

        let mut desc = self.descriptor.write();
        desc.descriptor = None;
        drop(desc);

        let _ = self.sender.send(MediaEvent::Closed);
    }

    #[inline]
    pub fn is_published(&self) -> bool {
        self.gop_cache.read().publisher_active
    }

    #[inline]
    pub fn subscribe(&self) -> broadcast::Receiver<MediaEvent> {
        self.sender.subscribe()
    }

    #[inline]
    pub fn descriptor(&self) -> Option<StreamDescriptor> {
        self.descriptor.read().descriptor.clone()
    }

    pub fn snapshot(&self) -> MediaHubSnapshot {
        let desc = self.descriptor.read();
        let gop = self.gop_cache.read();
        MediaHubSnapshot {
            descriptor: desc.descriptor.clone(),
            frames: gop.frames.iter().cloned().collect(),
        }
    }

    pub fn update_descriptor<F>(&self, stream_id: &str, update: F) -> bool
    where
        F: FnOnce(&mut StreamDescriptor) -> bool,
    {
        let mut desc = self.descriptor.write();
        if desc.descriptor.is_none() {
            desc.descriptor = Some(StreamDescriptor {
                stream_id: stream_id.to_string(),
                tracks: Vec::new(),
                ..StreamDescriptor::default()
            });
        }

        let changed = if let Some(descriptor) = &mut desc.descriptor {
            update(descriptor)
        } else {
            false
        };

        let descriptor_snapshot = if changed {
            desc.descriptor_version = desc.descriptor_version.saturating_add(1);
            desc.descriptor.clone()
        } else {
            None
        };
        drop(desc);
        if let Some(descriptor) = descriptor_snapshot {
            let _ = self.sender.send(MediaEvent::Descriptor(descriptor));
        }
        changed
    }

    pub fn ingest(&self, frame: EncodedFrame) {
        // Read descriptor to check for keyframe clearing - short-lived read lock
        let should_clear_gop = {
            let desc = self.descriptor.read();
            frame.keyframe
                && desc
                    .descriptor
                    .as_ref()
                    .and_then(StreamDescriptor::video)
                    .is_some_and(|track| track.track_id == frame.track_id)
        };

        // Write to GOP cache - independent of descriptor lock
        let mut gop = self.gop_cache.write();
        if should_clear_gop {
            gop.frames.clear();
        }
        if gop.frames.len() >= DEFAULT_GOP_CACHE_SIZE {
            gop.frames.pop_front();
        }
        gop.frames.push_back(frame.clone());
        drop(gop);

        let _ = self.sender.send(MediaEvent::Frame(frame));
    }
}

impl Default for MediaStreamHub {
    fn default() -> Self {
        Self::new()
    }
}

pub fn get_or_create_media_stream_hub(stream_id: &str) -> Arc<MediaStreamHub> {
    if let Some(hub) = media_hubs().read().get(stream_id) {
        return Arc::clone(hub);
    }

    let mut hubs = media_hubs().write();
    Arc::clone(
        hubs.entry(stream_id.to_string())
            .or_insert_with(|| Arc::new(MediaStreamHub::new())),
    )
}

pub fn get_media_stream_hub(stream_id: &str) -> Option<Arc<MediaStreamHub>> {
    media_hubs().read().get(stream_id).map(Arc::clone)
}

pub fn maybe_remove_media_stream_hub(stream_id: &str) {
    let should_remove = media_hubs()
        .read()
        .get(stream_id)
        .is_some_and(|hub| !hub.is_published());
    if should_remove {
        media_hubs().write().remove(stream_id);
    }
}

fn media_hubs() -> &'static RwLock<HashMap<String, Arc<MediaStreamHub>>> {
    MEDIA_HUBS.get_or_init(|| RwLock::new(HashMap::new()))
}
