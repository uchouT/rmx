use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DecodeError {
    #[error("payload of {0} bytes exceeds the maximum")]
    TooLarge(u32),
    #[error("protocol version {0} is not supported")]
    Version(u8),
    #[error("unknown packet type {0:#04x}")]
    UnknownType(u8),
    #[error("malformed packet: {0}")]
    Malformed(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum EncodeError {
    #[error("payload of {0} bytes exceeds the maximum")]
    TooLarge(usize),
    #[error("buffer too small, packet needs {needed} bytes")]
    BufferTooSmall { needed: usize },
}
