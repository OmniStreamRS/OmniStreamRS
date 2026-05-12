use crate::media::hub::MediaCodec;
use crate::protocols::utils::play_query;

#[derive(Debug, Clone)]
pub struct SubscriberControl {
    pub receive_audio: bool,
    pub receive_video: bool,
    pub paused: bool,
    pub buffer_length_ms: u32,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
}

impl Default for SubscriberControl {
    fn default() -> Self {
        Self {
            receive_audio: true,
            receive_video: true,
            paused: false,
            buffer_length_ms: 0,
            video_codec: None,
            audio_codec: None,
        }
    }
}

impl SubscriberControl {
    pub fn set_codecs(&mut self, video_codec: Option<String>, audio_codec: Option<String>) {
        self.video_codec = video_codec;
        self.audio_codec = audio_codec;
    }
}

pub fn normalize_codec_name(value: &str) -> Option<String> {
    play_query::normalize_codec_name(value)
}

pub fn codec_matches(codec: MediaCodec, requested: &str) -> bool {
    play_query::codec_matches(codec, requested)
}
