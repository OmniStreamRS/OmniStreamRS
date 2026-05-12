use anyhow::{anyhow, bail};

use crate::media::codecs::parse_aac_audio_specific_config;
use crate::media::{
    EncodedFrame, MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, AUDIO_TRACK_ID,
    VIDEO_TRACK_ID,
};

const MOVIE_TIMESCALE: u32 = 1_000;
const DEFAULT_VIDEO_FRAME_DURATION_MS: u32 = 40;

#[derive(Debug, Clone)]
pub struct Fmp4Muxer {
    sequence_number: u32,
    video_track_id: Option<u32>,
    audio_track_id: Option<u32>,
    video_default_duration: u32,
    audio_default_duration: u32,
}

impl Fmp4Muxer {
    pub fn new(descriptor: &StreamDescriptor) -> anyhow::Result<Self> {
        validate_descriptor(descriptor)?;
        let video_default_duration = descriptor
            .video()
            .and_then(|track| track.fps)
            .filter(|fps| *fps > 0)
            .map(|fps| (MOVIE_TIMESCALE / fps).max(1))
            .unwrap_or(DEFAULT_VIDEO_FRAME_DURATION_MS);
        let audio_default_duration = descriptor
            .audio()
            .and_then(audio_sample_duration_ms)
            .unwrap_or(21);
        Ok(Self {
            sequence_number: 1,
            video_track_id: descriptor.video().map(|_| u32::from(VIDEO_TRACK_ID) + 1),
            audio_track_id: descriptor.audio().map(|_| u32::from(AUDIO_TRACK_ID) + 1),
            video_default_duration,
            audio_default_duration,
        })
    }

    pub fn init_segment(&self, descriptor: &StreamDescriptor) -> anyhow::Result<Vec<u8>> {
        validate_descriptor(descriptor)?;
        let mut out = Vec::new();
        out.extend(ftyp());
        out.extend(moov(
            descriptor,
            self.video_default_duration,
            self.audio_default_duration,
        )?);
        Ok(out)
    }

    pub fn write_frame(
        &mut self,
        descriptor: &StreamDescriptor,
        frame: &EncodedFrame,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        let Some(track) = descriptor.track(frame.track_id) else {
            return Ok(None);
        };
        let Some(track_id) = self.mp4_track_id(track.kind) else {
            return Ok(None);
        };
        if !track_is_fmp4_compatible(track) {
            return Ok(None);
        }

        let duration = match track.kind {
            TrackKind::Video => self.video_default_duration,
            TrackKind::Audio => self.audio_default_duration,
        };
        let dts = u64::from(frame.dts_ms);
        let cto = i64::from(frame.pts_ms) - i64::from(frame.dts_ms);
        let flags = sample_flags(track.kind, frame.keyframe);
        let sequence = self.sequence_number;
        self.sequence_number = self.sequence_number.wrapping_add(1).max(1);

        let mut sample = FragmentSample {
            sequence_number: sequence,
            track_id,
            base_media_decode_time: dts,
            sample_duration: duration,
            sample_size: frame.payload.len() as u32,
            sample_flags: flags,
            composition_time_offset: cto as i32,
            data_offset: 0,
        };
        let first_moof = moof(&sample);
        let data_offset = first_moof.len() as i32 + 8;
        sample.data_offset = data_offset;
        let moof = moof(&sample);

        let mut out = Vec::with_capacity(moof.len() + 8 + frame.payload.len());
        out.extend(moof);
        out.extend(boxed("mdat", frame.payload.clone()));
        Ok(Some(out))
    }

    fn mp4_track_id(&self, kind: TrackKind) -> Option<u32> {
        match kind {
            TrackKind::Video => self.video_track_id,
            TrackKind::Audio => self.audio_track_id,
        }
    }
}

fn validate_descriptor(descriptor: &StreamDescriptor) -> anyhow::Result<()> {
    let Some(video) = descriptor.video() else {
        bail!("fMP4 currently requires a video track");
    };
    if !matches!(video.codec, MediaCodec::Avc | MediaCodec::H264) {
        bail!("fMP4 currently supports H.264 video only");
    }
    if video.decoder_config.is_empty() {
        bail!("fMP4 H.264 output requires AVC decoder config");
    }
    if let Some(audio) = descriptor.audio() {
        if audio.codec != MediaCodec::Aac {
            bail!("fMP4 currently supports AAC audio only");
        }
        if audio.decoder_config.is_empty() {
            bail!("fMP4 AAC output requires AudioSpecificConfig");
        }
    }
    Ok(())
}

fn track_is_fmp4_compatible(track: &TrackDescriptor) -> bool {
    matches!(
        (track.kind, track.codec),
        (TrackKind::Video, MediaCodec::Avc | MediaCodec::H264)
            | (TrackKind::Audio, MediaCodec::Aac)
    )
}

fn audio_sample_duration_ms(track: &TrackDescriptor) -> Option<u32> {
    let sample_rate = parse_aac_audio_specific_config(&track.decoder_config)
        .map(|(sample_rate, _)| sample_rate)
        .or_else(|| (track.clock_rate > 0).then_some(track.clock_rate))?;
    Some(((1024_u64 * u64::from(MOVIE_TIMESCALE)) / u64::from(sample_rate)).max(1) as u32)
}

fn sample_flags(kind: TrackKind, keyframe: bool) -> u32 {
    match kind {
        TrackKind::Audio => 0,
        TrackKind::Video if keyframe => 0x0200_0000,
        TrackKind::Video => 0x0101_0000,
    }
}

fn ftyp() -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend(b"iso6");
    be_u32(&mut payload, 1);
    payload.extend(b"iso6");
    payload.extend(b"iso5");
    payload.extend(b"mp41");
    payload.extend(b"avc1");
    boxed("ftyp", payload)
}

fn moov(
    descriptor: &StreamDescriptor,
    video_default_duration: u32,
    audio_default_duration: u32,
) -> anyhow::Result<Vec<u8>> {
    let mut payload = Vec::new();
    payload.extend(mvhd());
    if let Some(video) = descriptor.video() {
        payload.extend(trak(
            u32::from(VIDEO_TRACK_ID) + 1,
            video,
            video_default_duration,
        )?);
    }
    if let Some(audio) = descriptor.audio() {
        payload.extend(trak(
            u32::from(AUDIO_TRACK_ID) + 1,
            audio,
            audio_default_duration,
        )?);
    }
    payload.extend(mvex(
        descriptor,
        video_default_duration,
        audio_default_duration,
    ));
    Ok(boxed("moov", payload))
}

fn mvhd() -> Vec<u8> {
    let mut payload = full_box(0, 0);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, MOVIE_TIMESCALE);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0x0001_0000);
    be_u16(&mut payload, 0x0100);
    be_u16(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    matrix(&mut payload);
    for _ in 0..6 {
        be_u32(&mut payload, 0);
    }
    be_u32(&mut payload, 3);
    boxed("mvhd", payload)
}

fn trak(track_id: u32, track: &TrackDescriptor, _default_duration: u32) -> anyhow::Result<Vec<u8>> {
    let mut payload = Vec::new();
    payload.extend(tkhd(track_id, track));
    payload.extend(mdia(track)?);
    Ok(boxed("trak", payload))
}

fn tkhd(track_id: u32, track: &TrackDescriptor) -> Vec<u8> {
    let mut payload = full_box(0, 0x000007);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, track_id);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u16(&mut payload, 0);
    be_u16(&mut payload, 0);
    be_u16(
        &mut payload,
        if track.kind == TrackKind::Audio {
            0x0100
        } else {
            0
        },
    );
    be_u16(&mut payload, 0);
    matrix(&mut payload);
    be_u32(&mut payload, track.width.unwrap_or(0) << 16);
    be_u32(&mut payload, track.height.unwrap_or(0) << 16);
    boxed("tkhd", payload)
}

fn mdia(track: &TrackDescriptor) -> anyhow::Result<Vec<u8>> {
    let mut payload = Vec::new();
    payload.extend(mdhd());
    payload.extend(hdlr(track.kind));
    payload.extend(minf(track)?);
    Ok(boxed("mdia", payload))
}

fn mdhd() -> Vec<u8> {
    let mut payload = full_box(0, 0);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, MOVIE_TIMESCALE);
    be_u32(&mut payload, 0);
    be_u16(&mut payload, 0x55c4);
    be_u16(&mut payload, 0);
    boxed("mdhd", payload)
}

fn hdlr(kind: TrackKind) -> Vec<u8> {
    let mut payload = full_box(0, 0);
    be_u32(&mut payload, 0);
    payload.extend(match kind {
        TrackKind::Video => b"vide",
        TrackKind::Audio => b"soun",
    });
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    payload.extend(match kind {
        TrackKind::Video => b"VideoHandler\0",
        TrackKind::Audio => b"SoundHandler\0",
    });
    boxed("hdlr", payload)
}

fn minf(track: &TrackDescriptor) -> anyhow::Result<Vec<u8>> {
    let mut payload = Vec::new();
    payload.extend(match track.kind {
        TrackKind::Video => vmhd(),
        TrackKind::Audio => smhd(),
    });
    payload.extend(dinf());
    payload.extend(stbl(track)?);
    Ok(boxed("minf", payload))
}

fn vmhd() -> Vec<u8> {
    let mut payload = full_box(0, 1);
    be_u16(&mut payload, 0);
    be_u16(&mut payload, 0);
    be_u16(&mut payload, 0);
    be_u16(&mut payload, 0);
    boxed("vmhd", payload)
}

fn smhd() -> Vec<u8> {
    let mut payload = full_box(0, 0);
    be_u16(&mut payload, 0);
    be_u16(&mut payload, 0);
    boxed("smhd", payload)
}

fn dinf() -> Vec<u8> {
    let mut dref_payload = full_box(0, 0);
    be_u32(&mut dref_payload, 1);
    dref_payload.extend(boxed("url ", full_box(0, 1)));
    boxed("dinf", boxed("dref", dref_payload))
}

fn stbl(track: &TrackDescriptor) -> anyhow::Result<Vec<u8>> {
    let mut payload = Vec::new();
    payload.extend(stsd(track)?);
    payload.extend(boxed("stts", empty_table()));
    payload.extend(boxed("stsc", empty_table()));
    payload.extend(boxed("stsz", {
        let mut v = full_box(0, 0);
        be_u32(&mut v, 0);
        be_u32(&mut v, 0);
        v
    }));
    payload.extend(boxed("stco", empty_table()));
    payload.extend(boxed("stss", empty_table()));
    Ok(boxed("stbl", payload))
}

fn stsd(track: &TrackDescriptor) -> anyhow::Result<Vec<u8>> {
    let mut payload = full_box(0, 0);
    be_u32(&mut payload, 1);
    payload.extend(match track.kind {
        TrackKind::Video => avc1(track)?,
        TrackKind::Audio => mp4a(track)?,
    });
    Ok(boxed("stsd", payload))
}

fn avc1(track: &TrackDescriptor) -> anyhow::Result<Vec<u8>> {
    let mut payload = sample_entry_header();
    be_u16(&mut payload, 0);
    be_u16(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u16(&mut payload, track.width.unwrap_or(0) as u16);
    be_u16(&mut payload, track.height.unwrap_or(0) as u16);
    be_u32(&mut payload, 0x0048_0000);
    be_u32(&mut payload, 0x0048_0000);
    be_u32(&mut payload, 0);
    be_u16(&mut payload, 1);
    payload.extend([0u8; 32]);
    be_u16(&mut payload, 0x0018);
    be_u16(&mut payload, 0xffff);
    payload.extend(boxed("avcC", track.decoder_config.clone()));
    Ok(boxed("avc1", payload))
}

fn mp4a(track: &TrackDescriptor) -> anyhow::Result<Vec<u8>> {
    let sample_rate = parse_aac_audio_specific_config(&track.decoder_config)
        .map(|(sample_rate, _)| sample_rate)
        .or_else(|| (track.clock_rate > 0).then_some(track.clock_rate))
        .ok_or_else(|| anyhow!("AAC sample rate missing"))?;
    let channels = track.channels.unwrap_or_else(|| {
        parse_aac_audio_specific_config(&track.decoder_config)
            .map(|(_, channels)| channels)
            .unwrap_or(2)
    });

    let mut payload = sample_entry_header();
    be_u32(&mut payload, 0);
    be_u32(&mut payload, 0);
    be_u16(&mut payload, channels);
    be_u16(&mut payload, 16);
    be_u16(&mut payload, 0);
    be_u16(&mut payload, 0);
    be_u32(&mut payload, sample_rate << 16);
    payload.extend(esds(track));
    Ok(boxed("mp4a", payload))
}

fn esds(track: &TrackDescriptor) -> Vec<u8> {
    let bitrate = track.bitrate.unwrap_or(0);
    let mut decoder_specific = vec![0x05];
    descriptor_len(&mut decoder_specific, track.decoder_config.len());
    decoder_specific.extend(&track.decoder_config);

    let mut decoder_config = vec![0x04];
    let decoder_config_len = 13 + decoder_specific.len();
    descriptor_len(&mut decoder_config, decoder_config_len);
    decoder_config.push(0x40);
    decoder_config.push(0x15);
    decoder_config.extend([0, 0, 0]);
    be_u32(&mut decoder_config, bitrate);
    be_u32(&mut decoder_config, bitrate);
    decoder_config.extend(decoder_specific);

    let sl_config = [0x06, 0x01, 0x02];
    let mut es = vec![0x03];
    descriptor_len(&mut es, 3 + decoder_config.len() + sl_config.len());
    be_u16(&mut es, 1);
    es.push(0);
    es.extend(decoder_config);
    es.extend(sl_config);

    let mut payload = full_box(0, 0);
    payload.extend(es);
    boxed("esds", payload)
}

fn mvex(
    descriptor: &StreamDescriptor,
    video_default_duration: u32,
    audio_default_duration: u32,
) -> Vec<u8> {
    let mut payload = Vec::new();
    if descriptor.video().is_some() {
        payload.extend(trex(
            u32::from(VIDEO_TRACK_ID) + 1,
            video_default_duration,
            TrackKind::Video,
        ));
    }
    if descriptor.audio().is_some() {
        payload.extend(trex(
            u32::from(AUDIO_TRACK_ID) + 1,
            audio_default_duration,
            TrackKind::Audio,
        ));
    }
    boxed("mvex", payload)
}

fn trex(track_id: u32, default_duration: u32, kind: TrackKind) -> Vec<u8> {
    let mut payload = full_box(0, 0);
    be_u32(&mut payload, track_id);
    be_u32(&mut payload, 1);
    be_u32(&mut payload, default_duration);
    be_u32(&mut payload, 0);
    be_u32(&mut payload, sample_flags(kind, true));
    boxed("trex", payload)
}

struct FragmentSample {
    sequence_number: u32,
    track_id: u32,
    base_media_decode_time: u64,
    sample_duration: u32,
    sample_size: u32,
    sample_flags: u32,
    composition_time_offset: i32,
    data_offset: i32,
}

fn moof(sample: &FragmentSample) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend(mfhd(sample.sequence_number));
    payload.extend(traf(
        sample.track_id,
        sample.base_media_decode_time,
        sample.sample_duration,
        sample.sample_size,
        sample.sample_flags,
        sample.composition_time_offset,
        sample.data_offset,
    ));
    boxed("moof", payload)
}

fn mfhd(sequence_number: u32) -> Vec<u8> {
    let mut payload = full_box(0, 0);
    be_u32(&mut payload, sequence_number);
    boxed("mfhd", payload)
}

fn traf(
    track_id: u32,
    base_media_decode_time: u64,
    sample_duration: u32,
    sample_size: u32,
    sample_flags: u32,
    composition_time_offset: i32,
    data_offset: i32,
) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend(tfhd(track_id));
    payload.extend(tfdt(base_media_decode_time));
    payload.extend(trun(
        sample_duration,
        sample_size,
        sample_flags,
        composition_time_offset,
        data_offset,
    ));
    boxed("traf", payload)
}

fn tfhd(track_id: u32) -> Vec<u8> {
    let mut payload = full_box(0, 0x020000);
    be_u32(&mut payload, track_id);
    boxed("tfhd", payload)
}

fn tfdt(base_media_decode_time: u64) -> Vec<u8> {
    let mut payload = full_box(1, 0);
    be_u64(&mut payload, base_media_decode_time);
    boxed("tfdt", payload)
}

fn trun(
    sample_duration: u32,
    sample_size: u32,
    sample_flags: u32,
    composition_time_offset: i32,
    data_offset: i32,
) -> Vec<u8> {
    let mut payload = full_box(1, 0x000f01);
    be_u32(&mut payload, 1);
    be_i32(&mut payload, data_offset);
    be_u32(&mut payload, sample_duration);
    be_u32(&mut payload, sample_size);
    be_u32(&mut payload, sample_flags);
    be_i32(&mut payload, composition_time_offset);
    boxed("trun", payload)
}

fn empty_table() -> Vec<u8> {
    let mut payload = full_box(0, 0);
    be_u32(&mut payload, 0);
    payload
}

fn sample_entry_header() -> Vec<u8> {
    let mut payload = vec![0; 6];
    be_u16(&mut payload, 1);
    payload
}

fn full_box(version: u8, flags: u32) -> Vec<u8> {
    vec![
        version,
        ((flags >> 16) & 0xff) as u8,
        ((flags >> 8) & 0xff) as u8,
        (flags & 0xff) as u8,
    ]
}

fn matrix(out: &mut Vec<u8>) {
    be_u32(out, 0x0001_0000);
    be_u32(out, 0);
    be_u32(out, 0);
    be_u32(out, 0);
    be_u32(out, 0x0001_0000);
    be_u32(out, 0);
    be_u32(out, 0);
    be_u32(out, 0);
    be_u32(out, 0x4000_0000);
}

fn boxed(kind: &str, payload: Vec<u8>) -> Vec<u8> {
    let size = 8usize
        .checked_add(payload.len())
        .expect("MP4 box larger than addressable memory");
    let mut out = Vec::with_capacity(size);
    be_u32(&mut out, size as u32);
    out.extend(kind.as_bytes().get(0..4).expect("box type must be 4 bytes"));
    out.extend(payload);
    out
}

fn descriptor_len(out: &mut Vec<u8>, mut len: usize) {
    let mut bytes = [0u8; 4];
    let mut index = 4;
    loop {
        index -= 1;
        bytes[index] = (len & 0x7f) as u8;
        len >>= 7;
        if len == 0 {
            break;
        }
    }
    while index < 4 {
        let mut byte = bytes[index];
        if index != 3 {
            byte |= 0x80;
        }
        out.push(byte);
        index += 1;
    }
}

fn be_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn be_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn be_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn be_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::Fmp4Muxer;
    use crate::media::{
        EncodedFrame, MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, AUDIO_TRACK_ID,
        VIDEO_TRACK_ID,
    };

    #[test]
    fn writes_init_segment_and_fragment() {
        let descriptor = descriptor();
        let mut muxer = Fmp4Muxer::new(&descriptor).expect("muxer");
        let init = muxer.init_segment(&descriptor).expect("init");
        assert!(init.windows(4).any(|bytes| bytes == b"ftyp"));
        assert!(init.windows(4).any(|bytes| bytes == b"moov"));

        let fragment = muxer
            .write_frame(
                &descriptor,
                &EncodedFrame {
                    track_id: VIDEO_TRACK_ID,
                    dts_ms: 0,
                    pts_ms: 0,
                    keyframe: true,
                    payload: vec![0, 0, 0, 1, 0x65],
                },
            )
            .expect("fragment")
            .expect("video fragment");
        assert!(fragment.windows(4).any(|bytes| bytes == b"moof"));
        assert!(fragment.windows(4).any(|bytes| bytes == b"mdat"));
    }

    fn descriptor() -> StreamDescriptor {
        StreamDescriptor {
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
                    decoder_config: vec![
                        1, 100, 0, 31, 0xff, 0xe1, 0, 4, 0x67, 0x64, 0, 31, 1, 0, 4, 0x68, 0xeb,
                        0xe3, 0xcb,
                    ],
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
                    decoder_config: vec![0x11, 0x90],
                },
            ],
            ..StreamDescriptor::default()
        }
    }
}
