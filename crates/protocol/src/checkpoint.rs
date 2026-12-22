//! [`SignedCheckpoint`]: a hand-end [`Checkpoint`] co-signed by the seats.
//!
//! Each seat signs `(version, room_id, seq, state_hash, head, seats_hash)` where `head` is
//! the hash of log entry `seq` and `seats_hash` the hash of the replica's seat keys and
//! removal records ([`seats_hash`]), so a signature commits to the room state, the replica
//! state outside the room and the full history up to that entry: everything a
//! [`RoomSnapshot`](crate::RoomSnapshot) holds. Matching signatures from every seat make the checkpoint the agreed restore
//! point (architecture §5); [`SignedCheckpoint::check_quorum`] checks that. Signatures
//! follow the [`Electorate`] rules: only the voters (the seated, connected seats) count,
//! removed seats' signatures are ignored, and anyone else's (a spectator, a pending or
//! disconnected seat) are refused.

use std::collections::BTreeMap;

use cipher_cards_core::{ActionLog, Checkpoint, Digest, Seat};
use ed25519_dalek::{Signature, Signer, SigningKey};
use serde::{Deserialize, Serialize};

use crate::codec::{decode, encode, signed_bytes, CHECKPOINT_CONTEXT, SEATS_CONTEXT};
use crate::vote::{tally, verify_vote, Vote};
use crate::{Electorate, ProtocolError, Quorum, RemovalRecord, RoomId, SeatKeys, PROTOCOL_VERSION};

/// The hash a [`SignedCheckpoint`] carries as `seats_hash`: BLAKE3 (own context) of the
/// postcard encoding of the seat keys and the removal records.
pub fn seats_hash(keys: &SeatKeys, removals: &[RemovalRecord]) -> Result<Digest, ProtocolError> {
    let bytes = encode(&(keys, removals), "checkpoint seats")?;
    Ok(Digest(blake3::derive_key(SEATS_CONTEXT, &bytes)))
}

/// A checkpoint of one room's log with per-seat signatures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedCheckpoint {
    /// Protocol version ([`PROTOCOL_VERSION`]).
    pub version: u16,
    /// Room the checkpoint belongs to.
    pub room_id: RoomId,
    /// Entry covered and the room state hash after it.
    pub checkpoint: Checkpoint,
    /// Hash of log entry `checkpoint.seq`.
    pub head: Digest,
    /// [`seats_hash`] of the seat keys and removal records after that entry.
    pub seats_hash: Digest,
    /// Signatures by seat.
    pub sigs: BTreeMap<Seat, Signature>,
}

#[derive(Serialize)]
struct CheckpointBody<'a> {
    version: u16,
    room_id: &'a RoomId,
    checkpoint: &'a Checkpoint,
    head: &'a Digest,
    seats_hash: &'a Digest,
}

impl SignedCheckpoint {
    /// An unsigned checkpoint of `log` (which must hold entry `checkpoint.seq`, or have
    /// been trimmed right after it), with the replica's [`seats_hash`] at that entry.
    pub fn new(
        room_id: RoomId,
        log: &ActionLog,
        checkpoint: Checkpoint,
        seats_hash: Digest,
    ) -> Result<Self, ProtocolError> {
        let head = log
            .hash_at(checkpoint.seq)
            .ok_or(ProtocolError::CheckpointMismatch {
                seq: checkpoint.seq,
            })?;
        Ok(SignedCheckpoint {
            version: PROTOCOL_VERSION,
            room_id,
            checkpoint,
            head,
            seats_hash,
            sigs: BTreeMap::new(),
        })
    }

    /// The bytes each seat signs.
    pub fn signed_bytes(&self) -> Result<Vec<u8>, ProtocolError> {
        let body = CheckpointBody {
            version: self.version,
            room_id: &self.room_id,
            checkpoint: &self.checkpoint,
            head: &self.head,
            seats_hash: &self.seats_hash,
        };
        signed_bytes(CHECKPOINT_CONTEXT, &body, "checkpoint")
    }

    /// Signs as `seat` with `key` (replacing an earlier signature by that seat).
    pub fn sign(&mut self, seat: Seat, key: &SigningKey) -> Result<Signature, ProtocolError> {
        let sig = key.sign(&self.signed_bytes()?);
        self.sigs.insert(seat, sig);
        Ok(sig)
    }

    /// Adds a signature received from `seat`: a voter's must verify with its key in `keys`;
    /// an ignored seat's is dropped (`Ok`, not stored); anyone else's is refused.
    pub fn add_signature(
        &mut self,
        seat: Seat,
        sig: Signature,
        keys: &SeatKeys,
        electorate: &Electorate,
    ) -> Result<(), ProtocolError> {
        if verify_vote(&self.signed_bytes()?, seat, &sig, keys, electorate)? == Vote::Counted {
            self.sigs.insert(seat, sig);
        }
        Ok(())
    }

    /// Checks the checkpoint against this peer's `log` of room `room_id`: same room, entry
    /// `seq` exists with hash `head`, and a checkpoint the log recorded at `seq` (if any) has
    /// the same state hash.
    pub fn verify_against(&self, room_id: &RoomId, log: &ActionLog) -> Result<(), ProtocolError> {
        if self.version != PROTOCOL_VERSION {
            return Err(ProtocolError::Version {
                expected: PROTOCOL_VERSION,
                got: self.version,
            });
        }
        if self.room_id != *room_id {
            return Err(ProtocolError::WrongRoom);
        }
        let seq = self.checkpoint.seq;
        let mismatch = ProtocolError::CheckpointMismatch { seq };
        if log.hash_at(seq) != Some(self.head) {
            return Err(mismatch);
        }
        match log.checkpoints().iter().find(|c| c.seq == seq) {
            Some(recorded) if *recorded != self.checkpoint => Err(mismatch),
            _ => Ok(()),
        }
    }

    /// Checks every signature under the [`Electorate`] rules (voters' verify, ignored seats'
    /// are skipped, anyone else's are refused), then that enough voters signed for `quorum`.
    pub fn check_quorum(
        &self,
        keys: &SeatKeys,
        electorate: &Electorate,
        quorum: Quorum,
    ) -> Result<(), ProtocolError> {
        tally(&self.signed_bytes()?, &self.sigs, keys, electorate, quorum)
    }

    /// Postcard encoding.
    pub fn to_bytes(&self) -> Result<Vec<u8>, ProtocolError> {
        encode(self, "checkpoint")
    }

    /// Decodes a signed checkpoint; trailing bytes are rejected. Does not verify it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ProtocolError> {
        decode(bytes, "checkpoint")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::test_key;
    use cipher_cards_core::SeatSet;

    fn setup() -> (RoomId, ActionLog, SeatKeys, SignedCheckpoint) {
        let room = RoomId([1; 32]);
        let mut log = ActionLog::new();
        log.append(b"a".to_vec());
        log.append(b"b".to_vec());
        let cp = log.checkpoint(Digest([3; 32])).unwrap();
        let mut keys = SeatKeys::new();
        for n in 0..3 {
            keys.insert(Seat(n), test_key(n).verifying_key()).unwrap();
        }
        let signed = SignedCheckpoint::new(room, &log, cp, Digest([5; 32])).unwrap();
        (room, log, keys, signed)
    }

    #[test]
    fn quorum_needs_every_or_most_seats() {
        let (_, _, keys, mut cp) = setup();
        let seats = Electorate::of(SeatSet::first_n(3));
        assert_eq!(
            cp.check_quorum(&keys, &seats, Quorum::Majority),
            Err(ProtocolError::NoQuorum {
                signed: 0,
                needed: 2
            })
        );
        cp.sign(Seat(0), &test_key(0)).unwrap();
        cp.sign(Seat(1), &test_key(1)).unwrap();
        assert_eq!(cp.check_quorum(&keys, &seats, Quorum::Majority), Ok(()));
        assert_eq!(
            cp.check_quorum(&keys, &seats, Quorum::All),
            Err(ProtocolError::NoQuorum {
                signed: 2,
                needed: 3
            })
        );
        cp.sign(Seat(2), &test_key(2)).unwrap();
        assert_eq!(cp.check_quorum(&keys, &seats, Quorum::All), Ok(()));
        assert!(cp
            .check_quorum(&keys, &Electorate::default(), Quorum::All)
            .is_err());
    }

    #[test]
    fn bad_or_foreign_signatures_are_rejected() {
        let (_, _, keys, mut cp) = setup();
        let sig = test_key(1).sign(&cp.signed_bytes().unwrap());
        let voters = Electorate::of(SeatSet::first_n(3));
        assert_eq!(
            cp.add_signature(Seat(0), sig, &keys, &voters),
            Err(ProtocolError::BadSignature { seat: Seat(0) })
        );
        assert_eq!(
            cp.add_signature(Seat(7), sig, &keys, &voters),
            Err(ProtocolError::NotEligible { seat: Seat(7) })
        );
        cp.add_signature(Seat(1), sig, &keys, &voters).unwrap();
        // A signature made for a different state or seats hash does not carry over.
        let mut seats = cp.clone();
        seats.seats_hash = Digest([6; 32]);
        assert_eq!(
            seats.check_quorum(
                &keys,
                &Electorate::of(SeatSet::first_n(2)),
                Quorum::Majority
            ),
            Err(ProtocolError::BadSignature { seat: Seat(1) })
        );
        let mut other = cp.clone();
        other.checkpoint.state_hash = Digest([4; 32]);
        assert_eq!(
            other.check_quorum(
                &keys,
                &Electorate::of(SeatSet::first_n(2)),
                Quorum::Majority
            ),
            Err(ProtocolError::BadSignature { seat: Seat(1) })
        );
    }

    #[test]
    fn signatures_from_non_voters_are_refused_not_ignored() {
        // Seat 2 holds a key (e.g. it is pending or disconnected) but is not a voter.
        let (_, _, keys, mut cp) = setup();
        let voters = Electorate::of(SeatSet::first_n(2));
        let sig2 = test_key(2).sign(&cp.signed_bytes().unwrap());
        assert_eq!(
            cp.add_signature(Seat(2), sig2, &keys, &voters),
            Err(ProtocolError::NotEligible { seat: Seat(2) })
        );
        cp.sign(Seat(0), &test_key(0)).unwrap();
        cp.sign(Seat(1), &test_key(1)).unwrap();
        assert_eq!(cp.check_quorum(&keys, &voters, Quorum::All), Ok(()));
        // A full quorum plus one ineligible signature is refused as a whole.
        cp.sigs.insert(Seat(2), sig2);
        assert_eq!(
            cp.check_quorum(&keys, &voters, Quorum::All),
            Err(ProtocolError::NotEligible { seat: Seat(2) })
        );
        // A spectator signs with a key no seat holds, under a made-up seat or a voter's.
        let spectator = test_key(9).sign(&cp.signed_bytes().unwrap());
        assert_eq!(
            cp.clone().add_signature(Seat(9), spectator, &keys, &voters),
            Err(ProtocolError::NotEligible { seat: Seat(9) })
        );
        assert_eq!(
            cp.clone().add_signature(Seat(1), spectator, &keys, &voters),
            Err(ProtocolError::BadSignature { seat: Seat(1) })
        );
    }

    #[test]
    fn removed_seats_signatures_are_ignored() {
        // Seat 2 was kicked: its signature is dropped on add and skipped in the tally.
        let (_, _, keys, mut cp) = setup();
        let electorate = Electorate {
            voters: SeatSet::first_n(2),
            ignored: SeatSet::from_iter([Seat(2)]),
        };
        let sig2 = test_key(2).sign(&cp.signed_bytes().unwrap());
        cp.add_signature(Seat(2), sig2, &keys, &electorate).unwrap();
        assert!(cp.sigs.is_empty());
        cp.sign(Seat(0), &test_key(0)).unwrap();
        cp.sigs.insert(Seat(2), sig2);
        assert_eq!(
            cp.check_quorum(&keys, &electorate, Quorum::All),
            Err(ProtocolError::NoQuorum {
                signed: 1,
                needed: 2
            })
        );
        cp.sign(Seat(1), &test_key(1)).unwrap();
        assert_eq!(cp.check_quorum(&keys, &electorate, Quorum::All), Ok(()));
    }

    #[test]
    fn checkpoint_must_match_the_log() {
        let (room, log, _, cp) = setup();
        assert_eq!(cp.verify_against(&room, &log), Ok(()));
        assert_eq!(
            cp.verify_against(&RoomId([2; 32]), &log),
            Err(ProtocolError::WrongRoom)
        );
        let mut wrong_state = cp.clone();
        wrong_state.checkpoint.state_hash = Digest([4; 32]);
        assert_eq!(
            wrong_state.verify_against(&room, &log),
            Err(ProtocolError::CheckpointMismatch { seq: 1 })
        );
        let mut wrong_head = cp.clone();
        wrong_head.head = Digest::ZERO;
        assert!(wrong_head.verify_against(&room, &log).is_err());
        let mut past_end = cp.clone();
        past_end.checkpoint.seq = 5;
        assert!(past_end.verify_against(&room, &log).is_err());
        let beyond = Checkpoint {
            seq: 5,
            state_hash: Digest::ZERO,
        };
        assert_eq!(
            SignedCheckpoint::new(room, &log, beyond, Digest::ZERO),
            Err(ProtocolError::CheckpointMismatch { seq: 5 })
        );
    }

    #[test]
    fn signed_checkpoint_round_trips() {
        let (_, _, keys, mut cp) = setup();
        cp.sign(Seat(2), &test_key(2)).unwrap();
        let bytes = cp.to_bytes().unwrap();
        let back = SignedCheckpoint::from_bytes(&bytes).unwrap();
        assert_eq!(back, cp);
        assert_eq!(
            back.check_quorum(
                &keys,
                &Electorate::of(SeatSet::from_iter([Seat(2)])),
                Quorum::All
            ),
            Ok(())
        );
    }
}
