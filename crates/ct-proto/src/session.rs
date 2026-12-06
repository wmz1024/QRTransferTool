//! Receiving side state machine for the bulk (file) profile.

use std::collections::HashSet;

use raptorq::{Decoder, EncodingPacket, ObjectTransmissionInformation};

use crate::frame::{parse_frame, FrameKind};
use crate::{ProtoError, MAX_CONTAINER_BYTES};

#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    pub session: u32,
    pub received: u32,
    pub needed: u32,
    pub blocks: u8,
    pub done: bool,
}

impl Progress {
    pub fn ratio(&self) -> f32 {
        if self.needed == 0 {
            0.0
        } else {
            (self.received as f32 / self.needed as f32).min(1.0)
        }
    }
}

#[derive(Debug)]
pub enum FeedResult {
    /// The frame was not usable (not ours, duplicate, corrupt, wrong session, ...).
    Ignored(&'static str),
    /// The frame was absorbed, transfer still in progress.
    Accepted(Progress),
    /// The container was reconstructed; the payload is the complete container.
    Complete(Vec<u8>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Spec {
    transfer_len: u64,
    symbol_size: u16,
    blocks: u8,
}

impl Spec {
    fn oti(&self) -> ObjectTransmissionInformation {
        ObjectTransmissionInformation::new(self.transfer_len, self.symbol_size, self.blocks, 1, 1)
    }
}

/// Accumulates frames until the whole container is recovered.
pub struct Session {
    locked_session: Option<u32>,
    spec: Option<Spec>,
    decoder: Option<Decoder>,
    seen: HashSet<(u8, u32)>,
    received: u32,
    needed: u32,
    blocks: u8,
    done: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    pub fn new() -> Self {
        Self {
            locked_session: None,
            spec: None,
            decoder: None,
            seen: HashSet::new(),
            received: 0,
            needed: 0,
            blocks: 0,
            done: false,
        }
    }

    pub fn feed(&mut self, frame: &[u8]) -> FeedResult {
        if self.done {
            return FeedResult::Ignored("already complete");
        }
        let (header, body) = match parse_frame(frame) {
            Ok(parsed) => parsed,
            Err(_) => return FeedResult::Ignored("invalid frame"),
        };
        if header.kind() != FrameKind::Bulk {
            return FeedResult::Ignored("not a bulk frame");
        }
        if let Some(locked) = self.locked_session {
            if locked != header.session {
                return FeedResult::Ignored("session mismatch");
            }
        }
        let spec = Spec {
            transfer_len: header.transfer_len,
            symbol_size: header.symbol_size,
            blocks: header.k,
        };
        if let Some(existing) = self.spec {
            if existing != spec {
                return FeedResult::Ignored("spec mismatch");
            }
        }
        if spec.transfer_len == 0 || spec.transfer_len > MAX_CONTAINER_BYTES {
            return FeedResult::Ignored("transfer too large");
        }

        let packet = EncodingPacket::deserialize(body);
        let block = packet.payload_id().source_block_number();
        let esi = packet.payload_id().encoding_symbol_id();
        if block >= spec.blocks {
            return FeedResult::Ignored("block out of range");
        }
        if !self.seen.insert((block, esi)) {
            return FeedResult::Ignored("duplicate");
        }

        if self.spec.is_none() {
            self.spec = Some(spec);
            self.locked_session = Some(header.session);
            self.decoder = Some(Decoder::new(spec.oti()));
            self.needed = (spec.transfer_len.div_ceil(spec.symbol_size as u64)) as u32;
            self.blocks = spec.blocks;
        }

        self.received += 1;
        let decoder = self.decoder.as_mut().expect("decoder initialized above");
        match decoder.decode(packet) {
            Some(container) => {
                self.done = true;
                if container.len() as u64 != spec.transfer_len {
                    return FeedResult::Ignored("decoded length mismatch");
                }
                FeedResult::Complete(container)
            }
            None => FeedResult::Accepted(self.progress()),
        }
    }

    pub fn progress(&self) -> Progress {
        Progress {
            session: self.locked_session.unwrap_or(0),
            received: self.received,
            needed: self.needed,
            blocks: self.blocks,
            done: self.done,
        }
    }

    pub fn session(&self) -> Option<u32> {
        self.locked_session
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Try to open the container as a file. Called by consumers when [`Self::feed`]
    /// returned [`FeedResult::Complete`].
    pub fn open_container(
        container: &[u8],
    ) -> Result<(crate::ContainerMeta, Vec<u8>), ProtoError> {
        crate::open(container)
    }
}
