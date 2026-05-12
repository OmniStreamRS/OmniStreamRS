#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekOutcome {
    Restarted,
    InvalidTime,
    Unsupported,
}
