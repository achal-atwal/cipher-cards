//! Room identity ([`RoomGenesis`], [`RoomId`]), the seat-to-key mapping ([`SeatKeys`]) and
//! the [`SignedEnvelope`] every room input travels in.
//!
//! An envelope `{ version, room_id, seq, prev_hash, seat, payload, sig }` is signed by the
//! actor's Ed25519 session key over every other field, so the sequencer (host) cannot alter,
//! reorder or move it to another room or another position in the log. The log entry for an
//! accepted envelope stores the whole encoded envelope ([`SignedEnvelope::to_entry`]), so a
//! peer that receives the log on rejoin re-verifies every signature (FR-19).

use std::collections::BTreeMap;
use std::fmt;

use cipher_cards_core::{ActionLog, Digest, DisplayName, LogEntry, RoomSettings, Seat};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::codec::{decode, encode, signed_bytes, ENVELOPE_CONTEXT, ROOM_ID_CONTEXT};
use crate::{ProtocolError, RoomInput, PROTOCOL_VERSION};

/// Everything fixed when a room is created: the initial settings, the creator's session key
/// (host in seat 0) and display name, and a creator-chosen random nonce. Its hash is the [`RoomId`], so the id
/// commits to how the room began; peers receive the genesis together with the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomGenesis {
    /// Protocol version the room speaks.
    pub version: u16,
    /// Settings passed to [`Room::new`](cipher_cards_core::Room::new).
    pub settings: RoomSettings,
    /// Creator's session key, registered for seat 0.
    pub creator: VerifyingKey,
    /// Creator's display name for seat 0 (FR-3; the creator never sends a
    /// [`RoomInput::Join`]).
    pub creator_name: DisplayName,
    /// Makes room ids unique; chosen by the creator's session (randomness stays out of core).
    pub nonce: [u8; 16],
}

impl RoomGenesis {
    /// A genesis for the current [`PROTOCOL_VERSION`].
    pub fn new(
        settings: RoomSettings,
        creator: VerifyingKey,
        creator_name: DisplayName,
        nonce: [u8; 16],
    ) -> Self {
        RoomGenesis {
            version: PROTOCOL_VERSION,
            settings,
            creator,
            creator_name,
            nonce,
        }
    }

    /// The room id: [`RoomId::of`] this genesis.
    pub fn room_id(&self) -> Result<RoomId, ProtocolError> {
        RoomId::of(self)
    }
}

/// A room's identity: BLAKE3 (own context) of its encoded [`RoomGenesis`]. Signed into every
/// envelope and checkpoint, binding the log to one room. Display shows lowercase hex.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RoomId(pub [u8; 32]);

impl RoomId {
    /// Id of the room created by `genesis`.
    pub fn of(genesis: &RoomGenesis) -> Result<RoomId, ProtocolError> {
        let bytes = encode(genesis, "room genesis")?;
        Ok(RoomId(blake3::derive_key(ROOM_ID_CONTEXT, &bytes)))
    }
}

impl fmt::Display for RoomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for RoomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RoomId({self})")
    }
}

/// Which session key signs for which seat. Each key holds at most one seat (also checked
/// when decoding).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    try_from = "BTreeMap<Seat, VerifyingKey>",
    into = "BTreeMap<Seat, VerifyingKey>"
)]
pub struct SeatKeys(BTreeMap<Seat, VerifyingKey>);

impl TryFrom<BTreeMap<Seat, VerifyingKey>> for SeatKeys {
    type Error = ProtocolError;

    fn try_from(map: BTreeMap<Seat, VerifyingKey>) -> Result<Self, ProtocolError> {
        let mut keys = SeatKeys::new();
        for (seat, key) in map {
            keys.insert(seat, key)?;
        }
        Ok(keys)
    }
}

impl From<SeatKeys> for BTreeMap<Seat, VerifyingKey> {
    fn from(keys: SeatKeys) -> Self {
        keys.0
    }
}

impl SeatKeys {
    /// No seats.
    pub fn new() -> Self {
        SeatKeys::default()
    }

    /// Key of `seat`.
    pub fn get(&self, seat: Seat) -> Option<&VerifyingKey> {
        self.0.get(&seat)
    }

    /// Seat holding `key`.
    pub fn seat_of(&self, key: &VerifyingKey) -> Option<Seat> {
        self.0.iter().find(|(_, k)| *k == key).map(|(&s, _)| s)
    }

    /// Registers `key` for a free `seat`; rejects a taken seat or a key already in use.
    pub fn insert(&mut self, seat: Seat, key: VerifyingKey) -> Result<(), ProtocolError> {
        if self.0.contains_key(&seat) {
            return Err(ProtocolError::SeatTaken(seat));
        }
        if let Some(other) = self.seat_of(&key) {
            return Err(ProtocolError::KeyInUse(other));
        }
        self.0.insert(seat, key);
        Ok(())
    }

    /// Swaps the keys of seats `a` and `b`; both must be registered.
    pub fn swap(&mut self, a: Seat, b: Seat) -> Result<(), ProtocolError> {
        let (Some(&key_a), Some(&key_b)) = (self.0.get(&a), self.0.get(&b)) else {
            let missing = if self.0.contains_key(&a) { b } else { a };
            return Err(ProtocolError::UnknownSeat(missing));
        };
        self.0.insert(a, key_b);
        self.0.insert(b, key_a);
        Ok(())
    }

    /// Keeps only the seats for which `keep` returns true.
    pub fn retain(&mut self, mut keep: impl FnMut(Seat) -> bool) {
        self.0.retain(|&s, _| keep(s));
    }

    /// Number of registered seats.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no seat is registered.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Seats and keys in seat order.
    pub fn iter(&self) -> impl Iterator<Item = (Seat, &VerifyingKey)> + '_ {
        self.0.iter().map(|(&s, k)| (s, k))
    }
}

/// Largest encoded [`SignedEnvelope`] (and [`RoomInput`] payload) accepted: 1 MiB + 64 KiB,
/// so a maximal dealer body ([`MAX_DEALER_BODY`](crate::MAX_DEALER_BODY)) fits, and so does
/// a kick carrying such a message as evidence with every seat's signature. Checked before
/// decoding.
pub const MAX_ENVELOPE_BYTES: usize = (1 << 20) + (64 << 10);

/// A room input signed by its actor, positioned in the room's log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedEnvelope {
    /// Protocol version ([`PROTOCOL_VERSION`]).
    pub version: u16,
    /// Room the input belongs to.
    pub room_id: RoomId,
    /// Log position the input takes.
    pub seq: u64,
    /// Hash of the log entry before it ([`Digest::ZERO`] for entry 0).
    pub prev_hash: Digest,
    /// Actor (signer) seat.
    pub seat: Seat,
    /// Encoded [`RoomInput`].
    pub payload: Vec<u8>,
    /// Ed25519 signature by the seat's key over every field above.
    pub sig: Signature,
}

#[derive(Serialize)]
struct EnvelopeBody<'a> {
    version: u16,
    room_id: &'a RoomId,
    seq: u64,
    prev_hash: &'a Digest,
    seat: Seat,
    payload: &'a [u8],
}

impl SignedEnvelope {
    /// Signs `payload` for position `seq` / `prev_hash` of room `room_id` as `seat`.
    pub fn sign(
        key: &SigningKey,
        room_id: RoomId,
        seq: u64,
        prev_hash: Digest,
        seat: Seat,
        payload: Vec<u8>,
    ) -> Result<Self, ProtocolError> {
        let mut env = SignedEnvelope {
            version: PROTOCOL_VERSION,
            room_id,
            seq,
            prev_hash,
            seat,
            payload,
            sig: Signature::from_bytes(&[0; 64]),
        };
        env.sig = key.sign(&env.signed_bytes()?);
        Ok(env)
    }

    /// Signs `input` as the next entry of `log` (the actor's side).
    pub fn sign_next(
        key: &SigningKey,
        room_id: RoomId,
        log: &ActionLog,
        seat: Seat,
        input: &RoomInput,
    ) -> Result<Self, ProtocolError> {
        Self::sign(key, room_id, log.len(), log.head(), seat, input.to_bytes()?)
    }

    /// The bytes [`sig`](Self::sig) covers: every other field under the envelope context.
    pub fn signed_bytes(&self) -> Result<Vec<u8>, ProtocolError> {
        let body = EnvelopeBody {
            version: self.version,
            room_id: &self.room_id,
            seq: self.seq,
            prev_hash: &self.prev_hash,
            seat: self.seat,
            payload: &self.payload,
        };
        signed_bytes(ENVELOPE_CONTEXT, &body, "envelope")
    }

    /// Checks the signature against `key` (strict Ed25519 verification).
    pub fn verify_signature(&self, key: &VerifyingKey) -> Result<(), ProtocolError> {
        key.verify_strict(&self.signed_bytes()?, &self.sig)
            .map_err(|_| ProtocolError::BadSignature { seat: self.seat })
    }

    /// Full check of an envelope offered as the next entry of `log` in room `room_id`:
    /// version, room id, `seq` / `prev_hash` continuity, payload size and decoding, and the
    /// signature by the seat's key in `keys`. A [`RoomInput::Join`] is instead signed by the
    /// key it carries, for a seat without a key, with a key no other seat holds. Returns the
    /// input;
    /// whether the room accepts it is checked when it is applied
    /// ([`Replica::receive`](crate::Replica::receive)).
    pub fn verify(
        &self,
        room_id: &RoomId,
        log: &ActionLog,
        keys: &SeatKeys,
    ) -> Result<RoomInput, ProtocolError> {
        if self.version != PROTOCOL_VERSION {
            return Err(ProtocolError::Version {
                expected: PROTOCOL_VERSION,
                got: self.version,
            });
        }
        if self.room_id != *room_id {
            return Err(ProtocolError::WrongRoom);
        }
        if self.seq != log.len() {
            return Err(ProtocolError::Seq {
                expected: log.len(),
                got: self.seq,
            });
        }
        if self.prev_hash != log.head() {
            return Err(ProtocolError::PrevHash { seq: self.seq });
        }
        let input = RoomInput::from_bytes(&self.payload)?;
        let key = match &input {
            RoomInput::Join { key, .. } => {
                if keys.get(self.seat).is_some() {
                    return Err(ProtocolError::SeatTaken(self.seat));
                }
                if let Some(other) = keys.seat_of(key) {
                    return Err(ProtocolError::KeyInUse(other));
                }
                key
            }
            _ => keys
                .get(self.seat)
                .ok_or(ProtocolError::UnknownSeat(self.seat))?,
        };
        self.verify_signature(key)?;
        Ok(input)
    }

    /// Postcard encoding.
    pub fn to_bytes(&self) -> Result<Vec<u8>, ProtocolError> {
        encode(self, "envelope")
    }

    /// Decodes an envelope; trailing bytes and envelopes over [`MAX_ENVELOPE_BYTES`] are
    /// rejected. Does not verify it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(ProtocolError::TooLarge {
                what: "envelope",
                size: bytes.len(),
                max: MAX_ENVELOPE_BYTES,
            });
        }
        decode(bytes, "envelope")
    }

    /// The log entry for this envelope: same `seq` / `prev_hash`, payload = the encoded
    /// envelope (signature included).
    pub fn to_entry(&self) -> Result<LogEntry, ProtocolError> {
        Ok(LogEntry {
            seq: self.seq,
            prev_hash: self.prev_hash,
            payload: self.to_bytes()?,
        })
    }

    /// The envelope stored in `entry`; its `seq` / `prev_hash` must match the entry's.
    pub fn from_entry(entry: &LogEntry) -> Result<Self, ProtocolError> {
        let env = Self::from_bytes(&entry.payload)?;
        if env.seq != entry.seq || env.prev_hash != entry.prev_hash {
            return Err(ProtocolError::EntryMismatch { seq: entry.seq });
        }
        Ok(env)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{test_key, test_name};
    use cipher_cards_core::{Coins, GameId};

    fn genesis() -> RoomGenesis {
        let settings = RoomSettings {
            game: GameId::new("high-card").unwrap(),
            options: vec![10],
            starting_coins: Coins::new(100),
            rejoin_timeout_secs: 60,
            shuffle_rounds: None,
            stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
            connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
        };
        RoomGenesis::new(settings, test_key(0).verifying_key(), test_name(0), [7; 16])
    }

    fn keys() -> SeatKeys {
        let mut keys = SeatKeys::new();
        keys.insert(Seat(0), test_key(0).verifying_key()).unwrap();
        keys.insert(Seat(1), test_key(1).verifying_key()).unwrap();
        keys
    }

    /// A log with one entry and a valid envelope from seat 1 for entry 1.
    fn fixture() -> (RoomId, ActionLog, SignedEnvelope) {
        let room = genesis().room_id().unwrap();
        let mut log = ActionLog::new();
        let first = SignedEnvelope::sign_next(&test_key(0), room, &log, Seat(0), &RoomInput::Start)
            .unwrap();
        log.push(first.to_entry().unwrap()).unwrap();
        let env =
            SignedEnvelope::sign_next(&test_key(1), room, &log, Seat(1), &RoomInput::Act(vec![0]))
                .unwrap();
        (room, log, env)
    }

    #[test]
    fn room_id_commits_to_genesis() {
        let g = genesis();
        assert_eq!(g.room_id(), g.room_id());
        let mut other = g.clone();
        other.nonce[0] ^= 1;
        assert_ne!(g.room_id(), other.room_id());
        let mut other = g.clone();
        other.settings.starting_coins = Coins::new(5);
        assert_ne!(g.room_id(), other.room_id());
        assert_eq!(g.room_id().unwrap().to_string().len(), 64);
    }

    #[test]
    fn valid_envelope_verifies_and_round_trips() {
        let (room, log, env) = fixture();
        assert_eq!(
            env.verify(&room, &log, &keys()),
            Ok(RoomInput::Act(vec![0]))
        );
        let bytes = env.to_bytes().unwrap();
        assert_eq!(SignedEnvelope::from_bytes(&bytes), Ok(env.clone()));
        let entry = env.to_entry().unwrap();
        assert_eq!(SignedEnvelope::from_entry(&entry), Ok(env.clone()));
        let mut moved = entry.clone();
        moved.seq = 9;
        assert_eq!(
            SignedEnvelope::from_entry(&moved),
            Err(ProtocolError::EntryMismatch { seq: 9 })
        );
        let mut trailing = bytes;
        trailing.push(0);
        assert_eq!(
            SignedEnvelope::from_bytes(&trailing),
            Err(ProtocolError::Decode("envelope"))
        );
    }

    #[test]
    fn tampering_with_any_signed_field_breaks_the_signature() {
        let (_, _, env) = fixture();
        let key = test_key(1).verifying_key();
        let mut tampered = Vec::new();
        let mut e = env.clone();
        e.version += 1;
        tampered.push(e);
        let mut e = env.clone();
        e.room_id.0[0] ^= 1;
        tampered.push(e);
        let mut e = env.clone();
        e.seq += 1;
        tampered.push(e);
        let mut e = env.clone();
        e.prev_hash.0[0] ^= 1;
        tampered.push(e);
        let mut e = env.clone();
        e.seat = Seat(0);
        tampered.push(e);
        let mut e = env.clone();
        e.payload = RoomInput::Act(vec![1]).to_bytes().unwrap();
        tampered.push(e);
        let mut e = env.clone();
        let mut sig = e.sig.to_bytes();
        sig[0] ^= 1;
        e.sig = Signature::from_bytes(&sig);
        tampered.push(e);
        for e in tampered {
            assert!(e.verify_signature(&key).is_err(), "{e:?}");
        }
        assert_eq!(env.verify_signature(&key), Ok(()));
    }

    #[test]
    fn verify_rejects_each_kind_of_mismatch() {
        let (room, log, env) = fixture();
        let keys = keys();

        let mut e = env.clone();
        e.payload = RoomInput::Act(vec![1]).to_bytes().unwrap();
        assert_eq!(
            e.verify(&room, &log, &keys),
            Err(ProtocolError::BadSignature { seat: Seat(1) })
        );

        let mut e = env.clone();
        let mut sig = e.sig.to_bytes();
        sig[63] ^= 0x10;
        e.sig = Signature::from_bytes(&sig);
        assert!(matches!(
            e.verify(&room, &log, &keys),
            Err(ProtocolError::BadSignature { .. })
        ));

        let other_room = RoomId([9; 32]);
        assert_eq!(
            env.verify(&other_room, &log, &keys),
            Err(ProtocolError::WrongRoom)
        );
        // Re-signed for another room by the right key: still rejected by room id.
        let resigned = SignedEnvelope::sign(
            &test_key(1),
            other_room,
            env.seq,
            env.prev_hash,
            env.seat,
            env.payload.clone(),
        )
        .unwrap();
        assert_eq!(
            resigned.verify(&room, &log, &keys),
            Err(ProtocolError::WrongRoom)
        );

        let mut e = env.clone();
        e.seq = 2;
        assert_eq!(
            e.verify(&room, &log, &keys),
            Err(ProtocolError::Seq {
                expected: 1,
                got: 2
            })
        );

        let mut e = env.clone();
        e.prev_hash = Digest::ZERO;
        assert_eq!(
            e.verify(&room, &log, &keys),
            Err(ProtocolError::PrevHash { seq: 1 })
        );

        let mut e = env.clone();
        e.version = PROTOCOL_VERSION + 1;
        assert_eq!(
            e.verify(&room, &log, &keys),
            Err(ProtocolError::Version {
                expected: PROTOCOL_VERSION,
                got: PROTOCOL_VERSION + 1
            })
        );

        let mut e = env.clone();
        e.payload = vec![0xff];
        assert_eq!(
            e.verify(&room, &log, &keys),
            Err(ProtocolError::Decode("room input"))
        );
    }

    #[test]
    fn signer_must_hold_the_claimed_seat() {
        let (room, log, env) = fixture();
        // Seat 0's key signing as seat 1.
        let forged = SignedEnvelope::sign(
            &test_key(0),
            room,
            env.seq,
            env.prev_hash,
            Seat(1),
            env.payload.clone(),
        )
        .unwrap();
        assert_eq!(
            forged.verify(&room, &log, &keys()),
            Err(ProtocolError::BadSignature { seat: Seat(1) })
        );
        // A seat with no key.
        let stranger = SignedEnvelope::sign(
            &test_key(5),
            room,
            env.seq,
            env.prev_hash,
            Seat(5),
            env.payload,
        )
        .unwrap();
        assert_eq!(
            stranger.verify(&room, &log, &keys()),
            Err(ProtocolError::UnknownSeat(Seat(5)))
        );
    }

    #[test]
    fn join_is_signed_by_the_new_key_for_a_free_seat() {
        let (room, log, _) = fixture();
        let join = |signer: u8, seat: u8, key: u8| {
            let input = RoomInput::Join {
                key: test_key(key).verifying_key(),
                name: test_name(key),
            };
            SignedEnvelope::sign_next(&test_key(signer), room, &log, Seat(seat), &input).unwrap()
        };
        assert!(matches!(
            join(2, 2, 2).verify(&room, &log, &keys()),
            Ok(RoomInput::Join { .. })
        ));
        assert_eq!(
            join(2, 1, 2).verify(&room, &log, &keys()),
            Err(ProtocolError::SeatTaken(Seat(1)))
        );
        assert_eq!(
            join(1, 2, 1).verify(&room, &log, &keys()),
            Err(ProtocolError::KeyInUse(Seat(1)))
        );
        // Carries key 2 but signed by key 3.
        assert_eq!(
            join(3, 2, 2).verify(&room, &log, &keys()),
            Err(ProtocolError::BadSignature { seat: Seat(2) })
        );
    }

    #[test]
    fn seat_keys_are_one_to_one() {
        let mut keys = keys();
        assert_eq!(
            keys.insert(Seat(1), test_key(4).verifying_key()),
            Err(ProtocolError::SeatTaken(Seat(1)))
        );
        assert_eq!(
            keys.insert(Seat(4), test_key(0).verifying_key()),
            Err(ProtocolError::KeyInUse(Seat(0)))
        );
        assert_eq!(keys.seat_of(&test_key(1).verifying_key()), Some(Seat(1)));
        keys.retain(|s| s != Seat(0));
        assert_eq!(keys.len(), 1);
        assert!(keys.get(Seat(0)).is_none());
    }

    #[test]
    fn envelope_encoding_is_pinned() {
        // Ed25519 signatures are deterministic, so the whole encoding is stable; this pins
        // the wire format across platforms and releases. Change only on purpose.
        // Last changed in M4 (display names): the genesis carries the creator's name.
        let (_, _, env) = fixture();
        let digest = blake3::hash(&env.to_bytes().unwrap());
        assert_eq!(
            digest.to_hex().as_str(),
            "93d8ab9999f1bfd5efde47f307462c129ed70e3f18e9611b95c121d922667015"
        );
    }
}
