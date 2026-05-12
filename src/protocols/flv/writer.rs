use crate::media::rtmp::{bootstrap_messages, message_from_frame};
use crate::media::{EncodedFrame, StreamDescriptor};
use crate::protocols::rtmp::chunk::{RtmpMessage, MSG_AUDIO, MSG_DATA_AMF0, MSG_VIDEO};

pub const FLV_HEADER: &[u8] = b"FLV\x01\x05\0\0\0\x09\0\0\0\0";

pub fn encode_bootstrap(descriptor: &StreamDescriptor) -> Vec<Vec<u8>> {
    bootstrap_messages(descriptor)
        .iter()
        .filter_map(encode_flv_tag)
        .collect()
}

pub fn encode_frame(descriptor: &StreamDescriptor, frame: &EncodedFrame) -> Option<Vec<u8>> {
    message_from_frame(descriptor, frame).and_then(|message| encode_flv_tag(&message))
}

pub fn encode_flv_tag(message: &RtmpMessage) -> Option<Vec<u8>> {
    if !matches!(
        message.message_type_id,
        MSG_AUDIO | MSG_VIDEO | MSG_DATA_AMF0
    ) {
        return None;
    }
    let size = message.payload.len();
    if size > 0xFF_FFFF {
        return None;
    }

    let timestamp = message.timestamp;
    let mut out = Vec::with_capacity(11 + size + 4);
    out.extend_from_slice(&[
        message.message_type_id,
        ((size >> 16) & 0xFF) as u8,
        ((size >> 8) & 0xFF) as u8,
        (size & 0xFF) as u8,
        ((timestamp >> 16) & 0xFF) as u8,
        ((timestamp >> 8) & 0xFF) as u8,
        (timestamp & 0xFF) as u8,
        ((timestamp >> 24) & 0xFF) as u8,
        0,
        0,
        0,
    ]);
    out.extend_from_slice(&message.payload);
    out.extend_from_slice(&((11 + size) as u32).to_be_bytes());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::encode_flv_tag;
    use crate::protocols::rtmp::chunk::{RtmpMessage, MSG_VIDEO};

    #[test]
    fn encodes_flv_tag_header_and_previous_size() {
        let tag = encode_flv_tag(&RtmpMessage {
            timestamp: 0x01020304,
            message_type_id: MSG_VIDEO,
            message_stream_id: 0,
            payload: vec![0x17, 0x01, 0, 0, 0],
        })
        .expect("tag");

        assert_eq!(tag[0], MSG_VIDEO);
        assert_eq!(&tag[1..4], &[0, 0, 5]);
        assert_eq!(&tag[4..8], &[0x02, 0x03, 0x04, 0x01]);
        assert_eq!(&tag[tag.len() - 4..], &(16u32).to_be_bytes());
    }
}
