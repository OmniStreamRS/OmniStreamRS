use std::collections::HashMap;

use crate::media::EncodedFrame;

#[derive(Debug, Default)]
pub(super) struct RtpMediaClock {
    tracks: HashMap<u8, RtpTrackClock>,
}

#[derive(Debug, Default)]
struct RtpTrackClock {
    origin_ms: Option<u32>,
    last_dts_ms: Option<u32>,
}

impl RtpMediaClock {
    pub(super) fn normalize(&mut self, mut frame: EncodedFrame) -> EncodedFrame {
        let track = self.tracks.entry(frame.track_id).or_default();
        let origin = *track
            .origin_ms
            .get_or_insert_with(|| frame.dts_ms.min(frame.pts_ms));
        let mut dts_ms = relative_media_ms(frame.dts_ms, origin);
        let mut pts_ms = relative_media_ms(frame.pts_ms, origin);

        if let Some(last_dts_ms) = track.last_dts_ms {
            if dts_ms <= last_dts_ms {
                dts_ms = last_dts_ms.saturating_add(1);
            }
        }
        if pts_ms < dts_ms {
            pts_ms = dts_ms;
        }

        track.last_dts_ms = Some(dts_ms);
        frame.dts_ms = dts_ms;
        frame.pts_ms = pts_ms;
        frame
    }
}

fn relative_media_ms(timestamp_ms: u32, origin_ms: u32) -> u32 {
    let delta = timestamp_ms.wrapping_sub(origin_ms);
    if delta >= 0x8000_0000 {
        0
    } else {
        delta
    }
}

#[cfg(test)]
mod tests {
    use super::{relative_media_ms, RtpMediaClock};
    use crate::media::{EncodedFrame, AUDIO_TRACK_ID, VIDEO_TRACK_ID};

    #[test]
    fn normalizes_rtsp_ingest_timestamps_per_track() {
        let mut clock = RtpMediaClock::default();
        let video = clock.normalize(EncodedFrame {
            track_id: VIDEO_TRACK_ID,
            dts_ms: 44_665_032,
            pts_ms: 44_665_032,
            keyframe: true,
            payload: vec![1],
        });
        let audio = clock.normalize(EncodedFrame {
            track_id: AUDIO_TRACK_ID,
            dts_ms: 78_664_470,
            pts_ms: 78_664_470,
            keyframe: false,
            payload: vec![2],
        });

        assert_eq!(video.dts_ms, 0);
        assert_eq!(video.pts_ms, 0);
        assert_eq!(audio.dts_ms, 0);
        assert_eq!(audio.pts_ms, 0);
    }

    #[test]
    fn keeps_normalized_dts_monotonic() {
        let mut clock = RtpMediaClock::default();
        let _ = clock.normalize(EncodedFrame {
            track_id: VIDEO_TRACK_ID,
            dts_ms: 1000,
            pts_ms: 1000,
            keyframe: true,
            payload: vec![],
        });
        let frame = clock.normalize(EncodedFrame {
            track_id: VIDEO_TRACK_ID,
            dts_ms: 960,
            pts_ms: 960,
            keyframe: false,
            payload: vec![],
        });

        assert_eq!(frame.dts_ms, 1);
        assert_eq!(frame.pts_ms, 1);
    }

    #[test]
    fn relative_media_time_distinguishes_wraparound_from_old_timestamps() {
        assert_eq!(relative_media_ms(1_080, 1_000), 80);
        assert_eq!(relative_media_ms(960, 1_000), 0);
        assert_eq!(relative_media_ms(10, u32::MAX - 9), 20);
    }
}
