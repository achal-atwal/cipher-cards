//! Wire format for CipherCards peers.
//!
//! - [`RoomInput`]: one postcard message per [`Room`](cipher_cards_core::Room) input.
//! - [`SignedEnvelope`]: an input signed (Ed25519) by its actor, bound to a room
//!   ([`RoomId`], the hash of its [`RoomGenesis`]) and to a log position (`seq`,
//!   `prev_hash`). Accepted envelopes are the [`ActionLog`](cipher_cards_core::ActionLog)
//!   entries' payloads, so the whole history stays verifiable.
//! - [`SignedCheckpoint`]: a hand-end checkpoint co-signed by the seats, with a
//!   [`Quorum`] check.
//! - [`CoSigned`] motions, each co-signed by a majority of the voters other than its
//!   target: [`KickMotion`] (a stall or evidence, [`KickReason`]), [`TimeoutMotion`] (a
//!   rejoin timeout) and [`HandoverMotion`] (a host handover).
//! - Signatures follow the [`Electorate`] rules ([`Replica::electorate`]): voters (seated,
//!   connected seats) count, removed seats are ignored, anyone else is refused.
//! - Size caps ([`MAX_ENVELOPE_BYTES`], [`MAX_DEALER_BODY`]) are checked before decoding.
//! - [`Replica`]: a peer's room, advanced only by verified envelopes and rebuilt by replay.
//!
//! No I/O. The `test-support` feature exposes `testing` (deterministic keys).

mod checkpoint;
mod codec;
mod envelope;
mod error;
mod message;
mod motion;
#[cfg(test)]
mod props;
mod replica;
mod snapshot;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
mod vote;

pub use checkpoint::{seats_hash, SignedCheckpoint};
pub use codec::{decode, encode};
pub use ed25519_dalek::{Signature, SigningKey, VerifyingKey};
pub use envelope::{RoomGenesis, RoomId, SeatKeys, SignedEnvelope, MAX_ENVELOPE_BYTES};
pub use error::ProtocolError;
pub use message::{RoomInput, MAX_DEALER_BODY};
pub use motion::{
    CoSigned, HandoverBody, HandoverMotion, KickBody, KickMotion, KickReason, MotionBody,
    TimeoutBody, TimeoutMotion,
};
pub use replica::{DealerCheck, NoDealerCheck, RemovalCause, RemovalRecord, Replica};
pub use snapshot::{RoomSnapshot, MAX_SNAPSHOT_BYTES};
pub use vote::{Electorate, Quorum};

/// Wire protocol version; bumped on any incompatible message change.
pub const PROTOCOL_VERSION: u16 = 1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_is_set() {
        assert_eq!(PROTOCOL_VERSION, 1);
        assert_eq!(cipher_cards_core::CRATE_NAME, "cipher-cards-core");
    }
}
