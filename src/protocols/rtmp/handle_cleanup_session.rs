use crate::protocols::rtmp::handle_publish::handle_unpublish_stream;
use crate::protocols::rtmp::handle_stop_playback::stop_playback;
use crate::protocols::rtmp::session_state::SessionState;
use std::net::SocketAddr;

pub fn cleanup_session(session: SessionState, peer_addr: Option<SocketAddr>) -> anyhow::Result<()> {
    // The TCP connection is already gone here, so cleanup only touches server
    // state and webhook counters without sending client-facing RTMP responses.
    for (_, mut state) in session.streams {
        stop_playback(&mut state, None, None)?;
        if let Some(stream_id) = state.published_stream.take() {
            handle_unpublish_stream(&stream_id, peer_addr);
        }
    }
    Ok(())
}
