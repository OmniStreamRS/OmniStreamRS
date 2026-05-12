use crate::protocols::rtmp::chunk::{send_command_message, OutboundPacket};
use crate::protocols::rtmp::handle_publish::handle_unpublish_stream;
use crate::protocols::rtmp::handle_stop_playback::stop_playback;
use crate::protocols::rtmp::session_state::SessionState;
use std::net::SocketAddr;
use tokio::sync::mpsc;

pub fn close_net_stream(
    session: &mut SessionState,
    message_stream_id: u32,
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
    peer_addr: Option<SocketAddr>,
) -> anyhow::Result<()> {
    let Some(mut state) = session.streams.remove(&message_stream_id) else {
        return Ok(());
    };

    stop_playback(&mut state, Some(message_stream_id), Some(outbound_tx))?;

    if let Some(stream_id) = state.published_stream.take() {
        // Send success notification to client before unpublishing
        send_command_message::on_status(
            outbound_tx,
            message_stream_id,
            "status",
            "NetStream.Unpublish.Success",
            "Stream unpublished.",
        )?;
        handle_unpublish_stream(&stream_id, peer_addr);
    }

    Ok(())
}
