#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlaybackKind {
    Audio,
    Video,
    #[default]
    Live,
    Vod,
    Custom,
}
