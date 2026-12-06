//! Optical transfer protocol core.
//!
//! A file is sealed into a self-describing container, encoded with a fountain code
//! (RaptorQ) and then cut into fixed size *frames*. Each frame is small enough to be
//! carried by a single QR symbol. Frames are self-contained: any ~1.05x K of them can
//! rebuild the container, no matter in which order they were received.
//!
//! The same 32 byte frame header is reused by the audio streaming profile (see
//! [`frame::flags::STREAM_DESC`] / [`frame::flags::STREAM_DATA`]), implemented in the
//! `ct-stream` crate.

pub mod container;
pub mod crc;
pub mod fountain;
pub mod frame;
pub mod session;

pub use container::{open, sanitize_name, seal, ContainerMeta};
pub use fountain::BulkEncoder;
pub use frame::{build_frame, parse_frame, FrameHeader, FrameKind, HEADER_LEN};
pub use session::{FeedResult, Progress, Session};

/// Hard protocol sanity bound for a single transfer object (container bytes).
pub const MAX_CONTAINER_BYTES: u64 = 8 << 20;

/// Maximum symbol payload accepted by the protocol.
pub const MAX_SYMBOL_SIZE: u16 = 8192;

/// Bytes of a bulk frame that are not symbol payload: the 32 byte frame header plus the
/// 4 byte RaptorQ FEC payload id.
///
/// `symbol_size = qr_byte_capacity - FRAME_OVERHEAD` is what keeps a frame exactly as
/// large as one QR symbol can carry.
pub const FRAME_OVERHEAD: usize = frame::HEADER_LEN + 4;

#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("frame too short: {0} bytes")]
    FrameTooShort(usize),
    #[error("bad magic")]
    BadMagic,
    #[error("unsupported frame version {0}")]
    BadVersion(u8),
    #[error("header crc mismatch")]
    HeaderCrc,
    #[error("payload crc mismatch")]
    PayloadCrc,
    #[error("bad header field: {0}")]
    BadField(&'static str),
    #[error("container malformed")]
    BadContainer,
    #[error("container meta invalid: {0}")]
    BadMeta(String),
    #[error("object too large: {0} bytes (protocol max {1})")]
    TooLarge(u64, u64),
    #[error("integrity check failed (blake3 mismatch)")]
    Integrity,
    #[error("gzip error: {0}")]
    Gzip(String),
    #[error("fountain error: {0}")]
    Fountain(String),
    #[error("empty input")]
    Empty,
}
