use anyhow::{anyhow, Context};
use once_cell::sync::OnceCell;
use parking_lot::RwLock;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

use crate::core::registry::TranscodeRuntimeInfo;
use crate::media::{
    get_media_stream_hub, get_or_create_media_stream_hub, MediaEvent, MediaStreamHub,
    StreamDescriptor,
};
use crate::protocols::rtmp::chunk::{RtmpMessage, MSG_AUDIO, MSG_DATA_AMF0, MSG_VIDEO};
use crate::protocols::utils::play_query::{codec_matches, normalize_codec_name};

const FLV_HEADER: &[u8] = b"FLV\x01\x05\0\0\0\x09\0\0\0\0";
const DESCRIPTOR_POLL_INTERVAL: Duration = Duration::from_millis(20);
const TRANSCODE_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const FFMPEG_STDERR_TAIL_LINES: usize = 8;
const FFMPEG_STDERR_LINE_LIMIT: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TranscodeKey {
    source_stream_id: String,
    video_codec: Option<String>,
    audio_codec: Option<String>,
    profile: Option<String>,
    video_bitrate: Option<String>,
    audio_bitrate: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<u32>,
    gop: Option<u32>,
    preset: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct TranscodeRequest {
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
}

#[derive(Debug, Clone)]
pub struct TranscodedStream {
    pub key: TranscodeKey,
    pub hub: Arc<MediaStreamHub>,
}

#[derive(Debug)]
struct TranscodeInstance {
    key: TranscodeKey,
    output_stream_id: String,
    hub: Arc<MediaStreamHub>,
    ref_count: AtomicUsize,
    shutdown: Arc<AtomicBool>,
    runtime: Arc<TranscodeRuntime>,
    _task: JoinHandle<()>,
}

#[derive(Debug)]
struct TranscodeRuntime {
    status: RwLock<TranscodeStatus>,
    descriptor_ready: AtomicBool,
    frames_out: AtomicU64,
    bytes_out: AtomicU64,
    started_at: u64,
    updated_at: AtomicU64,
    last_error: RwLock<Option<String>>,
    stderr_tail: RwLock<VecDeque<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TranscodeStatus {
    Starting,
    Running,
    Idle,
    Stopping,
    Failed,
}

static TRANSCODE_INSTANCES: OnceCell<RwLock<HashMap<TranscodeKey, Arc<TranscodeInstance>>>> =
    OnceCell::new();

impl TranscodeKey {
    pub fn source_stream_id(&self) -> &str {
        &self.source_stream_id
    }

    fn output_stream_id(&self) -> String {
        let mut id = format!(
            "{}#transcode:v={}:a={}",
            self.source_stream_id,
            self.video_codec.as_deref().unwrap_or("copy"),
            self.audio_codec.as_deref().unwrap_or("copy")
        );
        if let Some(profile) = &self.profile {
            id.push_str(&format!(":profile={profile}"));
        }
        if let (Some(width), Some(height)) = (self.width, self.height) {
            id.push_str(&format!(":size={}x{}", width, height));
        }
        if let Some(fps) = self.fps {
            id.push_str(&format!(":fps={fps}"));
        }
        if let Some(gop) = self.gop {
            id.push_str(&format!(":gop={gop}"));
        }
        if let Some(video_bitrate) = &self.video_bitrate {
            id.push_str(&format!(":vb={video_bitrate}"));
        }
        if let Some(audio_bitrate) = &self.audio_bitrate {
            id.push_str(&format!(":ab={audio_bitrate}"));
        }
        if let Some(preset) = &self.preset {
            id.push_str(&format!(":preset={preset}"));
        }
        id
    }

    fn label(&self) -> String {
        let mut label = format!(
            "{}|v={}|a={}",
            self.source_stream_id,
            self.video_codec.as_deref().unwrap_or("copy"),
            self.audio_codec.as_deref().unwrap_or("copy")
        );
        if let Some(profile) = &self.profile {
            label.push_str(&format!("|profile={profile}"));
        }
        if let (Some(width), Some(height)) = (self.width, self.height) {
            label.push_str(&format!("|size={}x{}", width, height));
        }
        if let Some(fps) = self.fps {
            label.push_str(&format!("|fps={fps}"));
        }
        if let Some(gop) = self.gop {
            label.push_str(&format!("|gop={gop}"));
        }
        if let Some(video_bitrate) = &self.video_bitrate {
            label.push_str(&format!("|vb={video_bitrate}"));
        }
        if let Some(audio_bitrate) = &self.audio_bitrate {
            label.push_str(&format!("|ab={audio_bitrate}"));
        }
        if let Some(preset) = &self.preset {
            label.push_str(&format!("|preset={preset}"));
        }
        label
    }
}

impl TranscodeRequest {
    pub fn new(video_codec: Option<String>, audio_codec: Option<String>) -> Self {
        Self {
            video_codec,
            audio_codec,
            ..Self::default()
        }
    }

    pub fn from_query(query: Option<&str>) -> Self {
        let Some(query) = query else {
            return Self::default();
        };
        let mut request = Self::new(
            query_codec(
                query,
                &["vcodec", "video_codec", "videoCodec", "video-codec"],
            ),
            query_codec(
                query,
                &["acodec", "audio_codec", "audioCodec", "audio-codec"],
            ),
        );
        if let Some(profile) = query_value(query, &["profile", "transcode_profile"]) {
            request.apply_profile(&profile);
        }
        request.video_bitrate =
            query_bitrate(query, &["vbitrate", "video_bitrate", "videoBitrate", "vb"]);
        request.audio_bitrate =
            query_bitrate(query, &["abitrate", "audio_bitrate", "audioBitrate", "ab"]);
        if let Some((width, height)) = query_resolution(query) {
            request.width = Some(width);
            request.height = Some(height);
        }
        request.width = query_u32(query, &["width", "w"]).or(request.width);
        request.height = query_u32(query, &["height", "h"]).or(request.height);
        request.fps = query_u32(query, &["fps", "framerate"]).or(request.fps);
        request.gop = query_u32(query, &["gop", "keyint", "keyframe_interval"]).or(request.gop);
        request.preset = query_preset(query).or(request.preset);
        request.normalized()
    }

    pub fn is_empty(&self) -> bool {
        self.video_codec.is_none()
            && self.audio_codec.is_none()
            && self.profile.is_none()
            && self.video_bitrate.is_none()
            && self.audio_bitrate.is_none()
            && self.width.is_none()
            && self.height.is_none()
            && self.fps.is_none()
            && self.gop.is_none()
            && self.preset.is_none()
    }

    pub fn is_rtsp_supported_target(&self) -> bool {
        let request = self.clone().normalized();
        request
            .video_codec
            .as_deref()
            .is_none_or(|codec| matches!(codec, "AVC/H.264" | "HEVC/H.265"))
            && request
                .audio_codec
                .as_deref()
                .is_none_or(|codec| matches!(codec, "AAC" | "OPUS"))
    }

    pub fn normalized(mut self) -> Self {
        self.video_codec = self
            .video_codec
            .as_deref()
            .and_then(normalize_codec_name)
            .or_else(|| {
                self.has_video_encode_options()
                    .then(|| "AVC/H.264".to_string())
            });
        self.audio_codec = self
            .audio_codec
            .as_deref()
            .and_then(normalize_codec_name)
            .or_else(|| self.has_audio_encode_options().then(|| "AAC".to_string()));
        self.preset = self.preset.and_then(|preset| normalize_preset(&preset));
        self
    }

    pub fn has_video_encode_options(&self) -> bool {
        self.profile.is_some()
            || self.video_bitrate.is_some()
            || self.width.is_some()
            || self.height.is_some()
            || self.fps.is_some()
            || self.gop.is_some()
            || self.preset.is_some()
    }

    pub fn has_audio_encode_options(&self) -> bool {
        self.profile.is_some() || self.audio_bitrate.is_some()
    }

    fn apply_profile(&mut self, profile: &str) {
        let compact = profile
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>();
        match compact.as_str() {
            "ll" | "lowlatency" => {
                self.profile = Some("low-latency".to_string());
                self.video_codec
                    .get_or_insert_with(|| "AVC/H.264".to_string());
                self.audio_codec.get_or_insert_with(|| "AAC".to_string());
                self.preset.get_or_insert_with(|| "veryfast".to_string());
                self.gop.get_or_insert(30);
            }
            "480p" | "lowlatency480p" | "ll480p" => {
                self.profile = Some("low-latency-480p".to_string());
                self.video_codec
                    .get_or_insert_with(|| "AVC/H.264".to_string());
                self.audio_codec.get_or_insert_with(|| "AAC".to_string());
                self.width.get_or_insert(854);
                self.height.get_or_insert(480);
                self.preset.get_or_insert_with(|| "veryfast".to_string());
                self.gop.get_or_insert(30);
            }
            "720p" | "lowlatency720p" | "ll720p" => {
                self.profile = Some("low-latency-720p".to_string());
                self.video_codec
                    .get_or_insert_with(|| "AVC/H.264".to_string());
                self.audio_codec.get_or_insert_with(|| "AAC".to_string());
                self.width.get_or_insert(1280);
                self.height.get_or_insert(720);
                self.preset.get_or_insert_with(|| "veryfast".to_string());
                self.gop.get_or_insert(30);
            }
            "1080p" | "lowlatency1080p" | "ll1080p" => {
                self.profile = Some("low-latency-1080p".to_string());
                self.video_codec
                    .get_or_insert_with(|| "AVC/H.264".to_string());
                self.audio_codec.get_or_insert_with(|| "AAC".to_string());
                self.width.get_or_insert(1920);
                self.height.get_or_insert(1080);
                self.preset.get_or_insert_with(|| "veryfast".to_string());
                self.gop.get_or_insert(30);
            }
            _ => {}
        }
    }
}

pub fn descriptor_needs_transcode(
    descriptor: &StreamDescriptor,
    video_codec: Option<&str>,
    audio_codec: Option<&str>,
) -> bool {
    let video_transcode = video_codec.is_some_and(|codec| {
        descriptor
            .video()
            .is_some_and(|track| !codec_matches(track.codec, codec))
    });
    let audio_transcode = audio_codec.is_some_and(|codec| {
        descriptor
            .audio()
            .is_some_and(|track| !codec_matches(track.codec, codec))
    });
    video_transcode || audio_transcode
}

pub fn request_needs_transcode(descriptor: &StreamDescriptor, request: &TranscodeRequest) -> bool {
    let request = request.clone().normalized();
    request.has_video_encode_options()
        || request.has_audio_encode_options()
        || descriptor_needs_transcode(
            descriptor,
            request.video_codec.as_deref(),
            request.audio_codec.as_deref(),
        )
}

pub fn get_or_create_transcoded_stream(
    source_stream_id: &str,
    request: TranscodeRequest,
) -> anyhow::Result<TranscodedStream> {
    let request = request.normalized();
    if request.is_empty() {
        return Err(anyhow!(
            "transcode request must specify at least one target codec"
        ));
    }

    let key = TranscodeKey {
        source_stream_id: source_stream_id.to_string(),
        video_codec: request.video_codec.clone(),
        audio_codec: request.audio_codec.clone(),
        profile: request.profile.clone(),
        video_bitrate: request.video_bitrate.clone(),
        audio_bitrate: request.audio_bitrate.clone(),
        width: request.width,
        height: request.height,
        fps: request.fps,
        gop: request.gop,
        preset: request.preset.clone(),
    };

    if let Some(instance) = transcode_instances().read().get(&key) {
        if instance.hub.is_published() {
            instance.shutdown.store(false, Ordering::Release);
            instance.ref_count.fetch_add(1, Ordering::AcqRel);
            instance.runtime.set_status(TranscodeStatus::Running);
            return Ok(TranscodedStream {
                key,
                hub: Arc::clone(&instance.hub),
            });
        }
    }

    let source_hub = get_media_stream_hub(source_stream_id)
        .filter(|hub| hub.is_published())
        .context("source stream is not published")?;
    let output_stream_id = key.output_stream_id();
    let output_hub = get_or_create_media_stream_hub(&output_stream_id);
    if !output_hub.is_published() {
        output_hub.activate_publisher(
            source_stream_id,
            Some(StreamDescriptor {
                stream_id: source_stream_id.to_string(),
                ..StreamDescriptor::default()
            }),
        );
    }

    let shutdown = Arc::new(AtomicBool::new(false));
    let started_at = now_ms();
    let runtime = Arc::new(TranscodeRuntime {
        status: RwLock::new(TranscodeStatus::Starting),
        descriptor_ready: AtomicBool::new(false),
        frames_out: AtomicU64::new(0),
        bytes_out: AtomicU64::new(0),
        started_at,
        updated_at: AtomicU64::new(started_at),
        last_error: RwLock::new(None),
        stderr_tail: RwLock::new(VecDeque::new()),
    });
    let task = spawn_transcode_task(
        key.clone(),
        source_stream_id.to_string(),
        source_hub,
        Arc::clone(&output_hub),
        request,
        Arc::clone(&shutdown),
        Arc::clone(&runtime),
    );
    let instance = Arc::new(TranscodeInstance {
        key: key.clone(),
        output_stream_id,
        hub: Arc::clone(&output_hub),
        ref_count: AtomicUsize::new(1),
        shutdown,
        runtime,
        _task: task,
    });
    transcode_instances()
        .write()
        .insert(key.clone(), Arc::clone(&instance));

    Ok(TranscodedStream {
        key,
        hub: output_hub,
    })
}

pub async fn wait_for_descriptor(
    hub: &MediaStreamHub,
    timeout: Duration,
) -> anyhow::Result<StreamDescriptor> {
    let started_at = Instant::now();
    loop {
        if let Some(descriptor) = hub
            .descriptor()
            .filter(|descriptor| !descriptor.tracks.is_empty())
        {
            return Ok(descriptor);
        }
        if started_at.elapsed() >= timeout {
            return Err(anyhow!("timed out waiting for transcoded descriptor"));
        }
        tokio::time::sleep(DESCRIPTOR_POLL_INTERVAL).await;
    }
}

pub fn release_transcoded_stream(key: &TranscodeKey) {
    let Some(instance) = transcode_instances().read().get(key).map(Arc::clone) else {
        return;
    };
    let previous = instance.ref_count.fetch_sub(1, Ordering::AcqRel);
    if previous != 1 {
        return;
    }
    instance.runtime.set_status(TranscodeStatus::Idle);

    tokio::spawn(async move {
        tokio::time::sleep(TRANSCODE_IDLE_TIMEOUT).await;
        if instance.ref_count.load(Ordering::Acquire) != 0 {
            return;
        }
        instance.runtime.set_status(TranscodeStatus::Stopping);
        instance.shutdown.store(true, Ordering::Release);
    });
}

fn spawn_transcode_task(
    key: TranscodeKey,
    source_stream_id: String,
    source_hub: Arc<MediaStreamHub>,
    output_hub: Arc<MediaStreamHub>,
    request: TranscodeRequest,
    shutdown: Arc<AtomicBool>,
    runtime: Arc<TranscodeRuntime>,
) -> JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        if let Err(error) = run_live_transcode(
            &source_stream_id,
            source_hub,
            Arc::clone(&output_hub),
            request,
            Arc::clone(&shutdown),
            Arc::clone(&runtime),
        ) {
            runtime.set_failed(error.to_string());
            tracing::warn!(%error, stream_id = %source_stream_id, "shared media transcode stopped");
        }
        output_hub.deactivate_publisher();
        remove_instance_if_same(&key, &output_hub);
    })
}

fn run_live_transcode(
    source_stream_id: &str,
    source_hub: Arc<MediaStreamHub>,
    output_hub: Arc<MediaStreamHub>,
    request: TranscodeRequest,
    shutdown: Arc<AtomicBool>,
    runtime: Arc<TranscodeRuntime>,
) -> anyhow::Result<()> {
    let snapshot = source_hub.snapshot();
    let descriptor = snapshot
        .descriptor
        .clone()
        .context("live transcoding requires stream descriptor")?;
    let mut receiver = source_hub.subscribe();
    let mut child = spawn_ffmpeg_live(&request)?;
    let mut stdin = child
        .stdin
        .take()
        .context("ffmpeg transcoder stdin is not piped")?;
    let mut stdout = child
        .stdout
        .take()
        .context("ffmpeg transcoder stdout is not piped")?;
    let stderr = child
        .stderr
        .take()
        .context("ffmpeg transcoder stderr is not piped")?;

    let reader_output_hub = Arc::clone(&output_hub);
    let reader_stream_id = source_stream_id.to_string();
    let reader_runtime = Arc::clone(&runtime);
    let reader = thread::spawn(move || {
        read_transcoded_flv(
            &mut stdout,
            &reader_stream_id,
            &reader_output_hub,
            &reader_runtime,
        )
    });
    let stderr_runtime = Arc::clone(&runtime);
    let stderr_reader = thread::spawn(move || read_ffmpeg_stderr(stderr, &stderr_runtime));

    stdin.write_all(FLV_HEADER)?;
    for packet in crate::media::rtmp::bootstrap_messages(&descriptor) {
        write_flv_tag(&mut stdin, &packet)?;
    }
    for frame in &snapshot.frames {
        if let Some(packet) = crate::media::rtmp::message_from_frame(&descriptor, frame) {
            write_flv_tag(&mut stdin, &packet)?;
        }
    }
    stdin.flush()?;

    let mut current_descriptor = descriptor;
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        match receiver.try_recv() {
            Ok(MediaEvent::Descriptor(descriptor)) => {
                current_descriptor = descriptor.clone();
                for packet in crate::media::rtmp::bootstrap_messages(&descriptor) {
                    write_flv_tag(&mut stdin, &packet)?;
                }
                stdin.flush()?;
            }
            Ok(MediaEvent::Frame(frame)) => {
                if let Some(packet) =
                    crate::media::rtmp::message_from_frame(&current_descriptor, &frame)
                {
                    write_flv_tag(&mut stdin, &packet)?;
                    stdin.flush()?;
                }
            }
            Ok(MediaEvent::Closed) => break,
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => break,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                thread::sleep(DESCRIPTOR_POLL_INTERVAL);
            }
        }
    }

    drop(stdin);
    stop_child(&mut child);
    if stderr_reader.join().is_err() {
        runtime.record_stderr_line("ffmpeg stderr reader panicked");
    }
    match reader.join() {
        Ok(result) => result?,
        Err(_) => return Err(anyhow!("transcode output reader panicked")),
    }
    Ok(())
}

fn read_transcoded_flv<R: Read>(
    reader: &mut R,
    stream_id: &str,
    output_hub: &MediaStreamHub,
    runtime: &TranscodeRuntime,
) -> anyhow::Result<()> {
    let mut header = [0u8; 13];
    reader.read_exact(&mut header).context("read FLV header")?;
    if &header[0..3] != b"FLV" {
        return Err(anyhow!("ffmpeg transcoder did not output FLV"));
    }

    let mut descriptor = StreamDescriptor {
        stream_id: stream_id.to_string(),
        ..StreamDescriptor::default()
    };
    loop {
        let Some(message) = read_flv_tag(reader)? else {
            break;
        };
        if crate::media::rtmp::update_descriptor_from_message(&mut descriptor, &message) {
            runtime.mark_descriptor_ready();
            let descriptor_snapshot = descriptor.clone();
            output_hub.update_descriptor(stream_id, move |current| {
                *current = descriptor_snapshot;
                true
            });
        }
        if let Some(frame) = crate::media::rtmp::frame_from_message(&descriptor, &message) {
            runtime.add_output(frame.payload.len() as u64);
            output_hub.ingest(frame);
        }
    }
    Ok(())
}

fn spawn_ffmpeg_live(request: &TranscodeRequest) -> anyhow::Result<Child> {
    let request = request.clone().normalized();
    let mut command = Command::new("ffmpeg");
    command
        .args(["-hide_banner", "-loglevel", "error", "-fflags", "nobuffer"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args(["-f", "flv", "-i", "pipe:0"]);
    append_video_codec_args(&mut command, &request);
    append_audio_codec_args(&mut command, &request);
    command.args(["-f", "flv", "pipe:1"]);
    command.spawn().context("spawn shared media transcoder")
}

fn append_video_codec_args(command: &mut Command, request: &TranscodeRequest) {
    match request.video_codec.as_deref() {
        Some("AVC/H.264") => {
            let gop = request.gop.unwrap_or(30).to_string();
            command.args([
                "-c:v",
                "libx264",
                "-preset",
                request.preset.as_deref().unwrap_or("veryfast"),
                "-tune",
                "zerolatency",
                "-g",
                &gop,
                "-bf",
                "0",
            ]);
        }
        Some("HEVC/H.265") => {
            let gop = request.gop.unwrap_or(30).to_string();
            command.args([
                "-c:v",
                "libx265",
                "-preset",
                request.preset.as_deref().unwrap_or("veryfast"),
                "-tune",
                "zerolatency",
                "-g",
                &gop,
            ]);
        }
        Some("AV1") => {
            command.args(["-c:v", "libaom-av1", "-cpu-used", "8"]);
        }
        Some("VP9") => {
            command.args(["-c:v", "libvpx-vp9", "-deadline", "realtime"]);
        }
        Some(_) => {
            command.arg("-vn");
        }
        None => {
            command.args(["-c:v", "copy"]);
        }
    }
    if let Some(video_bitrate) = &request.video_bitrate {
        command.args(["-b:v", video_bitrate]);
    }
    if request.width.is_some() || request.height.is_some() {
        let width = request
            .width
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-2".to_string());
        let height = request
            .height
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-2".to_string());
        command.args(["-vf", &format!("scale={width}:{height}")]);
    }
    if let Some(fps) = request.fps {
        command.args(["-r", &fps.to_string()]);
    }
}

fn append_audio_codec_args(command: &mut Command, request: &TranscodeRequest) {
    match request.audio_codec.as_deref() {
        Some("AAC") => {
            command.args(["-c:a", "aac"]);
        }
        Some("OPUS") => {
            command.args(["-c:a", "libopus"]);
        }
        Some("MP3") => {
            command.args(["-c:a", "libmp3lame"]);
        }
        Some(_) => {
            command.arg("-an");
        }
        None => {
            command.args(["-c:a", "copy"]);
        }
    }
    if request.audio_codec.as_deref() != Some("copy") {
        let audio_bitrate = request.audio_bitrate.as_deref().unwrap_or("128k");
        if request.audio_codec.is_some() {
            command.args(["-b:a", audio_bitrate]);
        }
    }
}

fn read_ffmpeg_stderr<R: Read>(reader: R, runtime: &TranscodeRuntime) {
    let reader = BufReader::new(reader);
    for line in reader.lines() {
        match line {
            Ok(line) => {
                let line = line.trim();
                if !line.is_empty() {
                    runtime.record_stderr_line(line);
                }
            }
            Err(error) => {
                runtime.record_stderr_line(&format!("failed to read ffmpeg stderr: {error}"));
                break;
            }
        }
    }
}

fn trim_stderr_line(line: &str) -> String {
    let line = line.trim();
    if line.len() <= FFMPEG_STDERR_LINE_LIMIT {
        return line.to_string();
    }
    let end = line
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= FFMPEG_STDERR_LINE_LIMIT)
        .last()
        .unwrap_or(0);
    format!("{}...", &line[..end])
}

fn query_value(query: &str, keys: &[&str]) -> Option<String> {
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if keys.contains(&key.as_ref()) && !value.is_empty() {
            return Some(value.into_owned());
        }
    }
    None
}

fn query_codec(query: &str, keys: &[&str]) -> Option<String> {
    query_value(query, keys).and_then(|value| normalize_codec_name(&value))
}

fn query_u32(query: &str, keys: &[&str]) -> Option<u32> {
    query_value(query, keys).and_then(|value| value.parse::<u32>().ok())
}

fn query_bitrate(query: &str, keys: &[&str]) -> Option<String> {
    let value = query_value(query, keys)?;
    normalize_bitrate(&value)
}

fn query_preset(query: &str) -> Option<String> {
    query_value(query, &["preset", "encoder_preset"]).and_then(|value| normalize_preset(&value))
}

fn query_resolution(query: &str) -> Option<(u32, u32)> {
    let value = query_value(query, &["resolution", "size"])?;
    let (width, height) = value.split_once('x').or_else(|| value.split_once('X'))?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

fn normalize_bitrate(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    if value.is_empty() {
        return None;
    }
    if value.chars().all(|ch| ch.is_ascii_digit()) {
        return Some(format!("{value}k"));
    }
    if value
        .strip_suffix('k')
        .or_else(|| value.strip_suffix('m'))
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit()))
    {
        return Some(value);
    }
    None
}

fn normalize_preset(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    match value.as_str() {
        "ultrafast" | "superfast" | "veryfast" | "faster" | "fast" | "medium" | "slow"
        | "slower" | "veryslow" => Some(value),
        _ => None,
    }
}

fn read_flv_tag<R: Read>(reader: &mut R) -> anyhow::Result<Option<RtmpMessage>> {
    let mut header = [0u8; 11];
    let mut read = 0usize;
    while read < header.len() {
        let n = reader.read(&mut header[read..])?;
        if n == 0 {
            return if read == 0 {
                Ok(None)
            } else {
                Err(anyhow!("truncated FLV tag header"))
            };
        }
        read += n;
    }
    let message_type_id = header[0];
    let data_size = ((header[1] as usize) << 16) | ((header[2] as usize) << 8) | header[3] as usize;
    let timestamp = ((header[7] as u32) << 24)
        | ((header[4] as u32) << 16)
        | ((header[5] as u32) << 8)
        | header[6] as u32;
    let mut payload = vec![0u8; data_size];
    reader.read_exact(&mut payload)?;
    let mut previous_tag_size = [0u8; 4];
    reader.read_exact(&mut previous_tag_size)?;
    if !matches!(message_type_id, MSG_AUDIO | MSG_VIDEO | MSG_DATA_AMF0) {
        return read_flv_tag(reader);
    }
    Ok(Some(RtmpMessage {
        timestamp,
        message_type_id,
        message_stream_id: 0,
        payload,
    }))
}

fn write_flv_tag<W: Write>(writer: &mut W, message: &RtmpMessage) -> anyhow::Result<()> {
    if !matches!(
        message.message_type_id,
        MSG_AUDIO | MSG_VIDEO | MSG_DATA_AMF0
    ) {
        return Ok(());
    }
    let size = message.payload.len();
    if size > 0xFF_FFFF {
        return Ok(());
    }
    let timestamp = message.timestamp;
    writer.write_all(&[
        message.message_type_id,
        ((size >> 16) & 0xff) as u8,
        ((size >> 8) & 0xff) as u8,
        (size & 0xff) as u8,
        ((timestamp >> 16) & 0xff) as u8,
        ((timestamp >> 8) & 0xff) as u8,
        (timestamp & 0xff) as u8,
        ((timestamp >> 24) & 0xff) as u8,
        0,
        0,
        0,
    ])?;
    writer.write_all(&message.payload)?;
    writer.write_all(&((size + 11) as u32).to_be_bytes())?;
    Ok(())
}

fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

impl TranscodeRuntime {
    fn set_status(&self, status: TranscodeStatus) {
        *self.status.write() = status;
        self.touch();
    }

    fn set_failed(&self, error: String) {
        *self.status.write() = TranscodeStatus::Failed;
        let summary = self
            .stderr_summary()
            .map(|stderr| format!("{error}; ffmpeg stderr: {stderr}"))
            .unwrap_or(error);
        *self.last_error.write() = Some(summary);
        self.touch();
    }

    fn mark_descriptor_ready(&self) {
        self.descriptor_ready.store(true, Ordering::Release);
        self.set_status(TranscodeStatus::Running);
    }

    fn add_output(&self, bytes: u64) {
        self.frames_out.fetch_add(1, Ordering::AcqRel);
        self.bytes_out.fetch_add(bytes, Ordering::AcqRel);
        self.touch();
    }

    fn record_stderr_line(&self, line: &str) {
        let line = trim_stderr_line(line);
        if line.is_empty() {
            return;
        }
        let mut tail = self.stderr_tail.write();
        if tail.len() >= FFMPEG_STDERR_TAIL_LINES {
            tail.pop_front();
        }
        tail.push_back(line.clone());
        drop(tail);
        *self.last_error.write() = Some(line);
        self.touch();
    }

    fn stderr_summary(&self) -> Option<String> {
        let tail = self.stderr_tail.read();
        if tail.is_empty() {
            None
        } else {
            Some(tail.iter().cloned().collect::<Vec<_>>().join(" | "))
        }
    }

    fn touch(&self) {
        self.updated_at.store(now_ms(), Ordering::Release);
    }
}

impl TranscodeStatus {
    fn as_str(self) -> &'static str {
        match self {
            TranscodeStatus::Starting => "starting",
            TranscodeStatus::Running => "running",
            TranscodeStatus::Idle => "idle",
            TranscodeStatus::Stopping => "stopping",
            TranscodeStatus::Failed => "failed",
        }
    }
}

pub fn snapshots_for_stream(stream_id: &str) -> Vec<TranscodeRuntimeInfo> {
    transcode_instances()
        .read()
        .values()
        .filter(|instance| instance.key.source_stream_id == stream_id)
        .map(|instance| instance.snapshot())
        .collect()
}

impl TranscodeInstance {
    fn snapshot(&self) -> TranscodeRuntimeInfo {
        TranscodeRuntimeInfo {
            key: self.key.label(),
            output_stream_id: self.output_stream_id.clone(),
            video_codec: self.key.video_codec.clone(),
            audio_codec: self.key.audio_codec.clone(),
            profile: self.key.profile.clone(),
            video_bitrate: self.key.video_bitrate.clone(),
            audio_bitrate: self.key.audio_bitrate.clone(),
            width: self.key.width,
            height: self.key.height,
            fps: self.key.fps,
            gop: self.key.gop,
            preset: self.key.preset.clone(),
            status: self.runtime.status.read().as_str().to_string(),
            ref_count: self.ref_count.load(Ordering::Acquire),
            descriptor_ready: self.runtime.descriptor_ready.load(Ordering::Acquire),
            frames_out: self.runtime.frames_out.load(Ordering::Acquire),
            bytes_out: self.runtime.bytes_out.load(Ordering::Acquire),
            started_at: self.runtime.started_at,
            updated_at: self.runtime.updated_at.load(Ordering::Acquire),
            last_error: self.runtime.last_error.read().clone(),
        }
    }
}

fn transcode_instances() -> &'static RwLock<HashMap<TranscodeKey, Arc<TranscodeInstance>>> {
    TRANSCODE_INSTANCES.get_or_init(|| RwLock::new(HashMap::new()))
}

fn remove_instance_if_same(key: &TranscodeKey, hub: &Arc<MediaStreamHub>) {
    let should_remove = transcode_instances()
        .read()
        .get(key)
        .is_some_and(|instance| Arc::ptr_eq(&instance.hub, hub));
    if should_remove {
        transcode_instances().write().remove(key);
    }
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::{descriptor_needs_transcode, trim_stderr_line, TranscodeRequest};
    use crate::media::{
        MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, AUDIO_TRACK_ID, VIDEO_TRACK_ID,
    };

    #[test]
    fn rtsp_first_stage_accepts_packetized_targets() {
        assert!(
            TranscodeRequest::new(Some("AVC/H.264".into()), Some("AAC".into()))
                .is_rtsp_supported_target()
        );
        assert!(
            TranscodeRequest::new(Some("HEVC/H.265".into()), Some("AAC".into()))
                .is_rtsp_supported_target()
        );
        assert!(
            TranscodeRequest::new(Some("AVC/H.264".into()), Some("OPUS".into()))
                .is_rtsp_supported_target()
        );
        assert!(
            !TranscodeRequest::new(Some("AV1".into()), Some("AAC".into()))
                .is_rtsp_supported_target()
        );
        assert!(
            !TranscodeRequest::new(Some("AVC/H.264".into()), Some("MP3".into()))
                .is_rtsp_supported_target()
        );
    }

    #[test]
    fn descriptor_transcode_check_only_requests_mismatched_tracks() {
        let descriptor = StreamDescriptor {
            stream_id: "live/test".to_string(),
            tracks: vec![
                TrackDescriptor {
                    track_id: VIDEO_TRACK_ID,
                    kind: TrackKind::Video,
                    codec: MediaCodec::Avc,
                    clock_rate: 90_000,
                    channels: None,
                    width: Some(1280),
                    height: Some(720),
                    fps: Some(25),
                    bitrate: None,
                    decoder_config: Vec::new(),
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
                    decoder_config: Vec::new(),
                },
            ],
            ..StreamDescriptor::default()
        };

        assert!(!descriptor_needs_transcode(
            &descriptor,
            Some("h264"),
            Some("aac")
        ));
        assert!(descriptor_needs_transcode(
            &descriptor,
            Some("h265"),
            Some("aac")
        ));
        assert!(descriptor_needs_transcode(
            &descriptor,
            Some("h264"),
            Some("opus")
        ));
        assert!(!descriptor_needs_transcode(&descriptor, None, None));
    }

    #[test]
    fn trims_ffmpeg_stderr_lines_for_runtime_snapshots() {
        let long = format!("{}错误", "x".repeat(600));
        let trimmed = trim_stderr_line(&long);
        assert!(trimmed.ends_with("..."));
        assert!(trimmed.len() <= 515);
        assert_eq!(trim_stderr_line("  encoder failed  "), "encoder failed");
    }
}
