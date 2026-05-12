use std::collections::VecDeque;

#[derive(Debug, Clone)]
pub struct HlsSegment {
    pub sequence: u64,
    pub duration_ms: u64,
    pub bytes: Vec<u8>,
}

pub fn live_playlist(
    segments: &VecDeque<HlsSegment>,
    target_duration_ms: u64,
    segment_uri: impl Fn(u64) -> String,
) -> String {
    let media_sequence = segments
        .front()
        .map(|segment| segment.sequence)
        .unwrap_or(0);
    let max_duration_ms = segments
        .iter()
        .map(|segment| segment.duration_ms)
        .max()
        .unwrap_or(target_duration_ms);
    let target_duration = max_duration_ms.max(target_duration_ms).saturating_add(999) / 1000;
    let mut out = String::new();
    out.push_str("#EXTM3U\n");
    out.push_str("#EXT-X-VERSION:3\n");
    out.push_str(&format!(
        "#EXT-X-TARGETDURATION:{}\n",
        target_duration.max(1)
    ));
    out.push_str(&format!("#EXT-X-MEDIA-SEQUENCE:{media_sequence}\n"));
    out.push_str("#EXT-X-INDEPENDENT-SEGMENTS\n");
    for segment in segments {
        out.push_str(&format!(
            "#EXTINF:{:.3},\n",
            segment.duration_ms.max(1) as f64 / 1000.0
        ));
        out.push_str(&segment_uri(segment.sequence));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{live_playlist, HlsSegment};
    use std::collections::VecDeque;

    #[test]
    fn live_playlist_uses_first_sequence_and_segment_uris() {
        let segments = VecDeque::from([
            HlsSegment {
                sequence: 10,
                duration_ms: 1000,
                bytes: vec![1],
            },
            HlsSegment {
                sequence: 11,
                duration_ms: 1200,
                bytes: vec![2],
            },
        ]);

        let playlist = live_playlist(&segments, 1000, |sequence| format!("{sequence:06}.ts"));

        assert!(playlist.contains("#EXT-X-MEDIA-SEQUENCE:10"));
        assert!(playlist.contains("#EXT-X-TARGETDURATION:2"));
        assert!(playlist.contains("000010.ts"));
        assert!(playlist.contains("000011.ts"));
    }
}
