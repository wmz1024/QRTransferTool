//! Fountain coding of the container into a self-describing frame sequence.
//!
//! Packets are generated per RaptorQ source block, then merged round-robin so that a
//! receiver that only watches part of the animation still gets an even spread over all
//! blocks. Finally the whole sequence is shuffled with a session derived seed, so that
//! two frames that happen to be adjacent are not systematically the two least useful.

use raptorq::{Encoder, EncodingPacket, ObjectTransmissionInformation};

use crate::frame::{build_frame, flags, FrameHeader};
use crate::{ProtoError, MAX_CONTAINER_BYTES, MAX_SYMBOL_SIZE};

/// Number of source symbols per RaptorQ source block.
const SYMBOLS_PER_BLOCK: usize = 256;
/// Extra repair symbols per block, on top of the source symbols: 40% of the block.
///
/// The extra symbols are what makes frame loss survivable: a receiver needs roughly `K`
/// symbols per block, so 40% redundancy tolerates up to ~28% of frames being lost. Rank
/// deficits are covered by the extra two symbols.
const REPAIR_MARGIN_DIV: usize = 5;
const REPAIR_MARGIN_NUM: usize = 2;
const REPAIR_EXTRA: u32 = 2;

/// Encodes a container into a reproducible list of frames.
#[derive(Debug)]
pub struct BulkEncoder {
    session: u32,
    symbol_size: u16,
    blocks: u8,
    source_symbols: u32,
    frames: Vec<Vec<u8>>,
}

impl BulkEncoder {
    pub fn new(container: &[u8], symbol_size: u16) -> Result<Self, ProtoError> {
        if container.is_empty() {
            return Err(ProtoError::Empty);
        }
        if container.len() as u64 > MAX_CONTAINER_BYTES {
            return Err(ProtoError::TooLarge(
                container.len() as u64,
                MAX_CONTAINER_BYTES,
            ));
        }
        if symbol_size == 0 || symbol_size > MAX_SYMBOL_SIZE {
            return Err(ProtoError::BadField("symbol_size"));
        }

        let symbol = symbol_size as usize;
        let total_symbols = container.len().div_ceil(symbol);
        let mut blocks = total_symbols.div_ceil(SYMBOLS_PER_BLOCK).clamp(1, 255);
        if blocks > total_symbols {
            blocks = total_symbols;
        }
        let blocks = blocks as u8;

        let oti = ObjectTransmissionInformation::new(
            container.len() as u64,
            symbol_size,
            blocks,
            1,
            1,
        );
        let encoder = Encoder::new(container, oti);

        // Source symbol count per block (needed for the systematic flag).
        let mut block_source: Vec<u32> = Vec::with_capacity(blocks as usize);
        for block_encoder in encoder.get_block_encoders() {
            block_source.push(block_encoder.source_packets().len() as u32);
        }

        let packets = encoder.get_encoded_packets(repair_per_block(&block_source));

        let mut groups: Vec<Vec<EncodingPacket>> = (0..blocks as usize).map(|_| Vec::new()).collect();
        for packet in packets {
            let block = packet.payload_id().source_block_number();
            if let Some(group) = groups.get_mut(block as usize) {
                group.push(packet);
            }
        }
        for group in &mut groups {
            group.sort_by_key(|packet| packet.payload_id().encoding_symbol_id());
            if group.is_empty() {
                return Err(ProtoError::Fountain("raptorq produced no packets".into()));
            }
        }

        // Round-robin merge across blocks.
        let longest = groups.iter().map(Vec::len).max().unwrap_or(0);
        let mut ordered: Vec<EncodingPacket> = Vec::with_capacity(groups.iter().map(Vec::len).sum());
        for i in 0..longest {
            for group in &groups {
                if let Some(packet) = group.get(i) {
                    ordered.push(packet.clone());
                }
            }
        }

        let session = session_id(container);
        let seed = session as u64 ^ (ordered.len() as u64);
        shuffle(&mut ordered, seed);

        let mut frames = Vec::with_capacity(ordered.len());
        for (seq, packet) in ordered.into_iter().enumerate() {
            let block = packet.payload_id().source_block_number() as usize;
            let esi = packet.payload_id().encoding_symbol_id();
            let is_systematic = block_source
                .get(block)
                .map(|&count| esi < count)
                .unwrap_or(false);
            let header = FrameHeader {
                flags: if is_systematic {
                    flags::SYSTEMATIC
                } else {
                    0
                },
                session,
                frame_index: seq as u32,
                payload_crc: 0,
                transfer_len: container.len() as u64,
                symbol_size,
                k: blocks,
                idx: 1,
                r: 0,
            };
            frames.push(build_frame(&header, &packet.serialize()));
        }

        Ok(Self {
            session,
            symbol_size,
            blocks,
            source_symbols: total_symbols as u32,
            frames,
        })
    }

    /// Session id derived from the container (deterministic).
    pub fn session(&self) -> u32 {
        self.session
    }

    pub fn symbol_size(&self) -> u16 {
        self.symbol_size
    }

    pub fn blocks(&self) -> u8 {
        self.blocks
    }

    /// Total number of source symbols, i.e. how many distinct frames are needed.
    pub fn source_symbols(&self) -> u32 {
        self.source_symbols
    }

    pub fn frames(&self) -> &[Vec<u8>] {
        &self.frames
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}

fn repair_per_block(block_source: &[u32]) -> u32 {
    let max_block = block_source.iter().copied().max().unwrap_or(1) as usize;
    (max_block * REPAIR_MARGIN_NUM / REPAIR_MARGIN_DIV) as u32 + REPAIR_EXTRA
}

fn session_id(container: &[u8]) -> u32 {
    let digest = blake3::hash(container);
    let bytes = digest.as_bytes();
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn shuffle<T>(items: &mut [T], seed: u64) {
    if items.len() < 2 {
        return;
    }
    let mut state = seed | 1;
    for i in (1..items.len()).rev() {
        // xorshift64*
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let j = (state % (i as u64 + 1)) as usize;
        items.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{FeedResult, Session};

    fn payload(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i * 37 % 251) as u8).collect()
    }

    #[test]
    fn frames_are_deterministic() {
        let data = payload(20_000);
        let a = BulkEncoder::new(&data, 512).unwrap();
        let b = BulkEncoder::new(&data, 512).unwrap();
        assert_eq!(a.session(), b.session());
        assert_eq!(a.frames(), b.frames());
    }

    #[test]
    fn roundtrip_all_frames() {
        let data = payload(20_000);
        let encoder = BulkEncoder::new(&data, 512).unwrap();
        let mut session = Session::new();
        let mut done = None;
        for frame in encoder.frames() {
            if let FeedResult::Complete(bytes) = session.feed(frame) {
                done = Some(bytes);
            }
        }
        let bytes = done.expect("all frames must decode");
        assert_eq!(bytes, data);
    }

    #[test]
    fn roundtrip_with_losses() {
        let data = payload(64_000);
        let encoder = BulkEncoder::new(&data, 1024).unwrap();
        let frames = encoder.frames();
        // Drop ~25% deterministically, and feed in reverse order.
        let mut session = Session::new();
        let mut done = None;
        for (i, frame) in frames.iter().enumerate().rev() {
            if i % 4 == 0 {
                continue;
            }
            if let FeedResult::Complete(bytes) = session.feed(frame) {
                done = Some(bytes);
                break;
            }
        }
        assert_eq!(done.expect("25% loss must still decode"), data);
    }

    #[test]
    fn duplicates_and_garbage_are_ignored() {
        let data = payload(8_000);
        let encoder = BulkEncoder::new(&data, 512).unwrap();
        let mut session = Session::new();
        for frame in encoder.frames() {
            let _ = session.feed(frame);
            let _ = session.feed(frame); // duplicate
            let _ = session.feed(b"not a frame at all"); // garbage
        }
        assert!(session.progress().received > 0);
    }
}
