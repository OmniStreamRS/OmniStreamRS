use anyhow::{anyhow, Context};
use once_cell::sync::OnceCell;
use parking_lot::RwLock;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::broadcast;

use crate::media::transcode::{self, TranscodeKey};
use crate::media::{
    EncodedFrame, MediaCodec, MediaEvent, MediaStreamHub, StreamDescriptor, TrackKind,
};
use crate::protocols::hls::mpegts::TsMuxer;
use crate::protocols::hls::playlist::{live_playlist, HlsSegment};
use crate::utils::config::HlsConfig;

static HLS_LIVE_STREAMS: OnceCell<RwLock<HashMap<String, Arc<HlsLiveStream>>>> = OnceCell::new();

#[derive(Debug)]
pub struct HlsLiveStream {
    config: HlsConfig,
    state: RwLock<HlsState>,
    task_started: AtomicBool,
    stop_requested: AtomicBool,
}

#[derive(Debug, Default)]
struct HlsState {
    descriptor: Option<StreamDescriptor>,
    segments: VecDeque<HlsSegment>,
    current: Option<SegmentBuilder>,
    next_sequence: u64,
    closed: bool,
    last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameOutcome {
    Ignored,
    Written,
}

#[derive(Debug)]
struct SegmentBuilder {
    sequence: u64,
    start_ms: u64,
    end_ms: u64,
    bytes: Vec<u8>,
}

impl HlsLiveStream {
    fn new(config: HlsConfig) -> Self {
        Self {
            config,
            state: RwLock::new(HlsState::default()),
            task_started: AtomicBool::new(false),
            stop_requested: AtomicBool::new(false),
        }
    }

    pub fn playlist(&self, base_path: &str, query: Option<&str>) -> String {
        let state = self.state.read();
        live_playlist(
            &state.segments,
            self.config.segment_duration_ms,
            |sequence| {
                let uri = format!("{}/{sequence:06}.ts", base_path.trim_end_matches('/'));
                query
                    .filter(|query| !query.is_empty())
                    .map(|query| format!("{uri}?{query}"))
                    .unwrap_or(uri)
            },
        )
    }

    pub fn segment(&self, sequence: u64) -> Option<Vec<u8>> {
        self.state
            .read()
            .segments
            .iter()
            .find(|segment| segment.sequence == sequence)
            .map(|segment| segment.bytes.clone())
    }

    pub fn has_segments(&self) -> bool {
        !self.state.read().segments.is_empty()
    }

    pub fn last_error(&self) -> Option<String> {
        self.state.read().last_error.clone()
    }

    pub fn is_running(&self) -> bool {
        self.task_started.load(Ordering::SeqCst)
    }

    pub fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::Release);
    }

    fn start_task(
        self: &Arc<Self>,
        stream_id: String,
        hub: Arc<MediaStreamHub>,
        transcode_key: Option<TranscodeKey>,
    ) -> bool {
        if self.task_started.swap(true, Ordering::SeqCst) {
            return false;
        }
        self.stop_requested.store(false, Ordering::Release);
        let stream = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(error) =
                run_live_segmenter(&stream_id, Arc::clone(&hub), Arc::clone(&stream)).await
            {
                stream.state.write().last_error = Some(error.to_string());
                tracing::warn!(%error, %stream_id, "HLS live segmenter stopped with error");
            }
            if let Some(key) = transcode_key {
                transcode::release_transcoded_stream(&key);
            }
            stream.task_started.store(false, Ordering::SeqCst);
        });
        true
    }
}

pub fn get_existing_hls_live_stream(variant_key: &str) -> Option<Arc<HlsLiveStream>> {
    hls_live_streams().read().get(variant_key).map(Arc::clone)
}

pub fn stop_hls_live_stream(variant_key: &str) {
    if let Some(stream) = hls_live_streams().write().remove(variant_key) {
        stream.request_stop();
    }
}

pub fn get_or_create_hls_live_stream_for_hub(
    variant_key: &str,
    source_stream_id: &str,
    config: &HlsConfig,
    hub: Arc<MediaStreamHub>,
    transcode_key: Option<TranscodeKey>,
) -> anyhow::Result<Arc<HlsLiveStream>> {
    let stream = {
        let mut streams = hls_live_streams().write();
        Arc::clone(
            streams
                .entry(variant_key.to_string())
                .or_insert_with(|| Arc::new(HlsLiveStream::new(config.clone()))),
        )
    };
    if !stream.start_task(source_stream_id.to_string(), hub, transcode_key.clone()) {
        if let Some(key) = transcode_key {
            transcode::release_transcoded_stream(&key);
        }
    }
    Ok(stream)
}

async fn run_live_segmenter(
    stream_id: &str,
    hub: Arc<MediaStreamHub>,
    stream: Arc<HlsLiveStream>,
) -> anyhow::Result<()> {
    let snapshot = hub.snapshot();
    let mut receiver = hub.subscribe();
    let mut descriptor = snapshot.descriptor;
    let mut muxer = descriptor
        .as_ref()
        .map(TsMuxer::new)
        .transpose()
        .with_context(|| format!("create HLS TS muxer for {stream_id}"))?;
    if let Some(descriptor) = &descriptor {
        reset_stream_state(&stream, descriptor.clone());
        for frame in snapshot.frames {
            handle_frame(&stream, descriptor, muxer.as_mut(), frame)?;
        }
    }

    let mut stop_check = tokio::time::interval(std::time::Duration::from_millis(500));
    loop {
        let next_event = tokio::select! {
            _ = stop_check.tick() => {
                if stream.stop_requested.load(Ordering::Acquire) {
                    stream.state.write().closed = true;
                    return Ok(());
                }
                continue;
            }
            event = receiver.recv() => event,
        };
        match next_event {
            Ok(MediaEvent::Descriptor(next_descriptor)) => {
                validate_hls_descriptor(&next_descriptor)?;
                muxer = Some(TsMuxer::new(&next_descriptor)?);
                reset_stream_state(&stream, next_descriptor.clone());
                descriptor = Some(next_descriptor);
            }
            Ok(MediaEvent::Frame(frame)) => {
                let Some(current_descriptor) = descriptor.as_ref() else {
                    continue;
                };
                handle_frame(&stream, current_descriptor, muxer.as_mut(), frame)?;
            }
            Ok(MediaEvent::Closed) => {
                stream.state.write().closed = true;
                return Ok(());
            }
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                tracing::warn!(%stream_id, skipped, "HLS segmenter lagged behind media hub");
            }
            Err(broadcast::error::RecvError::Closed) => return Ok(()),
        }
    }
}

fn validate_hls_descriptor(descriptor: &StreamDescriptor) -> anyhow::Result<()> {
    let video = descriptor
        .video()
        .ok_or_else(|| anyhow!("HLS requires a video track"))?;
    if video.kind != TrackKind::Video || !matches!(video.codec, MediaCodec::Avc | MediaCodec::H264)
    {
        return Err(anyhow!("HLS currently supports H.264 video only"));
    }
    if let Some(audio) = descriptor.audio() {
        if audio.codec != MediaCodec::Aac {
            return Err(anyhow!("HLS currently supports AAC audio only"));
        }
    }
    Ok(())
}

fn reset_stream_state(stream: &HlsLiveStream, descriptor: StreamDescriptor) {
    let mut state = stream.state.write();
    state.descriptor = Some(descriptor);
    state.segments.clear();
    state.current = None;
    state.next_sequence = 0;
    state.closed = false;
    state.last_error = None;
}

fn handle_frame(
    stream: &HlsLiveStream,
    descriptor: &StreamDescriptor,
    muxer: Option<&mut TsMuxer>,
    frame: EncodedFrame,
) -> anyhow::Result<FrameOutcome> {
    let Some(muxer) = muxer else {
        return Ok(FrameOutcome::Ignored);
    };
    let Some(track) = descriptor.track(frame.track_id) else {
        return Ok(FrameOutcome::Ignored);
    };

    let is_video = track.kind == TrackKind::Video;
    let frame_ms = u64::from(frame.dts_ms.min(frame.pts_ms));
    let has_audio = descriptor.audio().is_some();
    let mut state = stream.state.write();

    if is_video && frame.keyframe {
        let ready_to_cut = state.current.as_ref().is_some_and(|segment| {
            segment.duration_ms() >= stream.config.segment_duration_ms.max(200)
        });
        if ready_to_cut {
            finalize_current_segment(&mut state, &stream.config);
        }
    }

    if state.current.is_none() {
        if !(is_video && frame.keyframe) {
            return Ok(FrameOutcome::Ignored);
        }
        let sequence = state.next_sequence;
        state.next_sequence = state.next_sequence.saturating_add(1);
        let mut builder = SegmentBuilder {
            sequence,
            start_ms: frame_ms,
            end_ms: frame_ms,
            bytes: Vec::new(),
        };
        muxer.write_pat_pmt(&mut builder.bytes, has_audio);
        state.current = Some(builder);
    }

    let Some(current) = &mut state.current else {
        return Ok(FrameOutcome::Ignored);
    };
    if muxer.write_frame(descriptor, &frame, &mut current.bytes)? {
        current.end_ms = current
            .end_ms
            .max(u64::from(frame.pts_ms.max(frame.dts_ms)));
        return Ok(FrameOutcome::Written);
    }
    Ok(FrameOutcome::Ignored)
}

fn finalize_current_segment(state: &mut HlsState, config: &HlsConfig) {
    let Some(current) = state.current.take() else {
        return;
    };
    if current.bytes.is_empty() {
        return;
    }
    state.segments.push_back(HlsSegment {
        sequence: current.sequence,
        duration_ms: current.duration_ms().max(1),
        bytes: current.bytes,
    });
    let max_segments = config.playlist_window.max(1).saturating_add(5);
    while state.segments.len() > max_segments {
        state.segments.pop_front();
    }
}

impl SegmentBuilder {
    fn duration_ms(&self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms).max(1)
    }
}

fn hls_live_streams() -> &'static RwLock<HashMap<String, Arc<HlsLiveStream>>> {
    HLS_LIVE_STREAMS.get_or_init(|| RwLock::new(HashMap::new()))
}

#[cfg(test)]
mod tests {
    use super::{
        finalize_current_segment, handle_frame, FrameOutcome, HlsLiveStream, HlsState,
        SegmentBuilder,
    };
    use crate::media::{
        EncodedFrame, MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, VIDEO_TRACK_ID,
    };
    use crate::utils::config::HlsConfig;

    #[test]
    fn finalizing_segments_keeps_sliding_window() {
        let config = HlsConfig {
            playlist_window: 2,
            ..HlsConfig::default()
        };
        let mut state = HlsState::default();
        for sequence in 0..8 {
            state.current = Some(SegmentBuilder {
                sequence,
                start_ms: sequence * 1000,
                end_ms: sequence * 1000 + 1000,
                bytes: vec![sequence as u8],
            });
            finalize_current_segment(&mut state, &config);
        }

        assert_eq!(state.segments.len(), 7);
        assert_eq!(state.segments.front().unwrap().sequence, 1);
        assert_eq!(state.segments.back().unwrap().sequence, 7);
    }

    #[test]
    fn hls_segment_waits_for_next_keyframe_before_finalizing() {
        let stream = HlsLiveStream::new(HlsConfig {
            segment_duration_ms: 1000,
            ..HlsConfig::default()
        });
        let descriptor = StreamDescriptor {
            stream_id: "live/test".to_string(),
            tracks: vec![TrackDescriptor {
                track_id: VIDEO_TRACK_ID,
                kind: TrackKind::Video,
                codec: MediaCodec::Avc,
                clock_rate: 90_000,
                channels: None,
                width: Some(1280),
                height: Some(720),
                fps: Some(25),
                bitrate: None,
                decoder_config: vec![1, 0x64, 0, 31, 0xff, 0xe0, 0],
            }],
            ..StreamDescriptor::default()
        };
        let mut muxer = crate::protocols::hls::mpegts::TsMuxer::new(&descriptor).unwrap();

        assert_eq!(
            handle_frame(
                &stream,
                &descriptor,
                Some(&mut muxer),
                frame(0, true, vec![0, 0, 0, 2, 0x65, 0x88])
            )
            .unwrap(),
            FrameOutcome::Written
        );
        assert_eq!(
            handle_frame(
                &stream,
                &descriptor,
                Some(&mut muxer),
                frame(1000, false, vec![0, 0, 0, 2, 0x41, 0x9a])
            )
            .unwrap(),
            FrameOutcome::Written
        );

        assert_eq!(stream.state.read().segments.len(), 0);
        assert!(stream.state.read().current.is_some());
    }

    #[test]
    fn hls_segment_finalizes_on_next_keyframe_after_target_duration() {
        let stream = HlsLiveStream::new(HlsConfig {
            segment_duration_ms: 1000,
            ..HlsConfig::default()
        });
        let descriptor = StreamDescriptor {
            stream_id: "live/test".to_string(),
            tracks: vec![TrackDescriptor {
                track_id: VIDEO_TRACK_ID,
                kind: TrackKind::Video,
                codec: MediaCodec::Avc,
                clock_rate: 90_000,
                channels: None,
                width: Some(1280),
                height: Some(720),
                fps: Some(25),
                bitrate: None,
                decoder_config: vec![1, 0x64, 0, 31, 0xff, 0xe0, 0],
            }],
            ..StreamDescriptor::default()
        };
        let mut muxer = crate::protocols::hls::mpegts::TsMuxer::new(&descriptor).unwrap();

        handle_frame(
            &stream,
            &descriptor,
            Some(&mut muxer),
            frame(0, true, vec![0, 0, 0, 2, 0x65, 0x88]),
        )
        .unwrap();
        handle_frame(
            &stream,
            &descriptor,
            Some(&mut muxer),
            frame(1000, false, vec![0, 0, 0, 2, 0x41, 0x9a]),
        )
        .unwrap();
        handle_frame(
            &stream,
            &descriptor,
            Some(&mut muxer),
            frame(1040, true, vec![0, 0, 0, 2, 0x65, 0x88]),
        )
        .unwrap();

        assert!(stream.has_segments());
        assert_eq!(stream.state.read().segments.len(), 1);
        assert_eq!(stream.state.read().current.as_ref().unwrap().sequence, 1);
        assert!(stream
            .playlist("/hls/live/test", None)
            .contains("000000.ts"));
    }

    fn frame(ts_ms: u32, keyframe: bool, payload: Vec<u8>) -> EncodedFrame {
        EncodedFrame {
            track_id: VIDEO_TRACK_ID,
            dts_ms: ts_ms,
            pts_ms: ts_ms,
            keyframe,
            payload,
        }
    }
}
