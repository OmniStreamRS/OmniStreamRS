use crate::media::transcode::TranscodeRequest;
use crate::protocols::utils::play_query;

pub(super) fn stream_id_from_uri(uri: &str) -> Option<String> {
    let path = if uri.starts_with("rtsp://") {
        url::Url::parse(uri)
            .ok()?
            .path()
            .trim_start_matches('/')
            .to_string()
    } else {
        uri.trim_start_matches('/')
            .split_once('?')
            .map(|(path, _)| path)
            .unwrap_or_else(|| uri.trim_start_matches('/'))
            .to_string()
    };
    let path = strip_track_suffix(&path);
    crate::protocols::utils::resolve_url::resolve_stream_id("live", path)
}

pub(super) fn track_id_from_uri(uri: &str) -> Option<u8> {
    let path = if uri.starts_with("rtsp://") {
        url::Url::parse(uri).ok()?.path().to_string()
    } else {
        uri.split_once('?')
            .map(|(path, _)| path)
            .unwrap_or(uri)
            .to_string()
    };
    let (_, tail) = path.rsplit_once('/')?;
    tail.strip_prefix("trackID=")?.parse().ok()
}

pub(super) fn setup_uri_tail(uri: &str) -> Option<String> {
    let path = uri
        .strip_prefix("rtsp://")
        .and_then(|_| url::Url::parse(uri).ok())
        .map(|parsed| parsed.path().trim_start_matches('/').to_string())
        .unwrap_or_else(|| {
            uri.trim_start_matches('/')
                .split_once('?')
                .map(|(path, _)| path)
                .unwrap_or_else(|| uri.trim_start_matches('/'))
                .to_string()
        });
    path.rsplit('/').next().map(str::to_string)
}

pub(super) fn aggregate_content_base(uri: &str) -> String {
    let base = if uri.starts_with("rtsp://") {
        if let Ok(mut parsed) = url::Url::parse(uri) {
            let path = strip_track_suffix(parsed.path().trim_start_matches('/')).to_string();
            parsed.set_path(&path);
            parsed.set_query(None);
            parsed.to_string()
        } else {
            uri.to_string()
        }
    } else {
        let path = uri
            .trim_start_matches('/')
            .split_once('?')
            .map(|(path, _)| path)
            .unwrap_or_else(|| uri.trim_start_matches('/'));
        strip_track_suffix(path).to_string()
    };
    if base.ends_with('/') {
        base
    } else {
        format!("{base}/")
    }
}

pub(super) fn transcode_request_from_uri(uri: &str) -> Option<TranscodeRequest> {
    let query = play_query::query_from_uri(uri)?;
    let request = TranscodeRequest::from_query(Some(&query));
    (!request.is_empty()).then_some(request)
}

fn strip_track_suffix(path: &str) -> &str {
    if let Some((base, tail)) = path.rsplit_once('/') {
        if tail.starts_with("trackID=") {
            return base;
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::{stream_id_from_uri, track_id_from_uri, transcode_request_from_uri};

    #[test]
    fn parses_stream_and_track_from_rtsp_uri() {
        let uri = "rtsp://127.0.0.1:8554/live/camera/trackID=0";
        assert_eq!(stream_id_from_uri(uri).as_deref(), Some("live/camera"));
        assert_eq!(track_id_from_uri(uri), Some(0));
    }

    #[test]
    fn parses_requested_codecs_from_query() {
        let request = transcode_request_from_uri(
            "rtsp://127.0.0.1/live/test?transport=tcp&vcodec=h264&acodec=aac",
        )
        .expect("codec query");
        assert_eq!(request.video_codec.as_deref(), Some("AVC/H.264"));
        assert_eq!(request.audio_codec.as_deref(), Some("AAC"));
    }

    #[test]
    fn parses_transcode_profile_from_query() {
        let request =
            transcode_request_from_uri("rtsp://127.0.0.1/live/test?profile=ll720p&abitrate=96k")
                .expect("transcode query");
        assert_eq!(request.video_codec.as_deref(), Some("AVC/H.264"));
        assert_eq!(request.audio_codec.as_deref(), Some("AAC"));
        assert_eq!(request.profile.as_deref(), Some("low-latency-720p"));
        assert_eq!(request.width, Some(1280));
        assert_eq!(request.height, Some(720));
        assert_eq!(request.audio_bitrate.as_deref(), Some("96k"));
    }
}
