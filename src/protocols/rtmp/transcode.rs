use crate::protocols::rtmp::chunk::{
    OutboundPacket, RtmpMessage, MSG_AUDIO, MSG_DATA_AMF0, MSG_VIDEO,
};
use crate::protocols::rtmp::subscriber_control::normalize_codec_name;
use crate::protocols::rtmp::utils::send_counted_media_message;
use anyhow::{anyhow, Context};
use parking_lot::RwLock;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use super::subscriber_control::SubscriberControl;

#[derive(Debug, Clone)]
pub struct TranscodeOptions {
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub receive_video: bool,
    pub receive_audio: bool,
    pub playback_rate: f64,
}

pub fn vod_request_needs_transcode(video_codec: Option<&str>, audio_codec: Option<&str>) -> bool {
    video_codec.is_some_and(|codec| normalize_codec_name(codec).as_deref() != Some("AVC/H.264"))
        || audio_codec.is_some_and(|codec| normalize_codec_name(codec).as_deref() != Some("AAC"))
}

#[allow(clippy::too_many_arguments)]
pub fn stream_vod_transcoded(
    path: &Path,
    start_ms: u32,
    duration_ms: Option<u32>,
    options: TranscodeOptions,
    control: Arc<RwLock<SubscriberControl>>,
    tx: mpsc::UnboundedSender<OutboundPacket>,
    message_stream_id: u32,
    stream_id: &str,
    subscriber_id: Option<&str>,
) -> anyhow::Result<()> {
    let mut child = spawn_ffmpeg_vod(path, start_ms, duration_ms, &options)?;
    let mut stdout = child
        .stdout
        .take()
        .context("ffmpeg transcoder stdout is not piped")?;
    let result = read_flv_messages(
        &mut stdout,
        &control,
        &tx,
        message_stream_id,
        stream_id,
        subscriber_id,
        true,
    );
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn spawn_ffmpeg_vod(
    path: &Path,
    start_ms: u32,
    duration_ms: Option<u32>,
    options: &TranscodeOptions,
) -> anyhow::Result<Child> {
    let mut command = base_ffmpeg_command();
    command.stdin(Stdio::null());
    if start_ms > 0 {
        command.args(["-ss", &format!("{:.3}", start_ms as f64 / 1000.0)]);
    }
    command.arg("-i").arg(path);
    if let Some(duration_ms) = duration_ms {
        command.args(["-t", &format!("{:.3}", duration_ms as f64 / 1000.0)]);
    }
    append_output_args(&mut command, options, false);
    command
        .spawn()
        .with_context(|| format!("spawn ffmpeg transcoder for {}", path.display()))
}

fn base_ffmpeg_command() -> Command {
    let mut command = Command::new("ffmpeg");
    command
        .args(["-hide_banner", "-loglevel", "error"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

fn append_output_args(command: &mut Command, options: &TranscodeOptions, live: bool) {
    if options.receive_video {
        append_video_codec_args(
            command,
            options.video_codec.as_deref(),
            options.playback_rate,
        );
    } else {
        command.arg("-vn");
    }
    if options.receive_audio {
        append_audio_codec_args(
            command,
            options.audio_codec.as_deref(),
            options.playback_rate,
        );
    } else {
        command.arg("-an");
    }
    if live {
        command.args(["-fflags", "nobuffer"]);
    }
    command.args(["-f", "flv", "pipe:1"]);
}

fn append_video_codec_args(command: &mut Command, codec: Option<&str>, playback_rate: f64) {
    let codec = codec.and_then(normalize_codec_name);
    let changes_rate = (playback_rate - 1.0).abs() > f64::EPSILON;
    match codec.as_deref() {
        Some("HEVC/H.265") => {
            command.args([
                "-c:v",
                "libx265",
                "-preset",
                "veryfast",
                "-tune",
                "zerolatency",
            ]);
        }
        Some("AV1") => {
            command.args(["-c:v", "libaom-av1", "-cpu-used", "8"]);
        }
        Some("VP9") => {
            command.args(["-c:v", "libvpx-vp9", "-deadline", "realtime"]);
        }
        Some("AVC/H.264") => {
            command.args([
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-tune",
                "zerolatency",
            ]);
        }
        _ if changes_rate => {
            command.args([
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-tune",
                "zerolatency",
            ]);
        }
        _ => {
            command.args(["-c:v", "copy"]);
        }
    }
    if changes_rate {
        command.args(["-filter:v", &format!("setpts=PTS/{playback_rate}")]);
    }
}

fn append_audio_codec_args(command: &mut Command, codec: Option<&str>, playback_rate: f64) {
    let codec = codec.and_then(normalize_codec_name);
    let changes_rate = (playback_rate - 1.0).abs() > f64::EPSILON;
    match codec.as_deref() {
        Some("OPUS") => {
            command.args(["-c:a", "libopus"]);
        }
        Some("AAC") => {
            command.args(["-c:a", "aac"]);
        }
        Some("MP3") => {
            command.args(["-c:a", "libmp3lame"]);
        }
        _ if changes_rate => {
            command.args(["-c:a", "aac"]);
        }
        _ => {
            command.args(["-c:a", "copy"]);
        }
    }
    if changes_rate {
        command.args(["-filter:a", &atempo_filter(playback_rate)]);
    }
}

fn atempo_filter(rate: f64) -> String {
    let mut remaining = rate.clamp(0.25, 4.0);
    let mut filters = Vec::new();
    while remaining > 2.0 {
        filters.push("atempo=2.0".to_string());
        remaining /= 2.0;
    }
    while remaining < 0.5 {
        filters.push("atempo=0.5".to_string());
        remaining /= 0.5;
    }
    filters.push(format!("atempo={remaining:.3}"));
    filters.join(",")
}

fn read_flv_messages<R: Read>(
    reader: &mut R,
    control: &Arc<RwLock<SubscriberControl>>,
    tx: &mpsc::UnboundedSender<OutboundPacket>,
    message_stream_id: u32,
    stream_id: &str,
    subscriber_id: Option<&str>,
    pace: bool,
) -> anyhow::Result<()> {
    let mut header = [0u8; 13];
    reader.read_exact(&mut header).context("read FLV header")?;
    if &header[0..3] != b"FLV" {
        return Err(anyhow!("ffmpeg transcoder did not output FLV"));
    }
    let started_at = Instant::now();
    loop {
        let Some(message) = read_flv_tag(reader)? else {
            break;
        };
        wait_until_resumed(control);
        if pace {
            pace_transcoded_message(message.timestamp, started_at);
        }
        send_counted_media_message(tx, message, message_stream_id, stream_id, subscriber_id)?;
    }
    Ok(())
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

fn wait_until_resumed(control: &Arc<RwLock<SubscriberControl>>) {
    while control.read().paused {
        thread::sleep(Duration::from_millis(10));
    }
}

fn pace_transcoded_message(timestamp_ms: u32, started_at: Instant) {
    let target = Duration::from_millis(timestamp_ms as u64);
    let elapsed = started_at.elapsed();
    if target > elapsed {
        thread::sleep(target - elapsed);
    }
}

#[cfg(test)]
mod tests {
    use super::vod_request_needs_transcode;

    #[test]
    fn detects_vod_transcode_when_request_is_not_passthrough_codec() {
        assert!(!vod_request_needs_transcode(Some("AVC/H.264"), Some("AAC")));
        assert!(vod_request_needs_transcode(Some("HEVC/H.265"), None));
        assert!(vod_request_needs_transcode(None, Some("OPUS")));
    }
}
