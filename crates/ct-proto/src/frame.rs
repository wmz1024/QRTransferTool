//! 32 byte frame header shared by the bulk-file profile and the audio streaming profile.
//!
//! Layout (little endian):
//!
//! ```text
//! off size field          bulk profile              stream profile
//! 0   2    magic "OX"
//! 2   1    version        1                         1
//! 3   1    flags          SYSTEMATIC | LAST        STREAM_DESC | STREAM_DATA
//! 4   4    session        blake3(container)[0..4]   stream session id
//! 8   4    frame_index     emission order           chunk index (monotonic across loops)
//! 12  4    payload_crc    crc32(raptorq packet)    crc32(shard)
//! 16  8    transfer_len   container length         chunk payload length
//! 24  2    symbol_size    T                        shard length T
//! 26  1    k              source blocks B          shards K
//! 27  1    idx            sub blocks (1)           shard index in 0..K+R
//! 28  2    reserved       0                        [0] = R (parity shards)
//! 30  2    header_crc     CRC-16/CCITT over 0..30
//! ```

use crate::{crc, ProtoError, MAX_CONTAINER_BYTES, MAX_SYMBOL_SIZE};

pub const HEADER_LEN: usize = 32;
pub const MAGIC: [u8; 2] = *b"OX";
pub const VERSION: u8 = 1;

pub mod flags {
    /// The frame carries a systematic (source) symbol, not a repair symbol.
    pub const SYSTEMATIC: u8 = 1 << 0;
    /// Bulk profile: the emitter will not send anything after this frame.
    pub const LAST: u8 = 1 << 1;
    /// Stream profile: plain stream descriptor (JSON body).
    pub const STREAM_DESC: u8 = 1 << 2;
    /// Stream profile: one erasure coded shard of an audio chunk.
    pub const STREAM_DATA: u8 = 1 << 3;
    /// Any stream profile frame.
    pub const STREAM_ANY: u8 = STREAM_DESC | STREAM_DATA;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    /// Fountain coded file frame (RaptorQ packet body).
    Bulk,
    /// Audio stream descriptor (JSON body).
    StreamDesc,
    /// Audio stream shard (raw shard body).
    StreamData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    pub flags: u8,
    pub session: u32,
    pub frame_index: u32,
    /// CRC-32 of the frame body, filled by [`build_frame`] and verified by [`parse_frame`].
    pub payload_crc: u32,
    pub transfer_len: u64,
    pub symbol_size: u16,
    /// Source block count (bulk) or data shard count K (stream).
    pub k: u8,
    /// Sub block index (bulk, always 1) or shard index (stream).
    pub idx: u8,
    /// Stream parity shard count R.
    pub r: u8,
}

impl FrameHeader {
    pub fn kind(&self) -> FrameKind {
        if self.flags & flags::STREAM_DESC != 0 {
            FrameKind::StreamDesc
        } else if self.flags & flags::STREAM_DATA != 0 {
            FrameKind::StreamData
        } else {
            FrameKind::Bulk
        }
    }

    pub fn is_stream(&self) -> bool {
        self.flags & flags::STREAM_ANY != 0
    }

    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0..2].copy_from_slice(&MAGIC);
        out[2] = VERSION;
        out[3] = self.flags;
        out[4..8].copy_from_slice(&self.session.to_le_bytes());
        out[8..12].copy_from_slice(&self.frame_index.to_le_bytes());
        out[12..16].copy_from_slice(&self.payload_crc.to_le_bytes());
        out[16..24].copy_from_slice(&self.transfer_len.to_le_bytes());
        out[24..26].copy_from_slice(&self.symbol_size.to_le_bytes());
        out[26] = self.k;
        out[27] = self.idx;
        out[28] = self.r;
        out[29] = 0;
        let hcrc = crc::crc16_ccitt(&out[0..30]);
        out[30..32].copy_from_slice(&hcrc.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        if bytes.len() < HEADER_LEN {
            return Err(ProtoError::FrameTooShort(bytes.len()));
        }
        if bytes[0..2] != MAGIC {
            return Err(ProtoError::BadMagic);
        }
        if bytes[2] != VERSION {
            return Err(ProtoError::BadVersion(bytes[2]));
        }
        let hcrc = u16::from_le_bytes([bytes[30], bytes[31]]);
        if crc::crc16_ccitt(&bytes[0..30]) != hcrc {
            return Err(ProtoError::HeaderCrc);
        }
        let symbol_size = u16::from_le_bytes([bytes[24], bytes[25]]);
        if symbol_size > MAX_SYMBOL_SIZE {
            return Err(ProtoError::BadField("symbol_size"));
        }
        let header = FrameHeader {
            flags: bytes[3],
            session: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            frame_index: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            payload_crc: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            transfer_len: u64::from_le_bytes([
                bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22],
                bytes[23],
            ]),
            symbol_size,
            k: bytes[26],
            idx: bytes[27],
            r: bytes[28],
        };
        Ok(header)
    }
}

/// Serialize a header + body into a complete frame, computing the payload CRC.
pub fn build_frame(header: &FrameHeader, body: &[u8]) -> Vec<u8> {
    let mut header = *header;
    header.payload_crc = crc::crc32(body);
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(body);
    out
}

/// Parse and fully validate a frame, returning the header and the borrowed body.
pub fn parse_frame(bytes: &[u8]) -> Result<(FrameHeader, &[u8]), ProtoError> {
    let header = FrameHeader::decode(bytes)?;
    let body = &bytes[HEADER_LEN..];
    if crc::crc32(body) != header.payload_crc {
        return Err(ProtoError::PayloadCrc);
    }
    match header.kind() {
        FrameKind::Bulk => {
            if header.transfer_len == 0 || header.transfer_len > MAX_CONTAINER_BYTES {
                return Err(ProtoError::BadField("transfer_len"));
            }
            if header.symbol_size == 0 {
                return Err(ProtoError::BadField("symbol_size"));
            }
            // body = 4 byte FEC payload id + symbol_size bytes
            if body.len() != header.symbol_size as usize + 4 {
                return Err(ProtoError::BadField("body_len"));
            }
            if header.k == 0 {
                return Err(ProtoError::BadField("source_blocks"));
            }
        }
        FrameKind::StreamDesc => {
            if body.is_empty() || body.len() > 4096 {
                return Err(ProtoError::BadField("descriptor_len"));
            }
        }
        FrameKind::StreamData => {
            if header.k == 0 || header.symbol_size == 0 {
                return Err(ProtoError::BadField("stream_shard_shape"));
            }
            let total = header.k as usize + header.r as usize;
            if total == 0 || header.idx as usize >= total {
                return Err(ProtoError::BadField("shard_index"));
            }
            if body.len() != header.symbol_size as usize {
                return Err(ProtoError::BadField("shard_len"));
            }
            let max_len = header.k as u64 * header.symbol_size as u64;
            if header.transfer_len == 0 || header.transfer_len > max_len {
                return Err(ProtoError::BadField("chunk_len"));
            }
        }
    }
    Ok((header, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bulk_header() -> FrameHeader {
        FrameHeader {
            flags: flags::SYSTEMATIC,
            session: 0xDEAD_BEEF,
            frame_index: 7,
            payload_crc: 0,
            transfer_len: 1234,
            symbol_size: 10,
            k: 2,
            idx: 1,
            r: 0,
        }
    }

    #[test]
    fn header_roundtrip() {
        let h = bulk_header();
        let decoded = FrameHeader::decode(&h.encode()).unwrap();
        assert_eq!(decoded.session, h.session);
        assert_eq!(decoded.transfer_len, h.transfer_len);
        assert_eq!(decoded.kind(), FrameKind::Bulk);
    }

    #[test]
    fn frame_roundtrip_and_crc() {
        let mut body = vec![0u8; 14];
        body[0] = 1;
        let frame = build_frame(&bulk_header(), &body);
        let (h, b) = parse_frame(&frame).unwrap();
        assert_eq!(b, &body[..]);
        assert_eq!(h.payload_crc, crate::crc::crc32(&body));

        let mut broken = frame.clone();
        let last = broken.len() - 1;
        broken[last] ^= 0xFF;
        assert!(matches!(parse_frame(&broken), Err(ProtoError::PayloadCrc)));
    }

    #[test]
    fn header_crc_rejects_noise() {
        let mut frame = build_frame(&bulk_header(), &vec![0u8; 14]);
        frame[9] ^= 0x40;
        assert!(matches!(parse_frame(&frame), Err(ProtoError::HeaderCrc)));
    }

    #[test]
    fn rejects_short_and_bad_magic() {
        assert!(matches!(
            parse_frame(&[0u8; 10]),
            Err(ProtoError::FrameTooShort(_))
        ));
        let mut frame = build_frame(&bulk_header(), &vec![0u8; 14]);
        frame[0] = b'X';
        assert!(matches!(parse_frame(&frame), Err(ProtoError::BadMagic)));
    }
}
