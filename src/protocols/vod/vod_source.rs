use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct VodSource {
    pub stream_id: String,
    pub path: PathBuf,
    pub duration_ms: Option<u32>,
    pub media_info: Option<crate::core::registry::MediaInfo>,
}
