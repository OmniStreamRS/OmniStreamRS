use crate::media::transcode::TranscodeRequest;
use crate::protocols::utils::play_query;

/// Parsed options from `play`/`play2`.
#[derive(Debug, Clone)]
pub struct PlayRequest {
    pub start: Option<f64>,
    pub duration: Option<f64>,
    pub reset: bool,
    pub transition: bool,
    pub playback_rate: f64,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub transcode: TranscodeRequest,
}

impl PlayRequest {
    pub const NORMAL_PLAYBACK_RATE: f64 = play_query::NORMAL_PLAYBACK_RATE;
    pub const MIN_PLAYBACK_RATE: f64 = play_query::MIN_PLAYBACK_RATE;
    pub const MAX_PLAYBACK_RATE: f64 = play_query::MAX_PLAYBACK_RATE;

    pub fn normalize_playback_rate(value: f64) -> f64 {
        if value.is_finite() && value > 0.0 {
            value.clamp(Self::MIN_PLAYBACK_RATE, Self::MAX_PLAYBACK_RATE)
        } else {
            Self::NORMAL_PLAYBACK_RATE
        }
    }

    pub fn playback_rate_from_query(query: Option<&str>) -> f64 {
        play_query::playback_rate_from_query(query)
    }

    pub fn video_codec_from_query(query: Option<&str>) -> Option<String> {
        play_query::video_codec_from_query(query)
    }

    pub fn audio_codec_from_query(query: Option<&str>) -> Option<String> {
        play_query::audio_codec_from_query(query)
    }

    pub fn transcode_from_query(query: Option<&str>) -> TranscodeRequest {
        TranscodeRequest::from_query(query)
    }
}

#[cfg(test)]
mod tests {
    use super::PlayRequest;

    #[test]
    fn playback_rate_from_query_accepts_supported_keys() {
        assert_eq!(PlayRequest::playback_rate_from_query(Some("speed=2")), 2.0);
        assert_eq!(
            PlayRequest::playback_rate_from_query(Some("token=abc&rate=1.5")),
            1.5
        );
        assert_eq!(
            PlayRequest::playback_rate_from_query(Some("playback_rate=8")),
            PlayRequest::MAX_PLAYBACK_RATE
        );
        assert_eq!(
            PlayRequest::playback_rate_from_query(Some("speed=0")),
            PlayRequest::NORMAL_PLAYBACK_RATE
        );
    }

    #[test]
    fn codec_from_query_accepts_aliases() {
        assert_eq!(
            PlayRequest::video_codec_from_query(Some("vcodec=h265")),
            Some("HEVC/H.265".to_string())
        );
        assert_eq!(
            PlayRequest::video_codec_from_query(Some("video_codec=avc1")),
            Some("AVC/H.264".to_string())
        );
        assert_eq!(
            PlayRequest::audio_codec_from_query(Some("token=abc&acodec=opus")),
            Some("OPUS".to_string())
        );
        assert_eq!(
            PlayRequest::audio_codec_from_query(Some("audioCodec=mp4a")),
            Some("AAC".to_string())
        );
    }

    #[test]
    fn transcode_from_query_accepts_profile_and_dimensions() {
        let request = PlayRequest::transcode_from_query(Some("profile=720p&vbitrate=1800&fps=25"));
        assert_eq!(request.video_codec.as_deref(), Some("AVC/H.264"));
        assert_eq!(request.audio_codec.as_deref(), Some("AAC"));
        assert_eq!(request.width, Some(1280));
        assert_eq!(request.height, Some(720));
        assert_eq!(request.video_bitrate.as_deref(), Some("1800k"));
        assert_eq!(request.fps, Some(25));
    }
}
