use super::chunk::LIVE_STREAM_ID;
use super::net_stream_state::NetStreamState;
use std::collections::HashMap;

/// Per-client RTMP session state.
#[derive(Debug)]
pub struct SessionState {
    pub app: Option<String>,
    pub next_stream_id: u32,
    pub streams: HashMap<u32, NetStreamState>,
}
impl Default for SessionState {
    fn default() -> Self {
        Self {
            app: None,
            next_stream_id: LIVE_STREAM_ID,
            streams: HashMap::new(),
        }
    }
}
