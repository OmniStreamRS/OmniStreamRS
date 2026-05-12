use tracing::trace;

use crate::media::codecs::{
    parse_aac_audio_specific_config, parse_avcc, read_signed_i24, signed_i24,
};
use crate::media::hub::{
    EncodedFrame, MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, AUDIO_TRACK_ID,
    VIDEO_TRACK_ID,
};
use crate::protocols::rtmp::amf0::{decode_values, encode_values, Amf0Value};
use crate::protocols::rtmp::chunk::{self, RtmpMessage, MSG_AUDIO, MSG_DATA_AMF0, MSG_VIDEO};
use std::collections::HashMap;

/// 视频帧类型（FrameType）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VideoFrameType {
    /// 关键帧（I帧/IDR帧）
    Keyframe = 1,
    /// 非关键帧（P帧/B帧）
    InterFrame = 2,
    /// 可丢弃帧
    DisposableFrame = 3,
    /// 生成的关键帧
    GeneratedKeyframe = 4,
    /// 视频信息/命令帧
    VideoInfo = 5,
}

/// 视频编解码器ID（CodecID）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VideoCodecId {
    /// Sorenson H.263
    SorensonH263 = 2,
    /// Screen Video
    ScreenVideo = 3,
    /// VP6
    VP6 = 4,
    /// VP6 with Alpha
    VP6Alpha = 5,
    /// Screen Video v2
    ScreenVideoV2 = 6,
    /// H.264/AVC
    Avc = 7,
    /// H.265/HEVC
    Hevc = 12,
}
impl VideoFrameType {
    /// 从u8值创建VideoFrameType
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Keyframe),
            2 => Some(Self::InterFrame),
            3 => Some(Self::DisposableFrame),
            4 => Some(Self::GeneratedKeyframe),
            5 => Some(Self::VideoInfo),
            _ => None,
        }
    }

    /// 是否是关键帧
    pub fn is_keyframe(&self) -> bool {
        matches!(self, Self::Keyframe | Self::GeneratedKeyframe)
    }
}

/// AVC/H.264包类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AvcPacketType {
    /// AVC序列头（AVCDecoderConfigurationRecord）
    SequenceHeader = 0,
    /// AVC NALU（视频帧数据）
    Nalu = 1,
    /// AVC序列结束
    EndOfSequence = 2,
}

impl AvcPacketType {
    /// 从u8值创建AvcPacketType
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::SequenceHeader),
            1 => Some(Self::Nalu),
            2 => Some(Self::EndOfSequence),
            _ => None,
        }
    }
}

/// H.264 NALU类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum H264NalUnitType {
    /// 未指定
    Unspecified = 0,
    /// P帧/B帧切片
    CodedSliceNonIdr = 1,
    /// 数据划分切片A
    CodedSliceDataPartitionA = 2,
    /// 数据划分切片B
    CodedSliceDataPartitionB = 3,
    /// 数据划分切片C
    CodedSliceDataPartitionC = 4,
    /// IDR关键帧切片
    CodedSliceIdr = 5,
    /// 补充增强信息（SEI）
    Sei = 6,
    /// 序列参数集（SPS）
    Sps = 7,
    /// 图像参数集（PPS）
    Pps = 8,
    /// 访问单元分隔符
    AccessUnitDelimiter = 9,
    /// 序列结束
    EndOfSeq = 10,
    /// 流结束
    EndOfStream = 11,
    /// 填充数据
    FillerData = 12,
    /// SPS扩展
    SpsExtension = 13,
    /// 前缀NALU
    PrefixNalUnit = 14,
    /// 子集SPS
    SubsetSps = 15,
    /// 深度参数集
    DepthParameterSet = 16,
    /// 保留
    Reserved17 = 17,
    Reserved18 = 18,
    /// 切片辅助
    CodedSliceAux = 19,
    /// 扩展切片
    CodedSliceExtension = 20,
    /// 扩展切片（深度视图）
    CodedSliceExtensionDepth = 21,
    /// 保留
    Reserved22 = 22,
    Reserved23 = 23,
    /// STAP-A（单时间聚合包）
    StapA = 24,
    /// STAP-B
    StapB = 25,
    /// MTAP16（多时间聚合包，16位偏移）
    Mtap16 = 26,
    /// MTAP24（多时间聚合包，24位偏移）
    Mtap24 = 27,
    /// FU-A（分片单元）
    FuA = 28,
    /// FU-B
    FuB = 29,
    /// 保留
    Reserved30 = 30,
    Reserved31 = 31,
}

impl H264NalUnitType {
    /// 从u8值创建H264NalUnitType
    pub fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Unspecified,
            1 => Self::CodedSliceNonIdr,
            2 => Self::CodedSliceDataPartitionA,
            3 => Self::CodedSliceDataPartitionB,
            4 => Self::CodedSliceDataPartitionC,
            5 => Self::CodedSliceIdr,
            6 => Self::Sei,
            7 => Self::Sps,
            8 => Self::Pps,
            9 => Self::AccessUnitDelimiter,
            10 => Self::EndOfSeq,
            11 => Self::EndOfStream,
            12 => Self::FillerData,
            13 => Self::SpsExtension,
            14 => Self::PrefixNalUnit,
            15 => Self::SubsetSps,
            16 => Self::DepthParameterSet,
            17 => Self::Reserved17,
            18 => Self::Reserved18,
            19 => Self::CodedSliceAux,
            20 => Self::CodedSliceExtension,
            21 => Self::CodedSliceExtensionDepth,
            22 => Self::Reserved22,
            23 => Self::Reserved23,
            24 => Self::StapA,
            25 => Self::StapB,
            26 => Self::Mtap16,
            27 => Self::Mtap24,
            28 => Self::FuA,
            29 => Self::FuB,
            30 => Self::Reserved30,
            31 => Self::Reserved31,
            _ => Self::Unspecified,
        }
    }

    /// 是否是关键帧NALU
    pub fn is_keyframe(&self) -> bool {
        matches!(self, Self::CodedSliceIdr)
    }

    /// 是否是参数集NALU（SPS/PPS）
    pub fn is_parameter_set(&self) -> bool {
        matches!(self, Self::Sps | Self::Pps)
    }
}

/// 视频帧头部信息（第1层）
#[derive(Debug, Clone)]
pub struct VideoFrameHeader {
    /// 帧类型
    pub frame_type: VideoFrameType,
    /// 编解码器ID
    pub codec_id: VideoCodecId,
}

impl VideoFrameHeader {
    /// 从payload字节0解析
    pub fn from_byte(byte: u8) -> Option<Self> {
        let frame_type = VideoFrameType::from_u8(byte >> 4)?;
        let codec_id = VideoCodecId::from_u8(byte & 0x0F)?;
        Some(Self {
            frame_type,
            codec_id,
        })
    }
}

/// 视频消息细分数据（5层结构）
#[derive(Debug, Clone)]
pub struct VideoMessagePayload {
    /// 第1层：视频帧头部
    pub header: VideoFrameHeader,
    /// 第2层：AVC包类型
    pub avc_packet_type: AvcPacketType,
    /// 第3层：CompositionTimeOffset（PTS-DTS差值，毫秒）
    pub composition_time_offset: i32,
    /// 第4层：AVCC格式数据
    pub avcc_data: Vec<u8>,
    /// 第5层：NALU列表（仅当avc_packet_type=Nalu时有效）
    pub nals: Vec<NaluData>,
}

impl VideoMessagePayload {
    /// 从完整payload解析
    pub fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() < 5 {
            return None;
        }

        // 第1层：解析视频帧头部
        let header = VideoFrameHeader::from_byte(payload[0])?;

        // 第2层：解析AVC包类型
        let avc_packet_type = AvcPacketType::from_u8(payload[1])?;

        // 第3层：解析CompositionTimeOffset
        let composition_time_offset = read_signed_i24(&payload[2..5])?;

        // 第4层：提取AVCC数据
        let avcc_data = payload[5..].to_vec();

        // 第5层：如果是NALU数据，尝试拆分NALU
        let nals = if avc_packet_type == AvcPacketType::Nalu {
            // 注意：这里需要知道nal_length_size，通常为4
            // 实际使用时应该从TrackDescriptor中获取
            crate::media::codecs::split_avcc_nals(&avcc_data, 4)
                .ok()
                .unwrap_or_default()
                .into_iter()
                .map(NaluData::from_slice)
                .collect()
        } else {
            Vec::new()
        };

        Some(Self {
            header,
            avc_packet_type,
            composition_time_offset,
            avcc_data,
            nals,
        })
    }

    /// 是否是序列头
    pub fn is_sequence_header(&self) -> bool {
        self.avc_packet_type == AvcPacketType::SequenceHeader
    }

    /// 是否是关键帧
    pub fn is_keyframe(&self) -> bool {
        self.header.frame_type.is_keyframe()
    }

    /// 获取AVCC配置（仅当是序列头时有效）
    pub fn avcc_config(&self) -> Option<&[u8]> {
        if self.is_sequence_header() {
            Some(&self.avcc_data)
        } else {
            None
        }
    }
}

/// NALU数据（第5层）
#[derive(Debug, Clone)]
pub struct NaluData {
    /// NALU类型
    pub nal_unit_type: H264NalUnitType,
    /// NALU原始数据
    pub data: Vec<u8>,
}

impl NaluData {
    /// 从切片创建
    pub fn from_slice(data: &[u8]) -> Self {
        let nal_unit_type = if data.is_empty() {
            H264NalUnitType::Unspecified
        } else {
            H264NalUnitType::from_u8(data[0] & 0x1F)
        };
        Self {
            nal_unit_type,
            data: data.to_vec(),
        }
    }

    /// 是否是SPS
    pub fn is_sps(&self) -> bool {
        self.nal_unit_type == H264NalUnitType::Sps
    }

    /// 是否是PPS
    pub fn is_pps(&self) -> bool {
        self.nal_unit_type == H264NalUnitType::Pps
    }

    /// 是否是IDR关键帧
    pub fn is_idr(&self) -> bool {
        self.nal_unit_type == H264NalUnitType::CodedSliceIdr
    }
}

// ============================================================================
// 音频消息细分数据结构
// ============================================================================

/// 音频格式（SoundFormat）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SoundFormat {
    /// Linear PCM, platform endian
    LinearPcmPlatformEndian = 0,
    /// ADPCM
    Adpcm = 1,
    /// MP3
    Mp3 = 2,
    /// Linear PCM, little endian
    LinearPcmLittleEndian = 3,
    /// Nellymoser 16 kHz
    Nellymoser16kHz = 4,
    /// Nellymoser 8 kHz
    Nellymoser8kHz = 5,
    /// Nellymoser
    Nellymoser = 6,
    /// G.711 A-law
    G711Alaw = 7,
    /// G.711 μ-law
    G711Ulaw = 8,
    /// Nellymoser (reserved)
    NellymoserReserved = 9,
    /// AAC
    Aac = 10,
    /// Speex
    Speex = 11,
    /// MP3 8 kHz
    Mp3_8kHz = 14,
    /// Device-specific
    DeviceSpecific = 15,
}

impl SoundFormat {
    /// 从u8值创建SoundFormat
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::LinearPcmPlatformEndian),
            1 => Some(Self::Adpcm),
            2 => Some(Self::Mp3),
            3 => Some(Self::LinearPcmLittleEndian),
            4 => Some(Self::Nellymoser16kHz),
            5 => Some(Self::Nellymoser8kHz),
            6 => Some(Self::Nellymoser),
            7 => Some(Self::G711Alaw),
            8 => Some(Self::G711Ulaw),
            9 => Some(Self::NellymoserReserved),
            10 => Some(Self::Aac),
            11 => Some(Self::Speex),
            14 => Some(Self::Mp3_8kHz),
            15 => Some(Self::DeviceSpecific),
            _ => None,
        }
    }

    /// 是否受支持
    pub fn is_supported(&self) -> bool {
        matches!(self, Self::Aac)
    }
}

/// 音频采样率（SoundRate）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SoundRate {
    /// 5.5 kHz
    Rate5_5kHz = 0,
    /// 11 kHz
    Rate11kHz = 1,
    /// 22 kHz
    Rate22kHz = 2,
    /// 44 kHz
    Rate44kHz = 3,
}

impl SoundRate {
    /// 从u8值创建SoundRate
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Rate5_5kHz),
            1 => Some(Self::Rate11kHz),
            2 => Some(Self::Rate22kHz),
            3 => Some(Self::Rate44kHz),
            _ => None,
        }
    }

    /// 获取实际采样率（Hz）
    pub fn to_sample_rate(&self) -> u32 {
        match self {
            Self::Rate5_5kHz => 5_513,
            Self::Rate11kHz => 11_025,
            Self::Rate22kHz => 22_050,
            Self::Rate44kHz => 44_100,
        }
    }
}

/// 音频采样大小（SoundSize）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SoundSize {
    /// 8-bit
    Bits8 = 0,
    /// 16-bit
    Bits16 = 1,
}

impl SoundSize {
    /// 从u8值创建SoundSize
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Bits8),
            1 => Some(Self::Bits16),
            _ => None,
        }
    }

    /// 获取位数
    pub fn to_bits(&self) -> u8 {
        match self {
            Self::Bits8 => 8,
            Self::Bits16 => 16,
        }
    }
}

/// 音频声道类型（SoundType）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SoundType {
    /// Mono（单声道）
    Mono = 0,
    /// Stereo（立体声）
    Stereo = 1,
}

impl SoundType {
    /// 从u8值创建SoundType
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Mono),
            1 => Some(Self::Stereo),
            _ => None,
        }
    }

    /// 获取声道数
    pub fn to_channels(&self) -> u16 {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
        }
    }
}

/// AAC包类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AacPacketType {
    /// AAC序列头（AudioSpecificConfig）
    SequenceHeader = 0,
    /// AAC Raw数据
    Raw = 1,
}

impl AacPacketType {
    /// 从u8值创建AacPacketType
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::SequenceHeader),
            1 => Some(Self::Raw),
            _ => None,
        }
    }
}

/// AAC Profile（audioObjectType）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AacProfile {
    /// AAC Main
    Main = 1,
    /// AAC Low Complexity（最常用）
    LowComplexity = 2,
    /// AAC Scalable Sample Rate
    Ssr = 3,
    /// AAC Long Term Prediction
    Ltp = 4,
    /// Spectral Band Replication（HE-AAC v1）
    Sbr = 5,
    /// Parametric Stereo（HE-AAC v2）
    ParametricStereo = 29,
}

impl AacProfile {
    /// 从u8值创建AacProfile
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Main),
            2 => Some(Self::LowComplexity),
            3 => Some(Self::Ssr),
            4 => Some(Self::Ltp),
            5 => Some(Self::Sbr),
            29 => Some(Self::ParametricStereo),
            _ => None,
        }
    }

    /// 获取配置名称
    pub fn name(&self) -> &'static str {
        match self {
            Self::Main => "AAC Main",
            Self::LowComplexity => "AAC LC",
            Self::Ssr => "AAC SSR",
            Self::Ltp => "AAC LTP",
            Self::Sbr => "HE-AAC v1",
            Self::ParametricStereo => "HE-AAC v2",
        }
    }
}

/// AudioSpecificConfig解析结果
#[derive(Debug, Clone)]
pub struct AudioSpecificConfig {
    /// AAC Profile
    pub profile: AacProfile,
    /// 采样率索引
    pub sample_rate_index: u8,
    /// 实际采样率（Hz）
    pub sample_rate: u32,
    /// 声道配置索引
    pub channel_configuration: u8,
    /// 声道数
    pub channels: u16,
}

impl AudioSpecificConfig {
    /// 从2字节配置数据解析
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 2 {
            return None;
        }

        // 提取audioObjectType
        let audio_object_type = (data[0] >> 3) & 0x1F;
        let profile = AacProfile::from_u8(audio_object_type)?;

        // 提取sampleRateIndex
        let sample_rate_index = ((data[0] & 0x07) << 1) | (data[1] >> 7);

        // 解析采样率
        let sample_rate = if sample_rate_index == 0x0F {
            // 特殊值：需要额外的24位采样率
            if data.len() < 5 {
                return None;
            }
            (u32::from(data[1] & 0x7F) << 17)
                | (u32::from(data[2]) << 9)
                | (u32::from(data[3]) << 1)
                | u32::from(data[4] >> 7)
        } else {
            // 查表获取采样率
            Self::sample_rate_from_index(sample_rate_index)?
        };

        // 提取channelConfiguration
        let channel_configuration = (data[1] >> 3) & 0x0F;
        let channels = channel_configuration.max(1) as u16;

        Some(Self {
            profile,
            sample_rate_index,
            sample_rate,
            channel_configuration,
            channels,
        })
    }

    /// 根据索引获取采样率
    fn sample_rate_from_index(index: u8) -> Option<u32> {
        match index {
            0 => Some(96_000),
            1 => Some(88_200),
            2 => Some(64_000),
            3 => Some(48_000),
            4 => Some(44_100),
            5 => Some(32_000),
            6 => Some(24_000),
            7 => Some(22_050),
            8 => Some(16_000),
            9 => Some(12_000),
            10 => Some(11_025),
            11 => Some(8_000),
            12 => Some(7_350),
            _ => None,
        }
    }
}

/// 音频帧头部信息（第1层）
#[derive(Debug, Clone)]
pub struct AudioFrameHeader {
    /// 音频格式
    pub sound_format: SoundFormat,
    /// 采样率
    pub sound_rate: SoundRate,
    /// 采样大小
    pub sound_size: SoundSize,
    /// 声道类型
    pub sound_type: SoundType,
}

impl AudioFrameHeader {
    /// 从payload字节0解析
    pub fn from_byte(byte: u8) -> Option<Self> {
        let sound_format = SoundFormat::from_u8(byte >> 4)?;
        let sound_rate = SoundRate::from_u8((byte >> 2) & 0x03)?;
        let sound_size = SoundSize::from_u8((byte >> 1) & 0x01)?;
        let sound_type = SoundType::from_u8(byte & 0x01)?;
        Some(Self {
            sound_format,
            sound_rate,
            sound_size,
            sound_type,
        })
    }
}

/// 音频消息细分数据（3层结构）
#[derive(Debug, Clone)]
pub struct AudioMessagePayload {
    /// 第1层：音频帧头部
    pub header: AudioFrameHeader,
    /// 第2层：AAC包类型
    pub aac_packet_type: AacPacketType,
    /// 第3层：音频数据
    pub audio_data: Vec<u8>,
    /// AudioSpecificConfig（仅当是序列头时解析）
    pub audio_specific_config: Option<AudioSpecificConfig>,
}

impl AudioMessagePayload {
    /// 从完整payload解析
    pub fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() < 2 {
            return None;
        }

        // 第1层：解析音频帧头部
        let header = AudioFrameHeader::from_byte(payload[0])?;

        // 第2层：解析AAC包类型
        let aac_packet_type = AacPacketType::from_u8(payload[1])?;

        // 第3层：提取音频数据
        let audio_data = payload[2..].to_vec();

        // 如果是序列头，解析AudioSpecificConfig
        let audio_specific_config = if aac_packet_type == AacPacketType::SequenceHeader {
            AudioSpecificConfig::parse(&audio_data)
        } else {
            None
        };

        Some(Self {
            header,
            aac_packet_type,
            audio_data,
            audio_specific_config,
        })
    }

    /// 是否是序列头
    pub fn is_sequence_header(&self) -> bool {
        self.aac_packet_type == AacPacketType::SequenceHeader
    }

    /// 获取AudioSpecificConfig（仅当是序列头时有效）
    pub fn asc(&self) -> Option<&AudioSpecificConfig> {
        self.audio_specific_config.as_ref()
    }
}

// ============================================================================
// RTMP消息解析器
// ============================================================================

/// RTMP消息类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtmpMessageType {
    /// 视频消息
    Video,
    /// 音频消息
    Audio,
    /// 数据消息（AMF0）
    DataAmf0,
    /// 数据消息（AMF3）
    DataAmf3,
    /// 命令消息（AMF0）
    CommandAmf0,
    /// 命令消息（AMF3）
    CommandAmf3,
    /// 未知类型
    Unknown,
}

impl RtmpMessageType {
    /// 从message_type_id创建
    pub fn from_id(id: u8) -> Self {
        match id {
            chunk::MSG_VIDEO => Self::Video,
            chunk::MSG_AUDIO => Self::Audio,
            chunk::MSG_DATA_AMF0 => Self::DataAmf0,
            chunk::MSG_DATA_AMF3 => Self::DataAmf3,
            chunk::MSG_COMMAND_AMF0 => Self::CommandAmf0,
            chunk::MSG_COMMAND_AMF3 => Self::CommandAmf3,
            _ => Self::Unknown,
        }
    }
}

/// RTMP消息细分数据（统一结构）
#[derive(Debug, Clone)]
pub enum ParsedRtmpMessage {
    /// 视频消息
    Video(VideoMessagePayload),
    /// 音频消息
    Audio(AudioMessagePayload),
    /// 原始消息（未解析）
    Raw(RtmpMessage),
}

impl ParsedRtmpMessage {
    /// 从RtmpMessage解析（假设已经经过 normalize）
    pub fn parse(message: &RtmpMessage) -> Self {
        match message.message_type_id {
            chunk::MSG_VIDEO => {
                if let Some(video_payload) = VideoMessagePayload::parse(&message.payload) {
                    Self::Video(video_payload)
                } else {
                    Self::Raw(message.clone())
                }
            }
            chunk::MSG_AUDIO => {
                if let Some(audio_payload) = AudioMessagePayload::parse(&message.payload) {
                    Self::Audio(audio_payload)
                } else {
                    Self::Raw(message.clone())
                }
            }
            _ => Self::Raw(message.clone()),
        }
    }

    /// 获取消息类型
    pub fn message_type(&self) -> RtmpMessageType {
        match self {
            Self::Video(_) => RtmpMessageType::Video,
            Self::Audio(_) => RtmpMessageType::Audio,
            Self::Raw(msg) => RtmpMessageType::from_id(msg.message_type_id),
        }
    }

    /// 是否是视频消息
    pub fn is_video(&self) -> bool {
        matches!(self, Self::Video(_))
    }

    /// 是否是音频消息
    pub fn is_audio(&self) -> bool {
        matches!(self, Self::Audio(_))
    }

    /// 获取视频payload（如果是视频消息）
    pub fn as_video(&self) -> Option<&VideoMessagePayload> {
        match self {
            Self::Video(payload) => Some(payload),
            _ => None,
        }
    }

    /// 获取音频payload（如果是音频消息）
    pub fn as_audio(&self) -> Option<&AudioMessagePayload> {
        match self {
            Self::Audio(payload) => Some(payload),
            _ => None,
        }
    }

    /// 获取原始消息
    pub fn as_raw(&self) -> Option<&RtmpMessage> {
        match self {
            Self::Raw(msg) => Some(msg),
            _ => None,
        }
    }

    /// 获取时间戳
    pub fn timestamp(&self) -> u32 {
        match self {
            Self::Video(_) => {
                // 视频时间戳需要从原始消息获取，这里简化处理
                0
            }
            Self::Audio(_) => 0,
            Self::Raw(msg) => msg.timestamp,
        }
    }
}

impl VideoCodecId {
    /// 从u8值创建VideoCodecId
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            2 => Some(Self::SorensonH263),
            3 => Some(Self::ScreenVideo),
            4 => Some(Self::VP6),
            5 => Some(Self::VP6Alpha),
            6 => Some(Self::ScreenVideoV2),
            7 => Some(Self::Avc),
            12 => Some(Self::Hevc),
            _ => None,
        }
    }
}

pub fn update_descriptor_from_message(
    descriptor: &mut StreamDescriptor,
    message: &RtmpMessage,
) -> bool {
    match message.message_type_id {
        MSG_DATA_AMF0 => update_descriptor_from_metadata(descriptor, &message.payload),
        MSG_VIDEO => update_video_descriptor(descriptor, &message.payload),
        MSG_AUDIO => update_audio_descriptor(descriptor, &message.payload),
        _ => false,
    }
}

pub fn frame_from_message(
    descriptor: &StreamDescriptor,
    message: &RtmpMessage,
) -> Option<EncodedFrame> {
    match message.message_type_id {
        MSG_VIDEO => frame_from_video_message(descriptor, message),
        MSG_AUDIO => frame_from_audio_message(descriptor, message),
        _ => None,
    }
}

pub fn bootstrap_messages(descriptor: &StreamDescriptor) -> Vec<RtmpMessage> {
    let mut messages = Vec::new();
    if let Some(metadata) = metadata_message(descriptor) {
        messages.push(metadata);
    }

    if let Some(video) = descriptor
        .video()
        .filter(|track| !track.decoder_config.is_empty())
    {
        messages.push(RtmpMessage {
            timestamp: 0,
            message_type_id: MSG_VIDEO,
            message_stream_id: 0,
            payload: video_sequence_header(video),
        });
    }

    if let Some(audio) = descriptor
        .audio()
        .filter(|track| !track.decoder_config.is_empty())
    {
        messages.push(RtmpMessage {
            timestamp: 0,
            message_type_id: MSG_AUDIO,
            message_stream_id: 0,
            payload: audio_sequence_header(audio),
        });
    }

    messages
}

pub fn message_from_frame(
    descriptor: &StreamDescriptor,
    frame: &EncodedFrame,
) -> Option<RtmpMessage> {
    let track = descriptor.track(frame.track_id)?;
    match track.kind {
        TrackKind::Video if is_enhanced_video_codec(track.codec) => {
            let composition_time = frame.pts_ms.saturating_sub(frame.dts_ms).min(8_388_607) as i32;
            let mut payload = Vec::with_capacity(8 + frame.payload.len());
            payload.push(0x80 | if frame.keyframe { 0x10 } else { 0x20 } | 0x01);
            payload.extend_from_slice(enhanced_fourcc(track.codec)?);
            payload.extend_from_slice(&signed_i24(composition_time));
            payload.extend_from_slice(&frame.payload);
            Some(RtmpMessage {
                timestamp: frame.dts_ms,
                message_type_id: MSG_VIDEO,
                message_stream_id: 0,
                payload,
            })
        }
        TrackKind::Video if matches!(track.codec, MediaCodec::Avc | MediaCodec::H264) => {
            let composition_time = frame.pts_ms.saturating_sub(frame.dts_ms).min(8_388_607) as i32;
            let mut payload = Vec::with_capacity(5 + frame.payload.len());
            payload.push(if frame.keyframe { 0x17 } else { 0x27 });
            payload.push(0x01);
            payload.extend_from_slice(&signed_i24(composition_time));
            payload.extend_from_slice(&frame.payload);
            Some(RtmpMessage {
                timestamp: frame.dts_ms,
                message_type_id: MSG_VIDEO,
                message_stream_id: 0,
                payload,
            })
        }
        TrackKind::Audio if track.codec == MediaCodec::Aac => {
            let mut payload = Vec::with_capacity(2 + frame.payload.len());
            payload.push(aac_sound_header(
                track.clock_rate,
                track.channels.unwrap_or(2),
            ));
            payload.push(0x01);
            payload.extend_from_slice(&frame.payload);
            Some(RtmpMessage {
                timestamp: frame.dts_ms,
                message_type_id: MSG_AUDIO,
                message_stream_id: 0,
                payload,
            })
        }
        TrackKind::Audio if track.codec == MediaCodec::Opus => {
            let mut payload = Vec::with_capacity(5 + frame.payload.len());
            payload.push(0x90 | 0x01);
            payload.extend_from_slice(b"Opus");
            payload.extend_from_slice(&frame.payload);
            Some(RtmpMessage {
                timestamp: frame.dts_ms,
                message_type_id: MSG_AUDIO,
                message_stream_id: 0,
                payload,
            })
        }
        _ => None,
    }
}

pub fn media_info(descriptor: &StreamDescriptor) -> crate::core::registry::MediaInfo {
    crate::core::registry::MediaInfo {
        video_codec: descriptor
            .video()
            .map(|track| match track.codec {
                MediaCodec::SorensonH263 => "Sorenson H.263".to_string(),
                MediaCodec::Avc | MediaCodec::H264 => "AVC/H.264".to_string(),
                MediaCodec::Hevc => "HEVC/H.265".to_string(),
                MediaCodec::Av1 => "AV1".to_string(),
                MediaCodec::Vp9 => "VP9".to_string(),
                MediaCodec::ScreenVideo | MediaCodec::ScreenVideoV2 => "ScreenVideo".to_string(),
                MediaCodec::VP6 | MediaCodec::VP6Alpha => "VP6".to_string(),
                MediaCodec::Aac => "AAC".to_string(),
                MediaCodec::Opus => "OPUS".to_string(),
                MediaCodec::LinearPcm => "Linear PCM (platform endian)".to_string(),
                MediaCodec::Adpcm => "ADPCM".to_string(),
                MediaCodec::Mp3 => "MP3".to_string(),
            })
            .unwrap_or_else(|| "unknown".to_string()),
        audio_codec: descriptor
            .audio()
            .map(|track| match track.codec {
                MediaCodec::SorensonH263 => "Sorenson H.263".to_string(),
                MediaCodec::Avc | MediaCodec::H264 => "AVC/H.264".to_string(),
                MediaCodec::Hevc => "HEVC/H.265".to_string(),
                MediaCodec::Av1 => "AV1".to_string(),
                MediaCodec::Vp9 => "VP9".to_string(),
                MediaCodec::ScreenVideo | MediaCodec::ScreenVideoV2 => "ScreenVideo".to_string(),
                MediaCodec::VP6 | MediaCodec::VP6Alpha => "VP6".to_string(),
                MediaCodec::Aac => "AAC".to_string(),
                MediaCodec::Opus => "OPUS".to_string(),
                MediaCodec::LinearPcm => "Linear PCM (platform endian)".to_string(),
                MediaCodec::Adpcm => "ADPCM".to_string(),
                MediaCodec::Mp3 => "MP3".to_string(),
            })
            .unwrap_or_else(|| "unknown".to_string()),
        audio_sample_rate: descriptor
            .audio()
            .map(|track| track.clock_rate)
            .or(descriptor.metadata.audiosamplerate)
            .unwrap_or(0),
        audio_channels: descriptor
            .audio()
            .and_then(|track| track.channels)
            .or_else(|| descriptor.metadata.stereo.map(|stereo| if stereo { 2 } else { 1 }))
            .unwrap_or(0),
        width: descriptor
            .video()
            .and_then(|track| track.width)
            .or(descriptor.metadata.width)
            .unwrap_or(0),
        height: descriptor
            .video()
            .and_then(|track| track.height)
            .or(descriptor.metadata.height)
            .unwrap_or(0),
        fps: descriptor
            .video()
            .and_then(|track| track.fps)
            .or(descriptor.metadata.framerate)
            .unwrap_or(0),
        video_bitrate: descriptor
            .video()
            .and_then(|track| track.bitrate)
            .or(descriptor.metadata.videodatarate)
            .unwrap_or(0),
        audio_bitrate: descriptor
            .audio()
            .and_then(|track| track.bitrate)
            .or(descriptor.metadata.audiodatarate)
            .unwrap_or(0),
        gop: 0,
    }
}

fn update_descriptor_from_metadata(descriptor: &mut StreamDescriptor, payload: &[u8]) -> bool {
    let values = decode_values(payload);
    let metadata = values.iter().find_map(|value| match value {
        Amf0Value::EcmaArray(data) | Amf0Value::Object(data) => Some(data),
        _ => None,
    });
    let Some(metadata) = metadata else {
        return false;
    };

    let mut changed = false;
    if let Some(width) = metadata_number(metadata, "width") {
        changed |= replace_if_different(&mut descriptor.metadata.width, Some(width.round() as u32));
    }
    if let Some(height) = metadata_number(metadata, "height") {
        changed |=
            replace_if_different(&mut descriptor.metadata.height, Some(height.round() as u32));
    }
    if let Some(fps) = first_metadata_number(metadata, &["framerate", "fps"]) {
        changed |=
            replace_if_different(&mut descriptor.metadata.framerate, Some(fps.round() as u32));
    }
    if let Some(bitrate) = first_metadata_number(
        metadata,
        &[
            "videodatarate",
            "video_data_rate",
            "video_bitrate",
            "videobitrate",
            "videoBitrate",
            "videoKbps",
        ],
    ) {
        changed |= replace_if_different(
            &mut descriptor.metadata.videodatarate,
            Some(bitrate.round() as u32),
        );
    }
    if let Some(bitrate) = first_metadata_number(
        metadata,
        &[
            "audiodatarate",
            "audio_data_rate",
            "audio_bitrate",
            "audiobitrate",
            "audioBitrate",
            "audioKbps",
        ],
    ) {
        changed |= replace_if_different(
            &mut descriptor.metadata.audiodatarate,
            Some(bitrate.round() as u32),
        );
    }

    if let Some(video) = descriptor
        .tracks
        .iter_mut()
        .find(|track| track.kind == TrackKind::Video)
    {
        changed |= replace_if_different(&mut video.width, descriptor.metadata.width);
        changed |= replace_if_different(&mut video.height, descriptor.metadata.height);
        changed |= replace_if_different(&mut video.fps, descriptor.metadata.framerate);
        changed |= replace_if_different(&mut video.bitrate, descriptor.metadata.videodatarate);
    }
    if let Some(audio) = descriptor
        .tracks
        .iter_mut()
        .find(|track| track.kind == TrackKind::Audio)
    {
        changed |= replace_if_different(&mut audio.bitrate, descriptor.metadata.audiodatarate);
    }
    changed
}

/// Fast path descriptor update for video sequence headers
#[inline]
fn update_video_descriptor(descriptor: &mut StreamDescriptor, payload: &[u8]) -> bool {
    // Only process sequence headers - regular frames don't update descriptor
    if payload.len() < 5 {
        return false;
    }

    if chunk::read_media_message::is_enhanced_video(payload) {
        return update_enhanced_video_descriptor(descriptor, payload);
    }

    let existing = descriptor.video();
    let mut decoder_config = existing
        .map(|track| track.decoder_config.clone())
        .unwrap_or_default();
    let mut width = existing
        .and_then(|track| track.width)
        .or(descriptor.metadata.width);
    let mut height = existing
        .and_then(|track| track.height)
        .or(descriptor.metadata.height);
    let mut fps = existing
        .and_then(|track| track.fps)
        .or(descriptor.metadata.framerate);
    let mut bitrate = existing
        .and_then(|track| track.bitrate)
        .or(descriptor.metadata.videodatarate);

    let codec = match chunk::read_media_message::video_codec_id(payload).unwrap_or_default() {
        2 => {
            //trace!("Unsupported video codec: Sorenson H.263");
            MediaCodec::SorensonH263
        }
        3 | 6 => {
            //trace!("Unsupported video codec: ScreenVideo");
            MediaCodec::ScreenVideo
        }
        4 | 5 => {
            //trace!("Unsupported video codec: VP6");
            MediaCodec::VP6
        }
        7 => {
            if chunk::read_media_message::is_video_sequence_header(payload) {
                decoder_config = payload[5..].to_vec();
                if parse_avcc(&decoder_config).is_none() {
                    return false;
                }

                if let Some(info) = chunk::read_media_message::video_info(payload) {
                    width = info.width.or(width);
                    height = info.height.or(height);
                    fps = info.fps.or(fps);
                    bitrate = info.bitrate.or(bitrate);
                    tracing::info!(
                        "Parsed video sequence header: width={} height={} fps={} bitrate={}",
                        width.unwrap_or(0),
                        height.unwrap_or(0),
                        fps.unwrap_or(0),
                        bitrate.unwrap_or(0)
                    );
                }
            } else if existing.is_some() {
                return false;
            }

            MediaCodec::Avc
        } // H.264/AVC - supported
        12 => {
            //trace!("Unsupported video codec: HEVC");
            MediaCodec::Hevc
        }
        other => {
            trace!("Unsupported video codec or not a video message, {}", other);
            return false;
        }
    };

    upsert_track(
        descriptor,
        TrackDescriptor {
            track_id: VIDEO_TRACK_ID,
            kind: TrackKind::Video,
            codec,
            clock_rate: 90_000,
            channels: None,
            width,
            height,
            fps,
            bitrate,
            decoder_config,
        },
    )
}

fn update_enhanced_video_descriptor(descriptor: &mut StreamDescriptor, payload: &[u8]) -> bool {
    let Some(codec) =
        chunk::read_media_message::enhanced_video_fourcc(payload).and_then(media_codec_from_fourcc)
    else {
        trace!("Unsupported enhanced RTMP video codec");
        return false;
    };

    let existing = descriptor.video();
    let mut decoder_config = existing
        .map(|track| track.decoder_config.clone())
        .unwrap_or_default();
    let packet_type = chunk::read_media_message::enhanced_video_packet_type(payload);
    let offset = chunk::read_media_message::enhanced_video_payload_offset(payload).unwrap_or(5);
    if packet_type == Some(0) {
        decoder_config = payload.get(offset..).unwrap_or_default().to_vec();
    } else if existing.is_some() {
        return false;
    }

    upsert_track(
        descriptor,
        TrackDescriptor {
            track_id: VIDEO_TRACK_ID,
            kind: TrackKind::Video,
            codec,
            clock_rate: 90_000,
            channels: None,
            width: existing
                .and_then(|track| track.width)
                .or(descriptor.metadata.width),
            height: existing
                .and_then(|track| track.height)
                .or(descriptor.metadata.height),
            fps: existing
                .and_then(|track| track.fps)
                .or(descriptor.metadata.framerate),
            bitrate: existing
                .and_then(|track| track.bitrate)
                .or(descriptor.metadata.videodatarate),
            decoder_config,
        },
    )
}

fn update_audio_descriptor(descriptor: &mut StreamDescriptor, payload: &[u8]) -> bool {
    if payload.len() < 2 {
        return false;
    }

    if chunk::read_media_message::is_enhanced_audio(payload) {
        return update_enhanced_audio_descriptor(descriptor, payload);
    }

    let decoder_config: Vec<u8> = payload[2..].to_vec();
    let mut channels = 0;

    let (codec, sample_rate) = match chunk::read_media_message::audio_codec_id(payload)
        .unwrap_or_default()
    {
        10 => {
            // Only process sequence headers - regular frames don't update descriptor
            if !chunk::read_media_message::is_audio_sequence_header(payload) || payload.len() < 2 {
                return false;
            }

            let Some((sr, _ch)) = parse_aac_audio_specific_config(&decoder_config) else {
                return false;
            };

            let sample_rate = chunk::read_media_message::audio_sample_rate(payload).unwrap_or(sr);
            //channels = ch;

            (MediaCodec::Aac, sample_rate)
        } // AAC - supported
        14 => {
            //Opus
            channels = 2;
            (MediaCodec::Opus, 48000)
        }
        _ => {
            //trace!("Unsupported audio codec or not an audio message");
            return false;
        }
    };

    upsert_track(
        descriptor,
        TrackDescriptor {
            track_id: AUDIO_TRACK_ID,
            kind: TrackKind::Audio,
            codec,
            clock_rate: sample_rate,
            channels: Some(channels),
            width: None,
            height: None,
            fps: None,
            bitrate: descriptor
                .audio()
                .and_then(|track| track.bitrate)
                .or(descriptor.metadata.audiodatarate),
            decoder_config,
        },
    )
}

fn update_enhanced_audio_descriptor(descriptor: &mut StreamDescriptor, payload: &[u8]) -> bool {
    let Some(codec) =
        chunk::read_media_message::enhanced_audio_fourcc(payload).and_then(audio_codec_from_fourcc)
    else {
        trace!("Unsupported enhanced RTMP audio codec");
        return false;
    };

    let existing = descriptor.audio();
    let packet_type = chunk::read_media_message::enhanced_audio_packet_type(payload);
    let offset = chunk::read_media_message::enhanced_audio_payload_offset(payload).unwrap_or(5);
    let mut decoder_config = existing
        .map(|track| track.decoder_config.clone())
        .unwrap_or_default();
    let mut sample_rate = existing.map(|track| track.clock_rate).unwrap_or(48_000);
    let mut channels = existing.and_then(|track| track.channels).unwrap_or(2);

    if packet_type == Some(0) {
        decoder_config = payload.get(offset..).unwrap_or_default().to_vec();
        if codec == MediaCodec::Opus {
            if let Some((opus_rate, opus_channels)) = parse_opus_head(&decoder_config) {
                sample_rate = opus_rate;
                channels = opus_channels;
            }
        }
    } else if existing.is_some() {
        return false;
    }

    upsert_track(
        descriptor,
        TrackDescriptor {
            track_id: AUDIO_TRACK_ID,
            kind: TrackKind::Audio,
            codec,
            clock_rate: sample_rate,
            channels: Some(channels),
            width: None,
            height: None,
            fps: None,
            bitrate: existing
                .and_then(|track| track.bitrate)
                .or(descriptor.metadata.audiodatarate),
            decoder_config,
        },
    )
}

/// Fast path frame extraction for video messages
#[inline]
fn frame_from_video_message(
    descriptor: &StreamDescriptor,
    message: &RtmpMessage,
) -> Option<EncodedFrame> {
    let payload = &message.payload;
    let track = descriptor.video()?;

    if chunk::read_media_message::is_enhanced_video(payload) {
        return frame_from_enhanced_video_message(track, message);
    }

    // Fast path validation - check codec and minimum payload size
    if !matches!(track.codec, MediaCodec::Avc | MediaCodec::H264)
        || payload.len() < 5
        || payload[1] != 0x01
    {
        return None;
    }

    // Extract keyframe flag early to avoid re-checking payload
    let is_keyframe = payload[0] >> 4 == 1;

    let composition = read_signed_i24(&payload[2..5])?;
    let pts_ms = if composition >= 0 {
        message.timestamp.saturating_add(composition as u32)
    } else {
        message.timestamp.saturating_sub(composition.unsigned_abs())
    };

    Some(EncodedFrame {
        track_id: track.track_id,
        dts_ms: message.timestamp,
        pts_ms,
        keyframe: is_keyframe,
        payload: payload[5..].to_vec(),
    })
}

fn frame_from_enhanced_video_message(
    track: &TrackDescriptor,
    message: &RtmpMessage,
) -> Option<EncodedFrame> {
    if !supports_enhanced_video_input(track.codec) {
        return None;
    }

    let payload = &message.payload;
    let packet_type = chunk::read_media_message::enhanced_video_packet_type(payload)?;
    if !matches!(packet_type, 1 | 3) {
        return None;
    }
    let offset = chunk::read_media_message::enhanced_video_payload_offset(payload)?;
    let composition = if packet_type == 1 {
        read_signed_i24(payload.get(5..8)?)?
    } else {
        0
    };
    let pts_ms = if composition >= 0 {
        message.timestamp.saturating_add(composition as u32)
    } else {
        message.timestamp.saturating_sub(composition.unsigned_abs())
    };

    Some(EncodedFrame {
        track_id: track.track_id,
        dts_ms: message.timestamp,
        pts_ms,
        keyframe: chunk::read_media_message::is_keyframe(payload),
        payload: payload.get(offset..)?.to_vec(),
    })
}

/// Fast path frame extraction for audio messages
#[inline]
fn frame_from_audio_message(
    descriptor: &StreamDescriptor,
    message: &RtmpMessage,
) -> Option<EncodedFrame> {
    let payload = &message.payload;
    let track = descriptor.audio()?;

    if chunk::read_media_message::is_enhanced_audio(payload) {
        return frame_from_enhanced_audio_message(track, message);
    }

    // Fast path validation
    if track.codec != MediaCodec::Aac || payload.len() < 2 || payload[1] != 0x01 {
        return None;
    }

    Some(EncodedFrame {
        track_id: track.track_id,
        dts_ms: message.timestamp,
        pts_ms: message.timestamp,
        keyframe: false,
        payload: payload[2..].to_vec(),
    })
}

fn frame_from_enhanced_audio_message(
    track: &TrackDescriptor,
    message: &RtmpMessage,
) -> Option<EncodedFrame> {
    if track.codec != MediaCodec::Opus {
        return None;
    }
    let payload = &message.payload;
    let packet_type = chunk::read_media_message::enhanced_audio_packet_type(payload)?;
    if packet_type != 1 {
        return None;
    }
    let offset = chunk::read_media_message::enhanced_audio_payload_offset(payload)?;

    Some(EncodedFrame {
        track_id: track.track_id,
        dts_ms: message.timestamp,
        pts_ms: message.timestamp,
        keyframe: false,
        payload: payload.get(offset..)?.to_vec(),
    })
}

fn metadata_message(descriptor: &StreamDescriptor) -> Option<RtmpMessage> {
    let mut data = HashMap::new();
    if let Some(video) = descriptor.video() {
        if let Some(width) = video.width.or(descriptor.metadata.width) {
            data.insert("width".to_string(), Amf0Value::Number(width as f64));
        }
        if let Some(height) = video.height.or(descriptor.metadata.height) {
            data.insert("height".to_string(), Amf0Value::Number(height as f64));
        }
        if let Some(fps) = video.fps.or(descriptor.metadata.framerate) {
            data.insert("framerate".to_string(), Amf0Value::Number(fps as f64));
        }
        if let Some(bitrate) = video.bitrate.or(descriptor.metadata.videodatarate) {
            data.insert(
                "videodatarate".to_string(),
                Amf0Value::Number(bitrate as f64),
            );
        }
        match enhanced_fourcc(video.codec) {
            Some(fourcc) => {
                data.insert(
                    "videocodecid".to_string(),
                    Amf0Value::String(String::from_utf8_lossy(fourcc).into_owned()),
                );
            }
            None => {
                data.insert("videocodecid".to_string(), Amf0Value::Number(7.0));
            }
        }
    }
    if let Some(audio) = descriptor.audio() {
        data.insert(
            "audiosamplerate".to_string(),
            Amf0Value::Number(audio.clock_rate as f64),
        );
        data.insert(
            "audiochannels".to_string(),
            Amf0Value::Number(f64::from(audio.channels.unwrap_or(2))),
        );
        if let Some(bitrate) = audio.bitrate.or(descriptor.metadata.audiodatarate) {
            data.insert(
                "audiodatarate".to_string(),
                Amf0Value::Number(bitrate as f64),
            );
        }
        match enhanced_audio_fourcc(audio.codec) {
            Some(fourcc) => {
                data.insert(
                    "audiocodecid".to_string(),
                    Amf0Value::String(String::from_utf8_lossy(fourcc).into_owned()),
                );
            }
            None => {
                data.insert("audiocodecid".to_string(), Amf0Value::Number(10.0));
            }
        }
    }

    if data.is_empty() {
        return None;
    }

    Some(RtmpMessage {
        timestamp: 0,
        message_type_id: MSG_DATA_AMF0,
        message_stream_id: 0,
        payload: encode_values(&[
            Amf0Value::String("@setDataFrame".into()),
            Amf0Value::String("onMetaData".into()),
            Amf0Value::EcmaArray(data),
        ]),
    })
}

fn video_sequence_header(track: &TrackDescriptor) -> Vec<u8> {
    if let Some(fourcc) = enhanced_fourcc(track.codec) {
        let mut payload = Vec::with_capacity(5 + track.decoder_config.len());
        payload.push(0x80 | 0x10);
        payload.extend_from_slice(fourcc);
        payload.extend_from_slice(&track.decoder_config);
        return payload;
    }

    let mut payload = Vec::with_capacity(5 + track.decoder_config.len());
    payload.push(0x17);
    payload.push(0x00);
    payload.extend_from_slice(&[0x00, 0x00, 0x00]);
    payload.extend_from_slice(&track.decoder_config);
    payload
}

fn is_enhanced_video_codec(codec: MediaCodec) -> bool {
    matches!(codec, MediaCodec::Hevc | MediaCodec::Av1 | MediaCodec::Vp9)
}

fn supports_enhanced_video_input(codec: MediaCodec) -> bool {
    matches!(
        codec,
        MediaCodec::Avc | MediaCodec::H264 | MediaCodec::Hevc | MediaCodec::Av1 | MediaCodec::Vp9
    )
}

fn enhanced_fourcc(codec: MediaCodec) -> Option<&'static [u8; 4]> {
    match codec {
        MediaCodec::Hevc => Some(b"hvc1"),
        MediaCodec::Av1 => Some(b"av01"),
        MediaCodec::Vp9 => Some(b"vp09"),
        _ => None,
    }
}

fn media_codec_from_fourcc(fourcc: [u8; 4]) -> Option<MediaCodec> {
    match &fourcc {
        b"hvc1" | b"hev1" => Some(MediaCodec::Hevc),
        b"av01" => Some(MediaCodec::Av1),
        b"vp09" => Some(MediaCodec::Vp9),
        b"avc1" => Some(MediaCodec::Avc),
        _ => None,
    }
}

fn audio_sequence_header(track: &TrackDescriptor) -> Vec<u8> {
    if let Some(fourcc) = enhanced_audio_fourcc(track.codec) {
        let mut payload = Vec::with_capacity(5 + track.decoder_config.len());
        payload.push(0x90);
        payload.extend_from_slice(fourcc);
        payload.extend_from_slice(&track.decoder_config);
        return payload;
    }

    let mut payload = Vec::with_capacity(2 + track.decoder_config.len());
    payload.push(aac_sound_header(
        track.clock_rate,
        track.channels.unwrap_or(2),
    ));
    payload.push(0x00);
    payload.extend_from_slice(&track.decoder_config);
    payload
}

fn enhanced_audio_fourcc(codec: MediaCodec) -> Option<&'static [u8; 4]> {
    match codec {
        MediaCodec::Opus => Some(b"Opus"),
        _ => None,
    }
}

fn audio_codec_from_fourcc(fourcc: [u8; 4]) -> Option<MediaCodec> {
    match &fourcc {
        b"Opus" => Some(MediaCodec::Opus),
        _ => None,
    }
}

fn parse_opus_head(config: &[u8]) -> Option<(u32, u16)> {
    if config.len() < 19 || config.get(0..8)? != b"OpusHead" {
        return None;
    }
    let channels = u16::from(*config.get(9)?).max(1);
    let _input_rate = u32::from_le_bytes(config.get(12..16)?.try_into().ok()?);
    Some((48_000, channels))
}

fn aac_sound_header(sample_rate: u32, channels: u16) -> u8 {
    let rate_bits = if sample_rate >= 44_000 {
        0b11
    } else if sample_rate >= 22_000 {
        0b10
    } else if sample_rate >= 11_000 {
        0b01
    } else {
        0b00
    };
    let channel_bit = u8::from(channels > 1);
    (10 << 4) | (rate_bits << 2) | (1 << 1) | channel_bit
}

fn upsert_track(descriptor: &mut StreamDescriptor, track: TrackDescriptor) -> bool {
    if let Some(existing) = descriptor
        .tracks
        .iter_mut()
        .find(|existing| existing.track_id == track.track_id)
    {
        let changed = existing.codec != track.codec
            || existing.clock_rate != track.clock_rate
            || existing.channels != track.channels
            || existing.decoder_config != track.decoder_config
            || existing.width != track.width
            || existing.height != track.height
            || existing.fps != track.fps
            || existing.bitrate != track.bitrate;
        *existing = track;
        changed
    } else {
        descriptor.tracks.push(track);
        true
    }
}

fn replace_if_different<T: PartialEq>(slot: &mut Option<T>, next: Option<T>) -> bool {
    if *slot != next {
        *slot = next;
        true
    } else {
        false
    }
}

fn metadata_number(values: &HashMap<String, Amf0Value>, key: &str) -> Option<f64> {
    values.iter().find_map(|(name, value)| {
        if !name.eq_ignore_ascii_case(key) {
            return None;
        }
        match value {
            Amf0Value::Number(value) if value.is_finite() && *value >= 0.0 => Some(*value),
            _ => None,
        }
    })
}

fn first_metadata_number(values: &HashMap<String, Amf0Value>, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| metadata_number(values, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enhanced_rtmp_hevc_sequence_updates_descriptor_and_bootstrap() {
        let mut descriptor = StreamDescriptor {
            stream_id: "live/hevc".to_string(),
            ..StreamDescriptor::default()
        };
        let message = RtmpMessage {
            timestamp: 0,
            message_type_id: MSG_VIDEO,
            message_stream_id: 1,
            payload: [vec![0x90], b"hvc1".to_vec(), vec![1, 2, 3]].concat(),
        };

        assert!(update_descriptor_from_message(&mut descriptor, &message));
        let video = descriptor.video().expect("video track");
        assert_eq!(video.codec, MediaCodec::Hevc);
        assert_eq!(video.decoder_config, vec![1, 2, 3]);

        let bootstrap = bootstrap_messages(&descriptor);
        assert!(bootstrap.iter().any(
            |message| message.payload == [vec![0x90], b"hvc1".to_vec(), vec![1, 2, 3]].concat()
        ));
    }

    #[test]
    fn enhanced_rtmp_hevc_frame_round_trips() {
        let descriptor = StreamDescriptor {
            stream_id: "live/hevc".to_string(),
            tracks: vec![TrackDescriptor {
                track_id: VIDEO_TRACK_ID,
                kind: TrackKind::Video,
                codec: MediaCodec::Hevc,
                clock_rate: 90_000,
                channels: None,
                width: None,
                height: None,
                fps: None,
                bitrate: None,
                decoder_config: vec![1, 2, 3],
            }],
            ..StreamDescriptor::default()
        };
        let message = RtmpMessage {
            timestamp: 100,
            message_type_id: MSG_VIDEO,
            message_stream_id: 1,
            payload: [
                vec![0x91],
                b"hvc1".to_vec(),
                vec![0x00, 0x00, 0x21, 0xaa, 0xbb],
            ]
            .concat(),
        };

        let frame = frame_from_message(&descriptor, &message).expect("enhanced frame");
        assert_eq!(frame.dts_ms, 100);
        assert_eq!(frame.pts_ms, 133);
        assert!(frame.keyframe);
        assert_eq!(frame.payload, vec![0xaa, 0xbb]);

        let out = message_from_frame(&descriptor, &frame).expect("rtmp message");
        assert_eq!(out.timestamp, 100);
        assert_eq!(
            out.payload,
            [
                vec![0x91],
                b"hvc1".to_vec(),
                vec![0x00, 0x00, 0x21, 0xaa, 0xbb]
            ]
            .concat()
        );
    }

    #[test]
    fn enhanced_rtmp_opus_sequence_updates_descriptor_and_bootstrap() {
        let mut descriptor = StreamDescriptor {
            stream_id: "live/opus".to_string(),
            ..StreamDescriptor::default()
        };
        let mut opus_head = b"OpusHead".to_vec();
        opus_head.extend_from_slice(&[1, 2]);
        opus_head.extend_from_slice(&[0, 0]);
        opus_head.extend_from_slice(&48_000u32.to_le_bytes());
        opus_head.extend_from_slice(&[0, 0, 0]);
        let message = RtmpMessage {
            timestamp: 0,
            message_type_id: MSG_AUDIO,
            message_stream_id: 1,
            payload: [vec![0x90], b"Opus".to_vec(), opus_head.clone()].concat(),
        };

        assert!(update_descriptor_from_message(&mut descriptor, &message));
        let audio = descriptor.audio().expect("audio track");
        assert_eq!(audio.codec, MediaCodec::Opus);
        assert_eq!(audio.clock_rate, 48_000);
        assert_eq!(audio.channels, Some(2));
        assert_eq!(audio.decoder_config, opus_head);

        let bootstrap = bootstrap_messages(&descriptor);
        assert!(bootstrap.iter().any(|message| message.payload
            == [vec![0x90], b"Opus".to_vec(), audio.decoder_config.clone()].concat()));
    }

    #[test]
    fn enhanced_rtmp_opus_frame_round_trips() {
        let descriptor = StreamDescriptor {
            stream_id: "live/opus".to_string(),
            tracks: vec![TrackDescriptor {
                track_id: AUDIO_TRACK_ID,
                kind: TrackKind::Audio,
                codec: MediaCodec::Opus,
                clock_rate: 48_000,
                channels: Some(2),
                width: None,
                height: None,
                fps: None,
                bitrate: None,
                decoder_config: b"OpusHead".to_vec(),
            }],
            ..StreamDescriptor::default()
        };
        let message = RtmpMessage {
            timestamp: 200,
            message_type_id: MSG_AUDIO,
            message_stream_id: 1,
            payload: [vec![0x91], b"Opus".to_vec(), vec![0xde, 0xad]].concat(),
        };

        let frame = frame_from_message(&descriptor, &message).expect("opus frame");
        assert_eq!(frame.dts_ms, 200);
        assert_eq!(frame.pts_ms, 200);
        assert_eq!(frame.payload, vec![0xde, 0xad]);

        let out = message_from_frame(&descriptor, &frame).expect("rtmp message");
        assert_eq!(out.timestamp, 200);
        assert_eq!(
            out.payload,
            [vec![0x91], b"Opus".to_vec(), vec![0xde, 0xad]].concat()
        );
    }
}
