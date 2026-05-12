use crate::core::playback_kind::PlaybackKind;
use crate::media::transcode::TranscodeKey;
use crate::protocols::rtmp::subscriber_control::SubscriberControl;
use crate::protocols::vod::vod_source::VodSource;
use parking_lot::RwLock;
use std::sync::Arc;
use tokio::task::JoinHandle;

/// Tracks what a single RTMP NetStream is currently doing.
#[derive(Debug)]
pub struct NetStreamState {
    pub published_stream: Option<String>,
    pub subscribed_stream: Option<String>,
    pub subscriber_id: Option<String>,
    pub playback_kind: Option<PlaybackKind>,
    pub(crate) vod_source: Option<VodSource>,
    pub vod_duration_ms: Option<u32>,
    pub vod_playback_rate: f64,
    pub subscriber_task: Option<JoinHandle<()>>,
    pub transcode_key: Option<TranscodeKey>,
    pub control: Arc<RwLock<SubscriberControl>>,
}

impl Default for NetStreamState {
    fn default() -> Self {
        Self {
            published_stream: None,
            subscribed_stream: None,
            subscriber_id: None,
            playback_kind: None,
            vod_source: None,
            vod_duration_ms: None,
            vod_playback_rate: 1.0,
            subscriber_task: None,
            transcode_key: None,
            control: Arc::new(RwLock::new(SubscriberControl::default())),
        }
    }
}
