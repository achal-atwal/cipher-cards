//! [`RoomSnapshot`]: the state a trimmed log starts from.
//!
//! Once every voter has co-signed a hand-end checkpoint, peers may drop the log entries up
//! to it. A peer that joins or resyncs after that cannot replay from the genesis: it starts
//! from a snapshot instead, the co-signed checkpoint plus everything the replica held at
//! that entry (the room's canonical bytes, the seat keys and the removal records). The
//! checkpoint's signatures commit to all of it: the room through `state_hash`, the keys and
//! records through `seats_hash`, and the history through `head`.
//! [`Replica::from_snapshot`](crate::Replica::from_snapshot) checks that before trusting
//! any of it.
//!
//! The trust model differs from a genesis replay: a joiner trusts that the checkpoint's
//! signers (every seated, connected seat of the snapshot's room) replayed the trimmed
//! entries honestly, instead of replaying them itself.

use cipher_cards_core::MAX_SEATS;
use serde::{Deserialize, Serialize};

use crate::codec::{decode, encode};
use crate::{ProtocolError, RemovalRecord, SeatKeys, SignedCheckpoint, MAX_ENVELOPE_BYTES};

/// Largest encoded [`RoomSnapshot`] accepted: a removal record per seat, each with a kick's
/// evidence envelope, plus 1 MiB for the room and the rest. Checked before decoding.
pub const MAX_SNAPSHOT_BYTES: usize = MAX_SEATS as usize * MAX_ENVELOPE_BYTES + (1 << 20);

/// A replica's state at a co-signed checkpoint: where a trimmed log starts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSnapshot {
    /// The checkpoint, signed by every voter of `room`.
    pub checkpoint: SignedCheckpoint,
    /// [`Room::canonical_bytes`](cipher_cards_core::Room::canonical_bytes) after the
    /// checkpoint's entry; they hash to its `state_hash`.
    pub room: Vec<u8>,
    /// The seat keys after that entry.
    pub keys: SeatKeys,
    /// The removal records after that entry. With `keys` they hash to the checkpoint's
    /// `seats_hash`.
    pub removals: Vec<RemovalRecord>,
}

impl RoomSnapshot {
    /// Sequence number of the last entry the snapshot covers; the trimmed log starts after
    /// it.
    pub fn seq(&self) -> u64 {
        self.checkpoint.checkpoint.seq
    }

    /// Postcard encoding.
    pub fn to_bytes(&self) -> Result<Vec<u8>, ProtocolError> {
        encode(self, "room snapshot")
    }

    /// Decodes a snapshot of at most [`MAX_SNAPSHOT_BYTES`]; trailing bytes are rejected.
    /// Does not verify it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(ProtocolError::TooLarge {
                what: "room snapshot",
                size: bytes.len(),
                max: MAX_SNAPSHOT_BYTES,
            });
        }
        decode(bytes, "room snapshot")
    }
}
