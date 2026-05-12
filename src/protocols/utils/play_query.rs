use crate::media::MediaCodec;

pub const NORMAL_PLAYBACK_RATE: f64 = 1.0;
pub const MIN_PLAYBACK_RATE: f64 = 0.25;
pub const MAX_PLAYBACK_RATE: f64 = 4.0;

pub fn normalize_playback_rate(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value.clamp(MIN_PLAYBACK_RATE, MAX_PLAYBACK_RATE)
    } else {
        NORMAL_PLAYBACK_RATE
    }
}

pub fn playback_rate_from_query(query: Option<&str>) -> f64 {
    let Some(query) = query else {
        return NORMAL_PLAYBACK_RATE;
    };

    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if matches!(key, "speed" | "rate" | "playbackRate" | "playback_rate") {
            if let Ok(rate) = decode_query_value(value).parse::<f64>() {
                return normalize_playback_rate(rate);
            }
        }
    }

    NORMAL_PLAYBACK_RATE
}

pub fn video_codec_from_query(query: Option<&str>) -> Option<String> {
    codec_from_query(
        query,
        &["vcodec", "video_codec", "videoCodec", "video-codec"],
    )
}

pub fn audio_codec_from_query(query: Option<&str>) -> Option<String> {
    codec_from_query(
        query,
        &["acodec", "audio_codec", "audioCodec", "audio-codec"],
    )
}

pub fn query_from_uri(uri: &str) -> Option<String> {
    if uri.contains("://") {
        url::Url::parse(uri).ok()?.query().map(str::to_string)
    } else {
        uri.split_once('?').map(|(_, query)| query.to_string())
    }
}

pub fn normalize_codec_name(value: &str) -> Option<String> {
    let compact = value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect::<String>();

    let canonical = match compact.as_str() {
        "h264" | "x264" | "avc" | "avc1" | "avch264" => "AVC/H.264",
        "h265" | "x265" | "hevc" | "hev1" | "hvc1" | "hevch265" => "HEVC/H.265",
        "av1" | "av01" => "AV1",
        "vp9" | "vp09" => "VP9",
        "aac" | "mp4a" => "AAC",
        "opus" => "OPUS",
        "mp3" => "MP3",
        "sorensonh263" | "h263" => "Sorenson H.263",
        "screenvideo" => "ScreenVideo",
        "vp6" => "VP6",
        "pcm" | "linearpcm" => "Linear PCM",
        "adpcm" => "ADPCM",
        _ => return None,
    };
    Some(canonical.to_string())
}

pub fn codec_matches(codec: MediaCodec, requested: &str) -> bool {
    let Some(requested) = normalize_codec_name(requested) else {
        return false;
    };
    codec_names(codec).contains(&requested.as_str())
}

fn codec_from_query(query: Option<&str>, keys: &[&str]) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if keys.contains(&key) {
            if let Some(codec) = normalize_codec_name(&decode_query_value(value)) {
                return Some(codec);
            }
        }
    }
    None
}

fn decode_query_value(value: &str) -> String {
    let mut decoded = String::with_capacity(value.len());
    let mut bytes = value.as_bytes().iter().copied();
    while let Some(byte) = bytes.next() {
        match byte {
            b'+' => decoded.push(' '),
            b'%' => {
                let high = bytes.next();
                let low = bytes.next();
                if let (Some(high), Some(low)) = (high, low) {
                    let hex = [high, low];
                    if let Ok(hex) = std::str::from_utf8(&hex) {
                        if let Ok(value) = u8::from_str_radix(hex, 16) {
                            decoded.push(value as char);
                            continue;
                        }
                    }
                }
                decoded.push('%');
                if let Some(high) = high {
                    decoded.push(high as char);
                }
                if let Some(low) = low {
                    decoded.push(low as char);
                }
            }
            _ => decoded.push(byte as char),
        }
    }
    decoded
}

fn codec_names(codec: MediaCodec) -> &'static [&'static str] {
    match codec {
        MediaCodec::SorensonH263 => &["Sorenson H.263"],
        MediaCodec::ScreenVideo | MediaCodec::ScreenVideoV2 => &["ScreenVideo"],
        MediaCodec::VP6 | MediaCodec::VP6Alpha => &["VP6"],
        MediaCodec::Avc | MediaCodec::H264 => &["AVC/H.264"],
        MediaCodec::Hevc => &["HEVC/H.265"],
        MediaCodec::Av1 => &["AV1"],
        MediaCodec::Vp9 => &["VP9"],
        MediaCodec::LinearPcm => &["Linear PCM"],
        MediaCodec::Adpcm => &["ADPCM"],
        MediaCodec::Mp3 => &["MP3"],
        MediaCodec::Aac => &["AAC"],
        MediaCodec::Opus => &["OPUS"],
    }
}

#[cfg(test)]
mod tests {
    use super::{
        audio_codec_from_query, playback_rate_from_query, query_from_uri, video_codec_from_query,
        MAX_PLAYBACK_RATE, NORMAL_PLAYBACK_RATE,
    };

    #[test]
    fn playback_rate_from_query_accepts_supported_keys() {
        assert_eq!(playback_rate_from_query(Some("speed=2")), 2.0);
        assert_eq!(playback_rate_from_query(Some("token=abc&rate=1.5")), 1.5);
        assert_eq!(
            playback_rate_from_query(Some("playback_rate=8")),
            MAX_PLAYBACK_RATE
        );
        assert_eq!(
            playback_rate_from_query(Some("speed=0")),
            NORMAL_PLAYBACK_RATE
        );
    }

    #[test]
    fn codec_from_query_accepts_aliases() {
        assert_eq!(
            video_codec_from_query(Some("vcodec=h265")),
            Some("HEVC/H.265".to_string())
        );
        assert_eq!(
            video_codec_from_query(Some("video_codec=avc1")),
            Some("AVC/H.264".to_string())
        );
        assert_eq!(
            audio_codec_from_query(Some("token=abc&acodec=opus")),
            Some("OPUS".to_string())
        );
        assert_eq!(
            audio_codec_from_query(Some("audioCodec=mp4a")),
            Some("AAC".to_string())
        );
        assert_eq!(
            video_codec_from_query(Some("video-codec=H%2E264")),
            Some("AVC/H.264".to_string())
        );
        assert_eq!(
            audio_codec_from_query(Some("audio-codec=OPUS")),
            Some("OPUS".to_string())
        );
    }

    #[test]
    fn extracts_query_from_absolute_and_relative_uri() {
        assert_eq!(
            query_from_uri("rtsp://127.0.0.1/live/test?transport=tcp&vcodec=h264").as_deref(),
            Some("transport=tcp&vcodec=h264")
        );
        assert_eq!(
            query_from_uri("/live/test?acodec=aac").as_deref(),
            Some("acodec=aac")
        );
    }
}
