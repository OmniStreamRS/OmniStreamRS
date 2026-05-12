use super::amf0::{encode_values, Amf0Value};
use anyhow::{anyhow, Context};
use byteorder::{LittleEndian, ReadBytesExt};
use std::collections::HashMap;
use std::io::Cursor;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;

/// Default chunk size for receiving RTMP messages
/// Smaller chunks (128) improve latency but increase CPU overhead
/// Larger chunks reduce overhead but increase buffering
pub const DEFAULT_CHUNK_SIZE: usize = 128;

/// Default chunk size for sending RTMP messages
/// Adjust for your network: 4096 is good for 1Gbps+, reduce for slower links
/// Larger size reduces syscalls, smaller size reduces latency
pub const DEFAULT_OUT_CHUNK_SIZE: usize = 4096;
pub const DEFAULT_ACK_WINDOW: u32 = 5_000_000;
pub const LIVE_STREAM_ID: u32 = 1;

pub const MSG_SET_CHUNK_SIZE: u8 = 1;
pub const MSG_ACKNOWLEDGEMENT: u8 = 3;
pub const MSG_USER_CONTROL: u8 = 4;
pub const MSG_WINDOW_ACK_SIZE: u8 = 5;
pub const MSG_SET_PEER_BANDWIDTH: u8 = 6;
pub const MSG_AUDIO: u8 = 8;
pub const MSG_VIDEO: u8 = 9;
pub const MSG_DATA_AMF3: u8 = 15;
pub const MSG_COMMAND_AMF3: u8 = 17;
pub const MSG_DATA_AMF0: u8 = 18;
pub const MSG_COMMAND_AMF0: u8 = 20;

const USER_CONTROL_STREAM_BEGIN: u16 = 0;
pub const USER_CONTROL_STREAM_EOF: u16 = 1;
pub const USER_CONTROL_STREAM_DRY: u16 = 2;
pub const USER_CONTROL_SET_BUFFER_LENGTH: u16 = 3;
pub const USER_CONTROL_STREAM_IS_RECORDED: u16 = 4;
pub const USER_CONTROL_PING_REQUEST: u16 = 6;
pub const USER_CONTROL_PING_RESPONSE: u16 = 7;

#[derive(Clone, Debug, PartialEq)]
pub struct RtmpMessage {
    pub timestamp: u32,
    pub message_type_id: u8,
    pub message_stream_id: u32,
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct OutboundPacket {
    pub chunk_stream_id: u32,
    pub timestamp: u32,
    pub message_type_id: u8,
    pub message_stream_id: u32,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone)]
struct ChunkHeader {
    timestamp: u32,
    timestamp_delta: u32,
    message_length: u32,
    message_type_id: u8,
    message_stream_id: u32,
}

#[derive(Debug, Default)]
struct ChunkStreamState {
    header: Option<ChunkHeader>,
    buffer: Vec<u8>,
}

#[derive(Debug)]
pub struct ChunkReader {
    reader: OwnedReadHalf,
    in_chunk_size: usize,
    acknowledgement_window: u32,
    bytes_received: u32,
    bytes_since_last_ack: u32,
    bytes_acked: u32,
    chunk_streams: HashMap<u32, ChunkStreamState>,
}

impl ChunkReader {
    pub fn new(reader: OwnedReadHalf) -> Self {
        Self {
            reader,
            in_chunk_size: DEFAULT_CHUNK_SIZE,
            acknowledgement_window: DEFAULT_ACK_WINDOW,
            bytes_received: 0,
            bytes_since_last_ack: 0,
            bytes_acked: 0,
            chunk_streams: HashMap::new(),
        }
    }

    #[inline]
    pub fn set_in_chunk_size(&mut self, size: usize) {
        self.in_chunk_size = size.max(1);
    }

    #[inline]
    pub fn set_acknowledgement_window(&mut self, size: u32) {
        self.acknowledgement_window = size.max(1);
    }

    /// Check if acknowledgement is due without modifying state
    #[inline]
    pub fn should_send_ack(&self) -> bool {
        self.bytes_since_last_ack >= self.acknowledgement_window
    }

    /// Add received bytes to acknowledgement counter (incremental tracking)
    /// Uses modulo arithmetic to keep counter bounded
    #[inline]
    pub fn add_received_bytes(&mut self, count: u32) {
        self.bytes_received = self.bytes_received.wrapping_add(count);
        self.bytes_since_last_ack = self.bytes_since_last_ack.saturating_add(count);
    }

    #[inline]
    pub fn take_acknowledgement_due(&mut self) -> Option<u32> {
        if self.should_send_ack() {
            self.bytes_acked = self.bytes_received;
            self.bytes_since_last_ack %= self.acknowledgement_window;
            Some(self.bytes_received)
        } else {
            None
        }
    }

    pub async fn read_message(&mut self) -> anyhow::Result<Option<RtmpMessage>> {
        loop {
            let (fmt, chunk_stream_id) = match self.read_basic_header().await? {
                Some(value) => value,
                None => return Ok(None),
            };

            let previous_header = self
                .chunk_streams
                .get(&chunk_stream_id)
                .and_then(|state| state.header.clone());
            let existing_len = self
                .chunk_streams
                .get(&chunk_stream_id)
                .map(|state| state.buffer.len())
                .unwrap_or(0);
            let continuation = previous_header
                .as_ref()
                .map(|header| existing_len > 0 && existing_len < header.message_length as usize)
                .unwrap_or(false);

            let header = match fmt {
                0 => self.read_type_0_header().await?,
                1 => {
                    let previous = previous_header
                        .clone()
                        .context("missing type1 base header")?;
                    self.read_type_1_header(previous).await?
                }
                2 => {
                    let previous = previous_header
                        .clone()
                        .context("missing type2 base header")?;
                    self.read_type_2_header(previous).await?
                }
                3 => {
                    let previous = previous_header.context("missing type3 base header")?;
                    if continuation {
                        previous
                    } else {
                        ChunkHeader {
                            timestamp: previous.timestamp.saturating_add(previous.timestamp_delta),
                            ..previous
                        }
                    }
                }
                _ => unreachable!(),
            };

            let mut chunk = {
                let remaining = header.message_length as usize - existing_len;
                let to_read = remaining.min(self.in_chunk_size);
                let mut chunk = vec![0u8; to_read];
                self.read_exact_counted(&mut chunk).await?;
                chunk
            };

            let state = self.chunk_streams.entry(chunk_stream_id).or_default();
            if !continuation {
                state.buffer.clear();
            }
            state.header = Some(header.clone());
            state.buffer.append(&mut chunk);

            if state.buffer.len() == header.message_length as usize {
                let payload = std::mem::take(&mut state.buffer);
                return Ok(Some(RtmpMessage {
                    timestamp: header.timestamp,
                    message_type_id: header.message_type_id,
                    message_stream_id: header.message_stream_id,
                    payload,
                }));
            }
        }
    }

    async fn read_basic_header(&mut self) -> anyhow::Result<Option<(u8, u32)>> {
        let mut first = [0u8; 1];
        match self.reader.read_exact(&mut first).await {
            Ok(_) => self.add_received_bytes(1),
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(error.into()),
        }

        let fmt = first[0] >> 6;
        let marker = first[0] & 0x3F;
        let chunk_stream_id = match marker {
            0 => {
                let mut ext = [0u8; 1];
                self.read_exact_counted(&mut ext).await?;
                64 + ext[0] as u32
            }
            1 => {
                let mut ext = [0u8; 2];
                self.read_exact_counted(&mut ext).await?;
                64 + ext[0] as u32 + ((ext[1] as u32) << 8)
            }
            value => value as u32,
        };

        Ok(Some((fmt, chunk_stream_id)))
    }

    async fn read_type_0_header(&mut self) -> anyhow::Result<ChunkHeader> {
        let mut header = [0u8; 11];
        self.read_exact_counted(&mut header).await?;
        let timestamp = read_u24(&header[0..3]);
        let message_length = read_u24(&header[3..6]);
        let message_type_id = header[6];
        let message_stream_id =
            ReadBytesExt::read_u32::<LittleEndian>(&mut Cursor::new(&header[7..11]))
                .context("stream id")?;

        let timestamp = if timestamp == 0x00FF_FFFF {
            let mut ext = [0u8; 4];
            self.read_exact_counted(&mut ext).await?;
            u32::from_be_bytes(ext)
        } else {
            timestamp
        };

        Ok(ChunkHeader {
            timestamp,
            timestamp_delta: 0,
            message_length,
            message_type_id,
            message_stream_id,
        })
    }

    async fn read_type_1_header(&mut self, previous: ChunkHeader) -> anyhow::Result<ChunkHeader> {
        let mut header = [0u8; 7];
        self.read_exact_counted(&mut header).await?;
        let delta = read_u24(&header[0..3]);
        let message_length = read_u24(&header[3..6]);
        let message_type_id = header[6];
        let timestamp_delta = if delta == 0x00FF_FFFF {
            let mut ext = [0u8; 4];
            self.read_exact_counted(&mut ext).await?;
            u32::from_be_bytes(ext)
        } else {
            delta
        };

        Ok(ChunkHeader {
            timestamp: previous.timestamp.saturating_add(timestamp_delta),
            timestamp_delta,
            message_length,
            message_type_id,
            message_stream_id: previous.message_stream_id,
        })
    }

    async fn read_type_2_header(&mut self, previous: ChunkHeader) -> anyhow::Result<ChunkHeader> {
        let mut header = [0u8; 3];
        self.read_exact_counted(&mut header).await?;
        let delta = read_u24(&header[0..3]);
        let timestamp_delta = if delta == 0x00FF_FFFF {
            let mut ext = [0u8; 4];
            self.read_exact_counted(&mut ext).await?;
            u32::from_be_bytes(ext)
        } else {
            delta
        };

        Ok(ChunkHeader {
            timestamp: previous.timestamp.saturating_add(timestamp_delta),
            timestamp_delta,
            message_length: previous.message_length,
            message_type_id: previous.message_type_id,
            message_stream_id: previous.message_stream_id,
        })
    }

    async fn read_exact_counted(&mut self, buf: &mut [u8]) -> anyhow::Result<()> {
        self.reader.read_exact(buf).await?;
        self.add_received_bytes(buf.len() as u32);
        Ok(())
    }
}

pub async fn writer_task(
    mut writer: OwnedWriteHalf,
    mut rx: mpsc::UnboundedReceiver<OutboundPacket>,
) -> anyhow::Result<()> {
    let mut out_chunk_size = DEFAULT_OUT_CHUNK_SIZE;
    while let Some(packet) = rx.recv().await {
        write_message(&mut writer, &packet, out_chunk_size).await?;
        if packet.message_type_id == MSG_SET_CHUNK_SIZE {
            out_chunk_size = read_media_message::chunk_size(&packet.payload)
                .unwrap_or(DEFAULT_OUT_CHUNK_SIZE as u32) as usize;
        }
    }
    Ok(())
}

pub fn send_media_message(
    tx: &mpsc::UnboundedSender<OutboundPacket>,
    message: RtmpMessage,
    message_stream_id: u32,
) -> anyhow::Result<()> {
    let chunk_stream_id = match message.message_type_id {
        MSG_AUDIO => 4,
        MSG_VIDEO => 6,
        _ => 5,
    };
    send_packet(
        tx,
        OutboundPacket {
            chunk_stream_id,
            timestamp: message.timestamp,
            message_type_id: message.message_type_id,
            message_stream_id,
            payload: message.payload,
        },
    )
}

pub fn send_set_chunk_size(
    tx: &mpsc::UnboundedSender<OutboundPacket>,
    size: u32,
) -> anyhow::Result<()> {
    send_control_message::raw(tx, MSG_SET_CHUNK_SIZE, size.to_be_bytes().to_vec())
}

pub fn send_acknowledgement(
    tx: &mpsc::UnboundedSender<OutboundPacket>,
    sequence: u32,
) -> anyhow::Result<()> {
    send_control_message::raw(tx, MSG_ACKNOWLEDGEMENT, sequence.to_be_bytes().to_vec())
}

pub mod send_data_message {
    use super::*;

    pub fn raw(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        message_stream_id: u32,
        payload: Vec<u8>,
    ) -> anyhow::Result<()> {
        send_packet(
            tx,
            OutboundPacket {
                chunk_stream_id: 5,
                timestamp: 0,
                message_type_id: MSG_DATA_AMF0,
                message_stream_id,
                payload,
            },
        )
    }

    pub fn sample_access(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        message_stream_id: u32,
        audio_allowed: bool,
        video_allowed: bool,
    ) -> anyhow::Result<()> {
        raw(
            tx,
            message_stream_id,
            encode_values(&[
                Amf0Value::String("|RtmpSampleAccess".into()),
                Amf0Value::Boolean(audio_allowed),
                Amf0Value::Boolean(video_allowed),
            ]),
        )
    }
}

pub mod send_control_message {
    use super::*;

    pub fn raw(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        message_type_id: u8,
        payload: Vec<u8>,
    ) -> anyhow::Result<()> {
        send_packet(
            tx,
            OutboundPacket {
                chunk_stream_id: 2,
                timestamp: 0,
                message_type_id,
                message_stream_id: 0,
                payload,
            },
        )
    }

    pub fn window_ack_size(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        size: u32,
    ) -> anyhow::Result<()> {
        raw(tx, MSG_WINDOW_ACK_SIZE, size.to_be_bytes().to_vec())
    }

    pub fn set_peer_bandwidth(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        size: u32,
        limit_type: u8,
    ) -> anyhow::Result<()> {
        let mut payload = size.to_be_bytes().to_vec();
        payload.push(limit_type);
        raw(tx, MSG_SET_PEER_BANDWIDTH, payload)
    }

    pub fn stream_begin(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        stream_id: u32,
    ) -> anyhow::Result<()> {
        let mut payload = USER_CONTROL_STREAM_BEGIN.to_be_bytes().to_vec();
        payload.extend_from_slice(&stream_id.to_be_bytes());
        raw(tx, MSG_USER_CONTROL, payload)
    }

    pub fn stream_eof(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        stream_id: u32,
    ) -> anyhow::Result<()> {
        let mut payload = USER_CONTROL_STREAM_EOF.to_be_bytes().to_vec();
        payload.extend_from_slice(&stream_id.to_be_bytes());
        raw(tx, MSG_USER_CONTROL, payload)
    }

    pub fn stream_dry(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        stream_id: u32,
    ) -> anyhow::Result<()> {
        let mut payload = USER_CONTROL_STREAM_DRY.to_be_bytes().to_vec();
        payload.extend_from_slice(&stream_id.to_be_bytes());
        raw(tx, MSG_USER_CONTROL, payload)
    }

    pub fn stream_is_recorded(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        stream_id: u32,
    ) -> anyhow::Result<()> {
        let mut payload = USER_CONTROL_STREAM_IS_RECORDED.to_be_bytes().to_vec();
        payload.extend_from_slice(&stream_id.to_be_bytes());
        raw(tx, MSG_USER_CONTROL, payload)
    }

    pub fn ping_response(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        timestamp: u32,
    ) -> anyhow::Result<()> {
        let mut payload = USER_CONTROL_PING_RESPONSE.to_be_bytes().to_vec();
        payload.extend_from_slice(&timestamp.to_be_bytes());
        raw(tx, MSG_USER_CONTROL, payload)
    }
}

pub mod send_command_message {
    use super::*;

    pub fn raw(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        message_stream_id: u32,
        payload: Vec<u8>,
    ) -> anyhow::Result<()> {
        send_packet(
            tx,
            OutboundPacket {
                chunk_stream_id: 3,
                timestamp: 0,
                message_type_id: MSG_COMMAND_AMF0,
                message_stream_id,
                payload,
            },
        )
    }

    pub fn connect_success(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        transaction_id: f64,
    ) -> anyhow::Result<()> {
        raw(
            tx,
            0,
            encode_values(&[
                Amf0Value::String("_result".into()),
                Amf0Value::Number(transaction_id),
                Amf0Value::Object(HashMap::from([
                    ("fmsVer".into(), Amf0Value::String("FMS/3,5,7,7009".into())),
                    ("capabilities".into(), Amf0Value::Number(31.0)),
                ])),
                Amf0Value::Object(HashMap::from([
                    ("level".into(), Amf0Value::String("status".into())),
                    (
                        "code".into(),
                        Amf0Value::String("NetConnection.Connect.Success".into()),
                    ),
                    (
                        "description".into(),
                        Amf0Value::String("Connection succeeded.".into()),
                    ),
                    ("objectEncoding".into(), Amf0Value::Number(0.0)),
                    (
                        "videoFourCcInfoMap".into(),
                        Amf0Value::Object(HashMap::from([
                            ("hvc1".into(), Amf0Value::Number(4.0)),
                            ("av01".into(), Amf0Value::Number(4.0)),
                            ("vp09".into(), Amf0Value::Number(4.0)),
                        ])),
                    ),
                    (
                        "audioFourCcInfoMap".into(),
                        Amf0Value::Object(HashMap::from([("Opus".into(), Amf0Value::Number(4.0))])),
                    ),
                ])),
            ]),
        )
    }

    pub fn on_bw_done(tx: &mpsc::UnboundedSender<OutboundPacket>) -> anyhow::Result<()> {
        raw(
            tx,
            0,
            encode_values(&[
                Amf0Value::String("onBWDone".into()),
                Amf0Value::Number(0.0),
                Amf0Value::Null,
                Amf0Value::Number(8192.0),
            ]),
        )
    }

    pub fn simple_result(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        transaction_id: f64,
    ) -> anyhow::Result<()> {
        raw(
            tx,
            0,
            encode_values(&[
                Amf0Value::String("_result".into()),
                Amf0Value::Number(transaction_id),
                Amf0Value::Null,
                Amf0Value::Null,
            ]),
        )
    }

    pub fn create_stream_success(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        transaction_id: f64,
        stream_id: f64,
    ) -> anyhow::Result<()> {
        raw(
            tx,
            0,
            encode_values(&[
                Amf0Value::String("_result".into()),
                Amf0Value::Number(transaction_id),
                Amf0Value::Null,
                Amf0Value::Number(stream_id),
            ]),
        )
    }

    pub fn on_status(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        message_stream_id: u32,
        level: &str,
        code: &str,
        description: &str,
    ) -> anyhow::Result<()> {
        raw(
            tx,
            message_stream_id,
            encode_values(&[
                Amf0Value::String("onStatus".into()),
                Amf0Value::Number(0.0),
                Amf0Value::Null,
                Amf0Value::Object(HashMap::from([
                    ("level".into(), Amf0Value::String(level.into())),
                    ("code".into(), Amf0Value::String(code.into())),
                    ("description".into(), Amf0Value::String(description.into())),
                ])),
            ]),
        )
    }

    pub fn error(
        tx: &mpsc::UnboundedSender<OutboundPacket>,
        transaction_id: f64,
        description: &str,
    ) -> anyhow::Result<()> {
        raw(
            tx,
            0,
            encode_values(&[
                Amf0Value::String("_error".into()),
                Amf0Value::Number(transaction_id),
                Amf0Value::Null,
                Amf0Value::Object(HashMap::from([(
                    "description".into(),
                    Amf0Value::String(description.into()),
                )])),
            ]),
        )
    }
}

pub mod read_media_message {
    use super::{Cursor, RtmpMessage, MSG_DATA_AMF0, MSG_DATA_AMF3};
    use byteorder::{BigEndian, ReadBytesExt};

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct VideoInfo {
        pub width: Option<u32>,
        pub height: Option<u32>,
        pub fps: Option<u32>,
        pub bitrate: Option<u32>,
    }

    pub fn normalize(message: RtmpMessage) -> RtmpMessage {
        match message.message_type_id {
            MSG_DATA_AMF3 if !message.payload.is_empty() && message.payload[0] == 0 => {
                RtmpMessage {
                    message_type_id: MSG_DATA_AMF0,
                    payload: message.payload[1..].to_vec(),
                    ..message
                }
            }
            _ => message,
        }
    }

    pub fn chunk_size(payload: &[u8]) -> Option<u32> {
        if payload.len() < 4 {
            return None;
        }
        Cursor::new(payload).read_u32::<BigEndian>().ok()
    }

    pub fn is_video_sequence_header(payload: &[u8]) -> bool {
        if is_enhanced_video(payload) {
            return enhanced_video_packet_type(payload) == Some(0);
        }
        payload.len() >= 2 && matches!(payload[0] & 0x0F, 7 | 12) && payload[1] == 0
    }

    pub fn is_audio_sequence_header(payload: &[u8]) -> bool {
        if is_enhanced_audio(payload) {
            return enhanced_audio_packet_type(payload) == Some(0);
        }
        payload.len() >= 2 && matches!(payload[0] >> 4, 10 | 13) && payload[1] == 0
    }

    pub fn is_keyframe(payload: &[u8]) -> bool {
        if is_enhanced_video(payload) {
            return enhanced_video_frame_type(payload) == Some(1);
        }
        payload.first().map(|byte| byte >> 4 == 1).unwrap_or(false)
    }

    pub fn audio_sample_rate(payload: &[u8]) -> Option<u32> {
        if payload.is_empty() {
            return None;
        }
        match (payload[0] >> 2) & 0x03 {
            0 => Some(5512),
            1 => Some(11025),
            2 => Some(22050),
            3 => Some(44100),
            _ => None,
        }
    }

    pub fn audio_codec_id(payload: &[u8]) -> Option<u8> {
        payload.first().map(|byte| byte >> 4)
    }

    pub fn is_enhanced_audio(payload: &[u8]) -> bool {
        payload.first().is_some_and(|byte| byte >> 4 == 9)
    }

    pub fn enhanced_audio_packet_type(payload: &[u8]) -> Option<u8> {
        is_enhanced_audio(payload).then_some(payload.first()? & 0x0f)
    }

    pub fn enhanced_audio_fourcc(payload: &[u8]) -> Option<[u8; 4]> {
        if !is_enhanced_audio(payload) || payload.len() < 5 {
            return None;
        }
        Some([payload[1], payload[2], payload[3], payload[4]])
    }

    pub fn enhanced_audio_payload_offset(payload: &[u8]) -> Option<usize> {
        match enhanced_audio_packet_type(payload)? {
            0 | 1 | 2 | 4 => (payload.len() >= 5).then_some(5),
            _ => None,
        }
    }

    pub fn video_codec_id(payload: &[u8]) -> Option<u8> {
        payload.first().map(|byte| byte & 0x0F)
    }

    pub fn is_enhanced_video(payload: &[u8]) -> bool {
        payload.first().is_some_and(|byte| byte & 0x80 != 0)
    }

    pub fn enhanced_video_packet_type(payload: &[u8]) -> Option<u8> {
        is_enhanced_video(payload).then_some(payload.first()? & 0x0f)
    }

    pub fn enhanced_video_frame_type(payload: &[u8]) -> Option<u8> {
        is_enhanced_video(payload).then_some((payload.first()? >> 4) & 0x07)
    }

    pub fn enhanced_video_fourcc(payload: &[u8]) -> Option<[u8; 4]> {
        if !is_enhanced_video(payload) || payload.len() < 5 {
            return None;
        }
        Some([payload[1], payload[2], payload[3], payload[4]])
    }

    pub fn enhanced_video_payload_offset(payload: &[u8]) -> Option<usize> {
        match enhanced_video_packet_type(payload)? {
            0 | 2 | 3 | 4 => (payload.len() >= 5).then_some(5),
            1 => (payload.len() >= 8).then_some(8),
            _ => None,
        }
    }

    pub fn video_info(payload: &[u8]) -> Option<VideoInfo> {
        if !is_video_sequence_header(payload) || video_codec_id(payload)? != 7 {
            return None;
        }
        parse_avc_sequence_header(payload.get(5..)?)
    }

    fn parse_avc_sequence_header(config: &[u8]) -> Option<VideoInfo> {
        if config.len() < 7 || config[0] != 1 {
            return None;
        }
        let mut offset = 5usize;
        let sps_count = usize::from(*config.get(offset)? & 0x1f);
        offset += 1;
        for _ in 0..sps_count {
            let size = read_be_u16(config.get(offset..offset + 2)?)? as usize;
            offset += 2;
            let sps = config.get(offset..offset + size)?;
            if let Some(info) = parse_h264_sps(sps) {
                return Some(info);
            }
            offset += size;
        }
        None
    }

    fn parse_h264_sps(sps: &[u8]) -> Option<VideoInfo> {
        let rbsp = rbsp_from_ebsp(sps);
        let mut bits = BitReader::new(&rbsp);
        let nal_header = bits.read_bits(8)?;
        if nal_header & 0x1f != 7 {
            return None;
        }

        let profile_idc = bits.read_bits(8)?;
        bits.read_bits(8)?;
        bits.read_bits(8)?;
        bits.read_ue()?;

        let mut chroma_format_idc = 1;
        let mut separate_colour_plane_flag = false;
        if matches!(
            profile_idc,
            100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
        ) {
            chroma_format_idc = bits.read_ue()?;
            if chroma_format_idc == 3 {
                separate_colour_plane_flag = bits.read_bool()?;
            }
            bits.read_ue()?;
            bits.read_ue()?;
            bits.read_bool()?;
            if bits.read_bool()? {
                let scaling_list_count = if chroma_format_idc != 3 { 8 } else { 12 };
                for index in 0..scaling_list_count {
                    if bits.read_bool()? {
                        skip_scaling_list(&mut bits, if index < 6 { 16 } else { 64 })?;
                    }
                }
            }
        }

        bits.read_ue()?;
        let pic_order_cnt_type = bits.read_ue()?;
        if pic_order_cnt_type == 0 {
            bits.read_ue()?;
        } else if pic_order_cnt_type == 1 {
            bits.read_bool()?;
            bits.read_se()?;
            bits.read_se()?;
            let cycle = bits.read_ue()?;
            for _ in 0..cycle {
                bits.read_se()?;
            }
        }

        bits.read_ue()?;
        bits.read_bool()?;
        let pic_width_in_mbs_minus1 = bits.read_ue()?;
        let pic_height_in_map_units_minus1 = bits.read_ue()?;
        let frame_mbs_only_flag = bits.read_bool()?;
        if !frame_mbs_only_flag {
            bits.read_bool()?;
        }
        bits.read_bool()?;

        let mut crop_left = 0;
        let mut crop_right = 0;
        let mut crop_top = 0;
        let mut crop_bottom = 0;
        if bits.read_bool()? {
            crop_left = bits.read_ue()?;
            crop_right = bits.read_ue()?;
            crop_top = bits.read_ue()?;
            crop_bottom = bits.read_ue()?;
        }

        let mut info = VideoInfo::default();
        let width = (pic_width_in_mbs_minus1 + 1) * 16;
        let height =
            (2 - u32::from(frame_mbs_only_flag)) * (pic_height_in_map_units_minus1 + 1) * 16;
        let (crop_unit_x, crop_unit_y) = h264_crop_units(
            chroma_format_idc,
            separate_colour_plane_flag,
            frame_mbs_only_flag,
        );
        info.width = Some(width.saturating_sub((crop_left + crop_right) * crop_unit_x));
        info.height = Some(height.saturating_sub((crop_top + crop_bottom) * crop_unit_y));

        if bits.read_bool().unwrap_or(false) {
            parse_vui_parameters(&mut bits, &mut info);
        }
        Some(info)
    }

    fn parse_vui_parameters(bits: &mut BitReader<'_>, info: &mut VideoInfo) -> Option<()> {
        if bits.read_bool()? {
            let aspect_ratio_idc = bits.read_bits(8)?;
            if aspect_ratio_idc == 255 {
                bits.read_bits(16)?;
                bits.read_bits(16)?;
            }
        }
        if bits.read_bool()? {
            bits.read_bool()?;
        }
        if bits.read_bool()? {
            bits.read_bits(3)?;
            bits.read_bool()?;
            if bits.read_bool()? {
                bits.read_bits(24)?;
            }
        }
        if bits.read_bool()? {
            bits.read_ue()?;
            bits.read_ue()?;
        }
        if bits.read_bool()? {
            let num_units_in_tick = bits.read_bits(32)?;
            let time_scale = bits.read_bits(32)?;
            bits.read_bool()?;
            if num_units_in_tick > 0 {
                info.fps = Some(
                    ((time_scale as f64 / (2.0 * num_units_in_tick as f64)).round() as u32).max(1),
                );
            }
        }
        if bits.read_bool()? {
            info.bitrate = parse_hrd_bitrate(bits);
        }
        if bits.read_bool()? {
            let _ = parse_hrd_bitrate(bits);
        }
        Some(())
    }

    fn parse_hrd_bitrate(bits: &mut BitReader<'_>) -> Option<u32> {
        let cpb_cnt_minus1 = bits.read_ue()?;
        let bit_rate_scale = bits.read_bits(4)?;
        bits.read_bits(4)?;
        let mut first_bitrate = None;
        for index in 0..=cpb_cnt_minus1 {
            let bit_rate_value_minus1 = bits.read_ue()?;
            bits.read_ue()?;
            bits.read_bool()?;
            if index == 0 {
                let bits_per_second = u64::from(bit_rate_value_minus1 + 1) << (6 + bit_rate_scale);
                first_bitrate = Some((bits_per_second / 1000).min(u64::from(u32::MAX)) as u32);
            }
        }
        bits.read_bits(5)?;
        bits.read_bits(5)?;
        bits.read_bits(5)?;
        bits.read_bits(5)?;
        first_bitrate
    }

    fn h264_crop_units(
        chroma_format_idc: u32,
        separate_colour_plane_flag: bool,
        frame_mbs_only_flag: bool,
    ) -> (u32, u32) {
        if chroma_format_idc == 0 || separate_colour_plane_flag {
            return (1, 2 - u32::from(frame_mbs_only_flag));
        }
        let sub_width_c = if chroma_format_idc == 3 { 1 } else { 2 };
        let sub_height_c = if chroma_format_idc == 1 { 2 } else { 1 };
        (
            sub_width_c,
            sub_height_c * (2 - u32::from(frame_mbs_only_flag)),
        )
    }

    fn skip_scaling_list(bits: &mut BitReader<'_>, size: usize) -> Option<()> {
        let mut last_scale = 8i32;
        let mut next_scale = 8i32;
        for _ in 0..size {
            if next_scale != 0 {
                let delta_scale = bits.read_se()?;
                next_scale = (last_scale + delta_scale + 256) % 256;
            }
            last_scale = if next_scale == 0 {
                last_scale
            } else {
                next_scale
            };
        }
        Some(())
    }

    fn rbsp_from_ebsp(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        let mut zero_count = 0;
        for &byte in data {
            if zero_count >= 2 && byte == 0x03 {
                zero_count = 0;
                continue;
            }
            out.push(byte);
            zero_count = if byte == 0 { zero_count + 1 } else { 0 };
        }
        out
    }

    fn read_be_u16(bytes: &[u8]) -> Option<u16> {
        Some(u16::from_be_bytes([*bytes.first()?, *bytes.get(1)?]))
    }

    struct BitReader<'a> {
        data: &'a [u8],
        bit_pos: usize,
    }

    impl<'a> BitReader<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self { data, bit_pos: 0 }
        }

        fn read_bool(&mut self) -> Option<bool> {
            Some(self.read_bits(1)? != 0)
        }

        fn read_bits(&mut self, count: usize) -> Option<u32> {
            if count > 32 || self.bit_pos + count > self.data.len() * 8 {
                return None;
            }
            let mut value = 0u32;
            for _ in 0..count {
                let byte = self.data[self.bit_pos / 8];
                let bit = (byte >> (7 - (self.bit_pos % 8))) & 1;
                value = (value << 1) | u32::from(bit);
                self.bit_pos += 1;
            }
            Some(value)
        }

        fn read_ue(&mut self) -> Option<u32> {
            let mut zeros = 0usize;
            while !self.read_bool()? {
                zeros += 1;
                if zeros > 31 {
                    return None;
                }
            }
            let suffix = if zeros == 0 {
                0
            } else {
                self.read_bits(zeros)?
            };
            Some((1u32 << zeros) - 1 + suffix)
        }

        fn read_se(&mut self) -> Option<i32> {
            let value = self.read_ue()? as i32;
            Some(if value % 2 == 0 {
                -(value / 2)
            } else {
                (value + 1) / 2
            })
        }
    }
}

fn send_packet(
    tx: &mpsc::UnboundedSender<OutboundPacket>,
    packet: OutboundPacket,
) -> anyhow::Result<()> {
    tx.send(packet)
        .map_err(|_| anyhow!("failed to enqueue RTMP packet"))
}

async fn write_message(
    writer: &mut OwnedWriteHalf,
    packet: &OutboundPacket,
    chunk_size: usize,
) -> anyhow::Result<()> {
    let mut remaining = packet.payload.as_slice();
    let timestamp = packet.timestamp;
    let timestamp_marker = timestamp.min(0x00FF_FFFF);
    let extended_timestamp = timestamp >= 0x00FF_FFFF;
    let mut first = true;

    while !remaining.is_empty() {
        let take = remaining.len().min(chunk_size.max(1));
        let chunk = &remaining[..take];
        if first {
            write_basic_header(writer, 0, packet.chunk_stream_id).await?;
            write_u24(writer, timestamp_marker).await?;
            write_u24(writer, packet.payload.len() as u32).await?;
            writer.write_all(&[packet.message_type_id]).await?;
            writer
                .write_all(&packet.message_stream_id.to_le_bytes())
                .await?;
            if extended_timestamp {
                writer.write_all(&timestamp.to_be_bytes()).await?;
            }
            first = false;
        } else {
            write_basic_header(writer, 3, packet.chunk_stream_id).await?;
            if extended_timestamp {
                writer.write_all(&timestamp.to_be_bytes()).await?;
            }
        }

        writer.write_all(chunk).await?;
        remaining = &remaining[take..];
    }

    writer.flush().await?;
    Ok(())
}

async fn write_basic_header(
    writer: &mut OwnedWriteHalf,
    fmt: u8,
    chunk_stream_id: u32,
) -> anyhow::Result<()> {
    if (2..=63).contains(&chunk_stream_id) {
        writer
            .write_all(&[((fmt << 6) | (chunk_stream_id as u8 & 0x3F))])
            .await?;
    } else if (64..=319).contains(&chunk_stream_id) {
        writer.write_all(&[(fmt << 6)]).await?;
        writer.write_all(&[(chunk_stream_id - 64) as u8]).await?;
    } else {
        let value = chunk_stream_id - 64;
        writer.write_all(&[((fmt << 6) | 1)]).await?;
        writer
            .write_all(&[(value & 0xFF) as u8, ((value >> 8) & 0xFF) as u8])
            .await?;
    }
    Ok(())
}

async fn write_u24(writer: &mut OwnedWriteHalf, value: u32) -> anyhow::Result<()> {
    let bytes = [
        ((value >> 16) & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        (value & 0xFF) as u8,
    ];
    writer.write_all(&bytes).await?;
    Ok(())
}

fn read_u24(buf: &[u8]) -> u32 {
    ((buf[0] as u32) << 16) | ((buf[1] as u32) << 8) | buf[2] as u32
}
