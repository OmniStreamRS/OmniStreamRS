#![allow(dead_code)]

use super::chunk::{read_media_message, RtmpMessage};
use crate::core::registry::StreamRegistry;
use crate::webhook::bus::EVENT_BUS;
use crate::webhook::event::{Event, EventData};
use once_cell::sync::OnceCell;
use parking_lot::RwLock;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tokio::sync::broadcast;
#[derive(Debug)]
pub struct StreamHub {
    sender: broadcast::Sender<RtmpMessage>,
    cache: RwLock<StreamCache>,
}

#[derive(Debug, Default)]
struct StreamCache {
    publisher_active: bool,
    metadata: Option<RtmpMessage>,
    audio_sequence_header: Option<RtmpMessage>,
    video_sequence_header: Option<RtmpMessage>,
    gop_cache: VecDeque<RtmpMessage>,
}

static STREAM_HUBS: OnceCell<RwLock<HashMap<String, Arc<StreamHub>>>> = OnceCell::new();

impl StreamHub {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(1024);
        Self {
            sender,
            cache: RwLock::new(StreamCache::default()),
        }
    }

    pub fn activate_publisher(&self) -> bool {
        let mut cache = self.cache.write();
        if cache.publisher_active {
            return false;
        }
        cache.publisher_active = true;
        cache.metadata = None;
        cache.audio_sequence_header = None;
        cache.video_sequence_header = None;
        cache.gop_cache.clear();
        true
    }

    pub fn deactivate_publisher(&self) {
        let mut cache = self.cache.write();
        cache.publisher_active = false;
        cache.metadata = None;
        cache.audio_sequence_header = None;
        cache.video_sequence_header = None;
        cache.gop_cache.clear();
    }

    pub fn is_published(&self) -> bool {
        self.cache.read().publisher_active
    }

    pub fn subscribe(&self) -> broadcast::Receiver<RtmpMessage> {
        self.sender.subscribe()
    }

    pub fn snapshot(&self) -> Vec<RtmpMessage> {
        let cache = self.cache.read();
        let mut snapshot = Vec::new();
        if let Some(metadata) = cache.metadata.clone() {
            snapshot.push(metadata);
        }
        if let Some(video_sequence_header) = cache.video_sequence_header.clone() {
            snapshot.push(video_sequence_header);
        }
        if let Some(audio_sequence_header) = cache.audio_sequence_header.clone() {
            snapshot.push(audio_sequence_header);
        }
        snapshot.extend(cache.gop_cache.iter().cloned());
        snapshot
    }

    pub fn ingest(&self, message: RtmpMessage) {
        let mut cache = self.cache.write();
        match message.message_type_id {
            super::chunk::MSG_DATA_AMF0 | super::chunk::MSG_DATA_AMF3 => {
                cache.metadata = Some(message.clone());
            }
            super::chunk::MSG_VIDEO => {
                if read_media_message::is_video_sequence_header(&message.payload) {
                    cache.video_sequence_header = Some(message.clone());
                } else {
                    if read_media_message::is_keyframe(&message.payload) {
                        cache.gop_cache.clear();
                    }
                    push_gop_packet(&mut cache.gop_cache, message.clone());
                }
            }
            super::chunk::MSG_AUDIO => {
                if read_media_message::is_audio_sequence_header(&message.payload) {
                    cache.audio_sequence_header = Some(message.clone());
                } else {
                    push_gop_packet(&mut cache.gop_cache, message.clone());
                }
            }
            _ => {}
        }
        drop(cache);
        let _ = self.sender.send(message);
    }
}

pub fn get_or_create_stream_hub(stream_id: &str) -> Arc<StreamHub> {
    if let Some(hub) = stream_hubs().read().get(stream_id) {
        return Arc::clone(hub);
    }

    let mut hubs = stream_hubs().write();
    Arc::clone(
        hubs.entry(stream_id.to_string())
            .or_insert_with(|| Arc::new(StreamHub::new())),
    )
}

pub fn get_stream_hub(stream_id: &str) -> Option<Arc<StreamHub>> {
    stream_hubs().read().get(stream_id).map(Arc::clone)
}

pub fn maybe_remove_stream_hub(stream_id: &str) {
    let should_remove = stream_hubs()
        .read()
        .get(stream_id)
        .map(|hub| !hub.is_published())
        .unwrap_or(false);
    if should_remove {
        stream_hubs().write().remove(stream_id);
    }
}

pub fn current_online(stream_id: &str) -> usize {
    StreamRegistry::global()
        .read()
        .get(stream_id)
        .map(|stream| stream.online)
        .unwrap_or(0)
}

pub fn emit_stream_event(event_name: &str, stream_id: &str, data: EventData) {
    if let Some(bus) = EVENT_BUS.get() {
        let event = Event::new(event_name, bus.server_id())
            .with_stream(stream_id)
            .with_data(data);
        bus.emit(event);
    }
}

fn stream_hubs() -> &'static RwLock<HashMap<String, Arc<StreamHub>>> {
    STREAM_HUBS.get_or_init(|| RwLock::new(HashMap::new()))
}

fn push_gop_packet(gop_cache: &mut VecDeque<RtmpMessage>, message: RtmpMessage) {
    const MAX_GOP_PACKETS: usize = 256;
    if gop_cache.len() >= MAX_GOP_PACKETS {
        gop_cache.pop_front();
    }
    gop_cache.push_back(message);
}
