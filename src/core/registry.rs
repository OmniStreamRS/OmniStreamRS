use chrono::Utc;
use once_cell::sync::OnceCell;
use parking_lot::RwLock;
use serde::Serialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use tracing::info;
use utoipa::ToSchema;

pub static REGISTRY_STREAMS: OnceCell<RwLock<StreamRegistry>> = OnceCell::new();

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    #[default]
    Live,
    Vod,
    Custom,
}

#[derive(Debug, Clone, Default)]
pub struct StreamRegistration {
    pub stream_kind: StreamKind,
    pub publisher: Option<String>,
    pub source_protocol: Option<String>,
    pub source_transport: Option<String>,
    pub source_path: Option<String>,
    pub source_url: Option<String>,
    pub duration_ms: Option<u32>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct StreamInfo {
    pub app_id: String,
    pub stream_id: String,
    pub stream_kind: StreamKind,
    pub publisher: String,
    pub source_protocol: Option<String>,
    pub source_transport: Option<String>,
    pub source_video_codec: Option<String>,
    pub source_audio_codec: Option<String>,
    pub source_path: Option<String>,
    pub source_url: Option<String>,
    pub duration_ms: Option<u32>,
    pub online: usize,
    pub subscribers: Vec<SubscriberInfo>,
    pub created_at: u64,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_sample_rate: Option<u32>,
    pub audio_channels: Option<u16>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    pub video_bitrate: Option<u32>,
    pub audio_bitrate: Option<u32>,
    pub gop: Option<u32>,
    pub publisher_bytes: u64,
    pub subscriber_bytes: u64,
    pub transcodes: Vec<TranscodeRuntimeInfo>,
}

#[derive(Debug, Clone, Default, Serialize, ToSchema)]
pub struct TranscodeRuntimeInfo {
    pub key: String,
    pub output_stream_id: String,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub profile: Option<String>,
    pub video_bitrate: Option<String>,
    pub audio_bitrate: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    pub gop: Option<u32>,
    pub preset: Option<String>,
    pub status: String,
    pub ref_count: usize,
    pub descriptor_ready: bool,
    pub frames_out: u64,
    pub bytes_out: u64,
    pub started_at: u64,
    pub updated_at: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubscriberInfo {
    pub id: String,
    pub stream_id: String,
    pub protocol: String,
    pub transport: Option<String>,
    pub app: Option<String>,
    pub ip: Option<String>,
    pub port: Option<u16>,
    pub client_addr: Option<String>,
    pub message_stream_id: u32,
    pub requested_video_codec: Option<String>,
    pub requested_audio_codec: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_sample_rate: Option<u32>,
    pub audio_channels: Option<u16>,
    pub bytes_out: u64,
    pub rtcp_fraction_lost: Option<u8>,
    pub rtcp_cumulative_lost: Option<i32>,
    pub rtcp_jitter: Option<u32>,
    pub rtcp_lsr: Option<u32>,
    pub rtcp_dlsr: Option<u32>,
    pub rtcp_rtt_ms: Option<u32>,
    pub rtcp_updated_at: Option<u64>,
    pub rtcp_samples: Vec<RtcpReceptionSample>,
    pub created_at: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct RtcpReceptionInfo {
    pub fraction_lost: u8,
    pub cumulative_lost: i32,
    pub jitter: u32,
    pub lsr: u32,
    pub dlsr: u32,
    pub rtt_ms: Option<u32>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RtcpReceptionSample {
    pub fraction_lost: u8,
    pub cumulative_lost: i32,
    pub jitter: u32,
    pub rtt_ms: Option<u32>,
    pub updated_at: u64,
}

const RTCP_SAMPLE_WINDOW: usize = 30;

impl SubscriberInfo {
    pub fn new(
        protocol: impl Into<String>,
        stream_id: &str,
        app: Option<&str>,
        message_stream_id: u32,
        peer_addr: Option<SocketAddr>,
    ) -> Self {
        let created_at = Utc::now().timestamp_millis() as u64;
        let protocol = protocol.into();
        Self {
            id: format!(
                "{}:{}:{}",
                protocol,
                peer_addr
                    .map(|addr| addr.to_string())
                    .unwrap_or_else(|| "unknown".to_string()),
                message_stream_id
            ),
            stream_id: stream_id.to_string(),
            protocol,
            transport: None,
            app: app.map(str::to_string),
            ip: peer_addr.map(|addr| addr.ip().to_string()),
            port: peer_addr.map(|addr| addr.port()),
            client_addr: peer_addr.map(|addr| addr.to_string()),
            message_stream_id,
            requested_video_codec: None,
            requested_audio_codec: None,
            video_codec: None,
            audio_codec: None,
            audio_sample_rate: None,
            audio_channels: None,
            bytes_out: 0,
            rtcp_fraction_lost: None,
            rtcp_cumulative_lost: None,
            rtcp_jitter: None,
            rtcp_lsr: None,
            rtcp_dlsr: None,
            rtcp_rtt_ms: None,
            rtcp_updated_at: None,
            rtcp_samples: Vec::new(),
            created_at,
        }
    }

    pub fn with_requested_codecs(
        mut self,
        video_codec: Option<String>,
        audio_codec: Option<String>,
    ) -> Self {
        self.requested_video_codec = video_codec.clone();
        self.requested_audio_codec = audio_codec.clone();
        self.video_codec = video_codec;
        self.audio_codec = audio_codec;
        self
    }

    pub fn with_transport(mut self, transport: impl Into<String>) -> Self {
        self.transport = Some(transport.into());
        self
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MediaInfo {
    pub video_codec: String,
    pub audio_codec: String,
    pub audio_sample_rate: u32,
    pub audio_channels: u16,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_bitrate: u32,
    pub audio_bitrate: u32,
    pub gop: u32,
}

pub struct StreamRegistry {
    streams: HashMap<String, StreamInfo>,
}

fn split_stream_id(id: &str) -> (String, String) {
    id.split_once('/')
        .map(|(app_id, stream_id)| (app_id.to_string(), stream_id.to_string()))
        .unwrap_or_else(|| ("live".to_string(), id.to_string()))
}

impl Default for StreamRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamRegistry {
    pub fn global() -> &'static RwLock<Self> {
        REGISTRY_STREAMS.get_or_init(|| RwLock::new(Self::new()))
    }

    pub fn new() -> Self {
        Self {
            streams: HashMap::new(),
        }
    }

    pub fn publish(&mut self, id: String, publisher: String) {
        self.register(
            id,
            StreamRegistration {
                stream_kind: StreamKind::Live,
                publisher: Some(publisher),
                ..StreamRegistration::default()
            },
        );
    }

    pub fn register_live(
        &mut self,
        id: String,
        publisher: impl Into<String>,
        source_protocol: impl Into<String>,
    ) {
        self.register(
            id,
            StreamRegistration {
                stream_kind: StreamKind::Live,
                publisher: Some(publisher.into()),
                source_protocol: Some(source_protocol.into()),
                ..StreamRegistration::default()
            },
        );
    }

    pub fn register_vod(
        &mut self,
        id: String,
        source_path: impl Into<String>,
        duration_ms: Option<u32>,
        source_protocol: impl Into<String>,
    ) {
        self.register(
            id,
            StreamRegistration {
                stream_kind: StreamKind::Vod,
                publisher: Some("vod".to_string()),
                source_protocol: Some(source_protocol.into()),
                source_path: Some(source_path.into()),
                duration_ms,
                ..StreamRegistration::default()
            },
        );
    }

    pub fn register_custom(&mut self, id: String, registration: StreamRegistration) {
        self.register(id, registration);
    }

    pub fn register(&mut self, id: String, registration: StreamRegistration) {
        let now = Utc::now().timestamp_millis() as u64;
        let existing = self.streams.remove(&id);
        let preserve_runtime = existing
            .as_ref()
            .is_some_and(|stream| stream.stream_kind == registration.stream_kind);
        let (
            online,
            subscribers,
            created_at,
            source_video_codec,
            source_audio_codec,
            source_transport,
            video_codec,
            audio_codec,
            audio_sample_rate,
            audio_channels,
            width,
            height,
            fps,
            video_bitrate,
            audio_bitrate,
            gop,
            publisher_bytes,
            subscriber_bytes,
        ) = if preserve_runtime {
            let stream = existing.expect("existing stream checked above");
            (
                stream.online,
                stream.subscribers,
                stream.created_at,
                stream.source_video_codec,
                stream.source_audio_codec,
                stream.source_transport,
                stream.video_codec,
                stream.audio_codec,
                stream.audio_sample_rate,
                stream.audio_channels,
                stream.width,
                stream.height,
                stream.fps,
                stream.video_bitrate,
                stream.audio_bitrate,
                stream.gop,
                stream.publisher_bytes,
                stream.subscriber_bytes,
            )
        } else {
            (
                0,
                Vec::new(),
                now,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                0,
                0,
            )
        };

        let (app_id, stream_id) = split_stream_id(&id);
        self.streams.insert(
            id,
            StreamInfo {
                app_id,
                stream_id,
                stream_kind: registration.stream_kind,
                publisher: registration
                    .publisher
                    .unwrap_or_else(|| "unknown".to_string()),
                source_protocol: registration.source_protocol,
                source_transport: registration.source_transport.or(source_transport),
                source_video_codec,
                source_audio_codec,
                source_path: registration.source_path,
                source_url: registration.source_url,
                duration_ms: registration.duration_ms,
                online,
                subscribers,
                created_at,
                video_codec,
                audio_codec,
                audio_sample_rate,
                audio_channels,
                width,
                height,
                fps,
                video_bitrate,
                audio_bitrate,
                gop,
                publisher_bytes,
                subscriber_bytes,
                transcodes: Vec::new(),
            },
        );
    }

    pub fn update_media_info(&mut self, stream_id: &str, media_info: MediaInfo) {
        if let Some(stream) = self.streams.get_mut(stream_id) {
            stream.video_codec = Some(media_info.video_codec);
            stream.audio_codec = Some(media_info.audio_codec);
            stream.audio_sample_rate = Some(media_info.audio_sample_rate);
            stream.audio_channels = Some(media_info.audio_channels);
            stream.width = Some(media_info.width);
            stream.height = Some(media_info.height);
            stream.fps = Some(media_info.fps);
            stream.video_bitrate = Some(media_info.video_bitrate);
            stream.audio_bitrate = Some(media_info.audio_bitrate);
            stream.gop = Some(media_info.gop);
            for subscriber in &mut stream.subscribers {
                if subscriber.requested_video_codec.is_some() {
                    continue;
                }
                subscriber.video_codec = stream.video_codec.clone();
            }
            for subscriber in &mut stream.subscribers {
                if subscriber.requested_audio_codec.is_some() {
                    continue;
                }
                subscriber.audio_codec = stream.audio_codec.clone();
                subscriber.audio_sample_rate = stream.audio_sample_rate;
                subscriber.audio_channels = stream.audio_channels;
            }
            log_stream_media_ready(stream_id, stream);
        }
    }

    pub fn update_duration_ms(&mut self, stream_id: &str, duration_ms: Option<u32>) {
        if let Some(stream) = self.streams.get_mut(stream_id) {
            if duration_ms.is_some() {
                stream.duration_ms = duration_ms;
            }
        }
    }

    pub fn update_source_info(
        &mut self,
        stream_id: &str,
        source_protocol: impl Into<String>,
        source_video_codec: Option<String>,
        source_audio_codec: Option<String>,
    ) {
        if let Some(stream) = self.streams.get_mut(stream_id) {
            stream.source_protocol = Some(source_protocol.into());
            if let Some(codec) = source_video_codec {
                stream.source_video_codec = Some(codec);
            }
            if let Some(codec) = source_audio_codec {
                stream.source_audio_codec = Some(codec);
            }
        }
    }

    pub fn update_source_transport(&mut self, stream_id: &str, transport: impl Into<String>) {
        if let Some(stream) = self.streams.get_mut(stream_id) {
            stream.source_transport = Some(transport.into());
        }
    }

    pub fn unpublish(&mut self, id: &str) {
        self.streams.remove(id);
    }

    pub fn subscribe(&mut self, id: &str, mut subscriber: SubscriberInfo) -> Option<String> {
        if let Some(stream) = self.streams.get_mut(id) {
            subscriber.stream_id = id.to_string();
            if subscriber.video_codec.is_none() {
                subscriber.video_codec = stream
                    .video_codec
                    .clone()
                    .or_else(|| stream.source_video_codec.clone());
            }
            if subscriber.audio_codec.is_none() {
                subscriber.audio_codec = stream
                    .audio_codec
                    .clone()
                    .or_else(|| stream.source_audio_codec.clone());
            }
            if subscriber.audio_sample_rate.is_none() {
                subscriber.audio_sample_rate = stream.audio_sample_rate;
            }
            if subscriber.audio_channels.is_none() {
                subscriber.audio_channels = stream.audio_channels;
            }
            let subscriber_id = subscriber.id.clone();
            log_subscribe(stream, &subscriber);
            stream.subscribers.retain(|item| item.id != subscriber_id);
            stream.subscribers.push(subscriber);
            stream.online = stream.subscribers.len();
            Some(subscriber_id)
        } else {
            None
        }
    }

    pub fn unsubscribe(&mut self, id: &str, subscriber_id: Option<&str>) {
        if let Some(stream) = self.streams.get_mut(id) {
            if let Some(subscriber_id) = subscriber_id {
                stream
                    .subscribers
                    .retain(|subscriber| subscriber.id != subscriber_id);
                stream.online = stream.subscribers.len();
            } else if stream.subscribers.pop().is_some() {
                stream.online = stream.subscribers.len();
            } else {
                stream.online = stream.online.saturating_sub(1);
            }
        }
    }

    pub fn add_publisher_bytes(&mut self, stream_id: &str, bytes: u64) {
        if bytes == 0 {
            return;
        }
        if let Some(stream) = self.streams.get_mut(stream_id) {
            stream.publisher_bytes = stream.publisher_bytes.saturating_add(bytes);
        }
    }

    pub fn add_subscriber_bytes(
        &mut self,
        stream_id: &str,
        subscriber_id: Option<&str>,
        bytes: u64,
    ) {
        if bytes == 0 {
            return;
        }
        if let Some(stream) = self.streams.get_mut(stream_id) {
            stream.subscriber_bytes = stream.subscriber_bytes.saturating_add(bytes);
            if let Some(subscriber_id) = subscriber_id {
                if let Some(subscriber) = stream
                    .subscribers
                    .iter_mut()
                    .find(|subscriber| subscriber.id == subscriber_id)
                {
                    subscriber.bytes_out = subscriber.bytes_out.saturating_add(bytes);
                }
            }
        }
    }

    pub fn update_subscriber_rtcp(
        &mut self,
        stream_id: &str,
        subscriber_id: Option<&str>,
        info: RtcpReceptionInfo,
    ) {
        let Some(subscriber_id) = subscriber_id else {
            return;
        };
        if let Some(stream) = self.streams.get_mut(stream_id) {
            if let Some(subscriber) = stream
                .subscribers
                .iter_mut()
                .find(|subscriber| subscriber.id == subscriber_id)
            {
                let updated_at = Utc::now().timestamp_millis() as u64;
                subscriber.rtcp_fraction_lost = Some(info.fraction_lost);
                subscriber.rtcp_cumulative_lost = Some(info.cumulative_lost);
                subscriber.rtcp_jitter = Some(info.jitter);
                subscriber.rtcp_lsr = Some(info.lsr);
                subscriber.rtcp_dlsr = Some(info.dlsr);
                subscriber.rtcp_rtt_ms = info.rtt_ms;
                subscriber.rtcp_updated_at = Some(updated_at);
                subscriber.rtcp_samples.push(RtcpReceptionSample {
                    fraction_lost: info.fraction_lost,
                    cumulative_lost: info.cumulative_lost,
                    jitter: info.jitter,
                    rtt_ms: info.rtt_ms,
                    updated_at,
                });
                let overflow = subscriber
                    .rtcp_samples
                    .len()
                    .saturating_sub(RTCP_SAMPLE_WINDOW);
                if overflow > 0 {
                    subscriber.rtcp_samples.drain(0..overflow);
                }
            }
        }
    }

    pub fn remove_if_idle_transient(&mut self, id: &str) {
        let should_remove = self.streams.get(id).is_some_and(|stream| {
            stream.online == 0 && matches!(&stream.stream_kind, StreamKind::Vod)
        });
        if should_remove {
            self.streams.remove(id);
        }
    }

    pub fn list(&self) -> Vec<StreamInfo> {
        self.streams.values().cloned().collect()
    }

    pub fn get(&self, id: &str) -> Option<StreamInfo> {
        self.streams.get(id).cloned()
    }

    /// Get stream info without holding write lock - allows safe read-only access
    pub fn get_with_lock() -> impl Fn(&str) -> Option<StreamInfo> {
        |id: &str| Self::global().read().streams.get(id).cloned()
    }
}

fn log_stream_media_ready(stream_id: &str, stream: &StreamInfo) {
    info!(
        stream_id = stream_id,
        app_id = stream.app_id,
        name = stream.stream_id,
        kind = ?stream.stream_kind,
        source_protocol = stream.source_protocol.as_deref().unwrap_or("-"),
        source_transport = stream.source_transport.as_deref().unwrap_or("-"),
        source_video_codec = stream.source_video_codec.as_deref().unwrap_or("-"),
        source_audio_codec = stream.source_audio_codec.as_deref().unwrap_or("-"),
        video_codec = stream.video_codec.as_deref().unwrap_or("-"),
        audio_codec = stream.audio_codec.as_deref().unwrap_or("-"),
        width = stream.width.unwrap_or(0),
        height = stream.height.unwrap_or(0),
        fps = stream.fps.unwrap_or(0),
        video_bitrate_kbps = stream.video_bitrate.unwrap_or(0),
        audio_bitrate_kbps = stream.audio_bitrate.unwrap_or(0),
        audio_sample_rate = stream.audio_sample_rate.unwrap_or(0),
        audio_channels = stream.audio_channels.unwrap_or(0),
        gop = stream.gop.unwrap_or(0),
        "stream media ready"
    );
}

fn log_subscribe(stream: &StreamInfo, subscriber: &SubscriberInfo) {
    info!(
        stream_id = subscriber.stream_id,
        app_id = stream.app_id,
        name = stream.stream_id,
        protocol = subscriber.protocol,
        transport = subscriber.transport.as_deref().unwrap_or("-"),
        client_addr = subscriber.client_addr.as_deref().unwrap_or("-"),
        requested_video_codec = subscriber.requested_video_codec.as_deref().unwrap_or("-"),
        requested_audio_codec = subscriber.requested_audio_codec.as_deref().unwrap_or("-"),
        video_codec = subscriber.video_codec.as_deref().unwrap_or("-"),
        audio_codec = subscriber.audio_codec.as_deref().unwrap_or("-"),
        width = stream.width.unwrap_or(0),
        height = stream.height.unwrap_or(0),
        fps = stream.fps.unwrap_or(0),
        video_bitrate_kbps = stream.video_bitrate.unwrap_or(0),
        audio_bitrate_kbps = stream.audio_bitrate.unwrap_or(0),
        audio_sample_rate = subscriber.audio_sample_rate.unwrap_or(0),
        audio_channels = subscriber.audio_channels.unwrap_or(0),
        "subscriber started"
    );
}

#[cfg(test)]
mod tests {
    use super::StreamRegistry;

    #[test]
    fn stream_info_splits_app_and_stream_id() {
        let mut registry = StreamRegistry::new();

        registry.register_live("live/test".to_string(), "127.0.0.1:1935", "rtmp");

        let stream = registry.get("live/test").expect("stream registered");
        assert_eq!(stream.app_id, "live");
        assert_eq!(stream.stream_id, "test");
    }
}
