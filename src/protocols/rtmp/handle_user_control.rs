use crate::protocols::rtmp::chunk::{
    send_control_message, OutboundPacket, USER_CONTROL_PING_REQUEST, USER_CONTROL_SET_BUFFER_LENGTH,
};
use crate::protocols::rtmp::session_state::SessionState;
use tokio::sync::mpsc;

pub fn handle_user_control(
    payload: &[u8],
    session: &mut SessionState,
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
) -> anyhow::Result<()> {
    if payload.len() < 6 {
        return Ok(());
    }

    let event_type = u16::from_be_bytes([payload[0], payload[1]]);
    let value = u32::from_be_bytes([payload[2], payload[3], payload[4], payload[5]]);

    match event_type {
        USER_CONTROL_PING_REQUEST => {
            send_control_message::ping_response(outbound_tx, value)?;
        }
        USER_CONTROL_SET_BUFFER_LENGTH if payload.len() >= 10 => {
            let buffer_length_ms =
                u32::from_be_bytes([payload[6], payload[7], payload[8], payload[9]]);
            session
                .streams
                .entry(value)
                .or_default()
                .control
                .write()
                .buffer_length_ms = buffer_length_ms;
        }
        _ => {}
    }

    Ok(())
}
