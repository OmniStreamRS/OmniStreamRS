//! 编解码器 ID 枚举，数值与 FFmpeg AVCodecID 保持一致。
//! 基于 FFmpeg 6.0 / 6.1 定义，涵盖常见格式。

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodecId {
    // ========== 无 ==========
    None = 0,

    // ========== 视频编解码器 ==========
    Mpeg1Video = 1,
    Mpeg2Video = 2,
    H261 = 3,
    H263 = 4,
    Mpeg4 = 12,
    H264 = 27,  // AV_CODEC_ID_H264 = 27
    Hevc = 173, // AV_CODEC_ID_HEVC = 173
    Vp8 = 139,
    Vp9 = 167,
    Av1 = 226,
    Mjpeg = 7,
    ProRes = 149, // AV_CODEC_ID_PRORES
    Vc1 = 95,
    Wmv3 = 96,
    Flv1 = 22,
    Vp6 = 106,
    Vp6f = 107,
    Vp6a = 115,
    Snow = 256,
    // ... 其他视频可按需添加

    // ========== 音频编解码器 (起始于 0x10000) ==========
    // PCM 系列
    PcmS16Le = 0x10000,
    PcmS16Be = 0x10001,
    PcmU8 = 0x10005,
    PcmMulaw = 0x10006,
    PcmAlaw = 0x10007,

    // ADPCM
    AdpcmImaQt = 0x11000,
    AdpcmImaWav = 0x11001,
    AdpcmMs = 0x11004,
    AdpcmYamaha = 0x1100b,
    AdpcmG722 = 0x1101b,

    // AMR
    AmrNb = 0x12000,
    AmrWb = 0x12001,

    // RealAudio
    Ra144 = 0x13000,
    Ra288 = 0x13001,

    // DPCM
    RoqDpcm = 0x14000,
    InterplayDpcm = 0x14001,
    XanDpcm = 0x14002,

    // 主要音频格式
    Mp2 = 0x15000,
    Mp3 = 0x15001, // MP3
    Aac = 0x15002, // AAC
    Ac3 = 0x15003,
    Dts = 0x15004,
    Vorbis = 0x15005,
    Flac = 0x1500c,
    Opus = 0x15031,
    Alac = 0x15018,
    Wmav1 = 0x1500e,
    Wmav2 = 0x1500f,
    WmaPro = 0x1501e,
    WmaLossless = 0x1501f,
    TrueHd = 0x15027,
    Eac3 = 0x15023,
    Ape = 0x15017,
    Speex = 0x1501a,
    Cook = 0x15012,
    Tta = 0x15016,
    // ... 其他音频

    // ========== 字幕编解码器 (起始于 0x17000) ==========
    DvdSubtitle = 0x17000,
    DvbSubtitle = 0x17001,
    Text = 0x17002,
    Srt = 0x1700b,
    Ass = 0x17014,
    WebVtt = 0x17010,
    MovText = 0x17007,
    HdmvPgsSubtitle = 0x17009,

    // ========== 附加/特殊类型 ==========
    Ttf = 0x18000,
    Probe = 0x19000,
    Mpeg2Ts = 0x20000,
    VNull = 0x21003, // dummy null video
    ANull = 0x21004, // dummy null audio
}

impl CodecId {
    /// 判断是否为视频编解码器
    pub fn is_video(self) -> bool {
        matches!(
            self,
            CodecId::Mpeg1Video
                | CodecId::Mpeg2Video
                | CodecId::H261
                | CodecId::H263
                | CodecId::Mpeg4
                | CodecId::H264
                | CodecId::Hevc
                | CodecId::Vp8
                | CodecId::Vp9
                | CodecId::Av1
                | CodecId::Mjpeg
                | CodecId::ProRes
                | CodecId::Vc1
                | CodecId::Wmv3
                | CodecId::Flv1
                | CodecId::Vp6
                | CodecId::Vp6f
                | CodecId::Vp6a
        )
    }

    /// 判断是否为音频编解码器
    pub fn is_audio(self) -> bool {
        (self as u32) >= 0x10000 && (self as u32) < 0x17000
    }

    /// 判断是否为字幕编解码器
    pub fn is_subtitle(self) -> bool {
        (self as u32) >= 0x17000 && (self as u32) < 0x18000
    }
}

impl From<CodecId> for u32 {
    fn from(id: CodecId) -> u32 {
        id as u32
    }
}

impl TryFrom<u32> for CodecId {
    type Error = ();

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(CodecId::None),
            1 => Ok(CodecId::Mpeg1Video),
            2 => Ok(CodecId::Mpeg2Video),
            3 => Ok(CodecId::H261),
            4 => Ok(CodecId::H263),
            12 => Ok(CodecId::Mpeg4),
            27 => Ok(CodecId::H264),
            173 => Ok(CodecId::Hevc),
            139 => Ok(CodecId::Vp8),
            167 => Ok(CodecId::Vp9),
            226 => Ok(CodecId::Av1),
            7 => Ok(CodecId::Mjpeg),
            149 => Ok(CodecId::ProRes),
            95 => Ok(CodecId::Vc1),
            96 => Ok(CodecId::Wmv3),
            22 => Ok(CodecId::Flv1),
            106 => Ok(CodecId::Vp6),
            107 => Ok(CodecId::Vp6f),
            115 => Ok(CodecId::Vp6a),
            0x10000 => Ok(CodecId::PcmS16Le),
            0x10001 => Ok(CodecId::PcmS16Be),
            0x10005 => Ok(CodecId::PcmU8),
            0x10006 => Ok(CodecId::PcmMulaw),
            0x10007 => Ok(CodecId::PcmAlaw),
            0x11000 => Ok(CodecId::AdpcmImaQt),
            0x11001 => Ok(CodecId::AdpcmImaWav),
            0x11004 => Ok(CodecId::AdpcmMs),
            0x1100b => Ok(CodecId::AdpcmYamaha),
            0x1101b => Ok(CodecId::AdpcmG722),
            0x12000 => Ok(CodecId::AmrNb),
            0x12001 => Ok(CodecId::AmrWb),
            0x13000 => Ok(CodecId::Ra144),
            0x13001 => Ok(CodecId::Ra288),
            0x14000 => Ok(CodecId::RoqDpcm),
            0x14001 => Ok(CodecId::InterplayDpcm),
            0x14002 => Ok(CodecId::XanDpcm),
            0x15000 => Ok(CodecId::Mp2),
            0x15001 => Ok(CodecId::Mp3),
            0x15002 => Ok(CodecId::Aac),
            0x15003 => Ok(CodecId::Ac3),
            0x15004 => Ok(CodecId::Dts),
            0x15005 => Ok(CodecId::Vorbis),
            0x1500c => Ok(CodecId::Flac),
            0x15031 => Ok(CodecId::Opus),
            0x15018 => Ok(CodecId::Alac),
            0x1500e => Ok(CodecId::Wmav1),
            0x1500f => Ok(CodecId::Wmav2),
            0x1501e => Ok(CodecId::WmaPro),
            0x1501f => Ok(CodecId::WmaLossless),
            0x15027 => Ok(CodecId::TrueHd),
            0x15023 => Ok(CodecId::Eac3),
            0x15017 => Ok(CodecId::Ape),
            0x1501a => Ok(CodecId::Speex),
            0x15012 => Ok(CodecId::Cook),
            0x15016 => Ok(CodecId::Tta),
            0x17000 => Ok(CodecId::DvdSubtitle),
            0x17001 => Ok(CodecId::DvbSubtitle),
            0x17002 => Ok(CodecId::Text),
            0x1700b => Ok(CodecId::Srt),
            0x17014 => Ok(CodecId::Ass),
            0x17010 => Ok(CodecId::WebVtt),
            0x17007 => Ok(CodecId::MovText),
            0x17009 => Ok(CodecId::HdmvPgsSubtitle),
            0x18000 => Ok(CodecId::Ttf),
            0x19000 => Ok(CodecId::Probe),
            0x20000 => Ok(CodecId::Mpeg2Ts),
            0x21003 => Ok(CodecId::VNull),
            0x21004 => Ok(CodecId::ANull),
            _ => Err(()),
        }
    }
}
