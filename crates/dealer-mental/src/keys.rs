//! Per-hand ElGamal keys on Ristretto255, the Schnorr proof that a seat knows its secret
//! key, and the joint key `PK = Σ pk_i`.
//!
//! A seat's [`KeyShare`] is its public key plus a non-interactive Schnorr proof of knowledge
//! (Fiat–Shamir over a [`merlin`] transcript). The proof is bound to a [`KeyContext`] (room,
//! hand, seat and the hand's seats), so it cannot be replayed for another seat, hand or
//! room. Requiring the proof stops a rogue-key attack: a seat cannot publish
//! `pk = x·G − Σ others` to control the joint key, because it would not know that key's
//! secret.

use std::collections::BTreeMap;
use std::fmt;

use cipher_cards_core::{Seat, SeatSet};
use cipher_cards_dealer::DealError;
use curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::IsIdentity;
use merlin::Transcript;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroize;

/// Domain label of every `dealer-mental` transcript; bump the version on any change to what
/// the transcript absorbs.
pub const TRANSCRIPT_LABEL: &[u8] = b"cipher-cards dealer-mental v1";

/// Why a key share or joint key was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum KeyError {
    /// The bytes are not the canonical encoding of a Ristretto255 point.
    #[error("not a valid group element")]
    InvalidPoint,
    /// The key is the identity element (secret key zero).
    #[error("identity public key")]
    IdentityKey,
    /// The proof response is not a canonical scalar.
    #[error("non-canonical scalar")]
    NonCanonicalScalar,
    /// The Schnorr proof does not verify for this key and context.
    #[error("proof of knowledge does not verify")]
    BadProof,
}

/// What a key share's proof is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyContext {
    /// Room identity supplied by the session (the protocol room id); separates rooms.
    pub room: [u8; 32],
    /// Hand number; keys are fresh every hand.
    pub hand: u32,
    /// Seat that owns the key.
    pub seat: Seat,
    /// Seats in the hand (every one of them contributes a key).
    pub seats: SeatSet,
}

impl KeyContext {
    /// The transcript up to (not including) the prover's key: label, proof kind and context.
    fn transcript(&self) -> Transcript {
        let mut t = Transcript::new(TRANSCRIPT_LABEL);
        t.append_message(b"proof", b"schnorr-pok");
        t.append_message(b"room", &self.room);
        t.append_u64(b"hand", u64::from(self.hand));
        t.append_u64(b"seat", u64::from(self.seat.index()));
        let seats: Vec<u8> = self.seats.iter().map(|s| s.index()).collect();
        t.append_message(b"seats", &seats);
        t
    }
}

/// A seat's secret key for one hand. Never serialized, cloned or printed; wiped on drop.
pub struct SecretKey(Scalar);

impl SecretKey {
    /// The key derived from 64 uniformly random bytes (reduced mod the group order). `None`
    /// for the zero scalar, which has negligible probability.
    pub fn from_uniform_bytes(bytes: &[u8; 64]) -> Option<Self> {
        let scalar = Scalar::from_bytes_mod_order_wide(bytes);
        (scalar != Scalar::ZERO).then_some(SecretKey(scalar))
    }

    /// The matching public key `sk·G`.
    pub fn public_key(&self) -> PublicKey {
        PublicKey(RistrettoPoint::mul_base(&self.0))
    }

    /// The scalar, for proofs and decryption inside this crate; never copied out.
    pub(crate) fn expose(&self) -> &Scalar {
        &self.0
    }

    /// Proves knowledge of this key for `context`. The nonce is derived from the transcript,
    /// the secret key and 32 caller-supplied random bytes (hedged: still safe if
    /// `randomness` repeats, as long as the context or key differs).
    pub fn prove(&self, context: &KeyContext, randomness: &[u8; 32]) -> KeyShare {
        let public = self.public_key().to_bytes();
        let mut t = context.transcript();
        t.append_message(b"pk", &public);

        let mut nonce_t = t.clone();
        let mut secret = self.0.to_bytes();
        nonce_t.append_message(b"witness", &secret);
        secret.zeroize();
        nonce_t.append_message(b"randomness", randomness);
        let mut wide = [0u8; 64];
        nonce_t.challenge_bytes(b"nonce", &mut wide);
        let mut nonce = Scalar::from_bytes_mod_order_wide(&wide);
        wide.zeroize();

        let commitment = RistrettoPoint::mul_base(&nonce).compress().to_bytes();
        let challenge = challenge(t, &commitment);
        let response = (nonce + challenge * self.0).to_bytes();
        nonce.zeroize();
        KeyShare {
            public,
            proof: SchnorrProof {
                commitment,
                response,
            },
        }
    }
}

impl Drop for SecretKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(..)")
    }
}

/// The Fiat–Shamir challenge for commitment `R` on a transcript that already holds the key.
fn challenge(mut t: Transcript, commitment: &[u8; 32]) -> Scalar {
    t.append_message(b"R", commitment);
    let mut wide = [0u8; 64];
    t.challenge_bytes(b"c", &mut wide);
    Scalar::from_bytes_mod_order_wide(&wide)
}

/// A validated public key: a canonical, non-identity Ristretto255 point.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PublicKey(RistrettoPoint);

impl PublicKey {
    /// Decodes and validates a 32-byte compressed key.
    pub fn from_bytes(bytes: &[u8; 32]) -> Result<Self, KeyError> {
        let point = CompressedRistretto(*bytes)
            .decompress()
            .ok_or(KeyError::InvalidPoint)?;
        if point.is_identity() {
            return Err(KeyError::IdentityKey);
        }
        Ok(PublicKey(point))
    }

    /// The canonical 32-byte encoding.
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0.compress().to_bytes()
    }

    /// The group element (for encryption in later steps).
    pub fn point(&self) -> &RistrettoPoint {
        &self.0
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey(")?;
        self.to_bytes()
            .iter()
            .try_for_each(|b| write!(f, "{b:02x}"))?;
        write!(f, ")")
    }
}

/// A Schnorr proof of knowledge of `sk` for `pk = sk·G`: commitment `R = r·G` and response
/// `s = r + c·sk`, with challenge `c` from the transcript. Raw bytes; checked by
/// [`KeyShare::verify`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SchnorrProof {
    /// Compressed `R`.
    pub commitment: [u8; 32],
    /// Canonical little-endian `s`.
    pub response: [u8; 32],
}

/// What a seat publishes in key setup: its compressed public key and the proof that it
/// knows the secret key. Raw bytes on the wire; [`verify`](Self::verify) validates them.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyShare {
    /// Compressed public key.
    pub public: [u8; 32],
    /// Proof of knowledge of its secret key.
    pub proof: SchnorrProof,
}

impl KeyShare {
    /// Checks the key and the proof for `context`; returns the validated key.
    /// Verifies `s·G − c·pk == R` (variable time: all inputs are public).
    pub fn verify(&self, context: &KeyContext) -> Result<PublicKey, KeyError> {
        let pk = PublicKey::from_bytes(&self.public)?;
        let s: Option<Scalar> = Scalar::from_canonical_bytes(self.proof.response).into();
        let s = s.ok_or(KeyError::NonCanonicalScalar)?;
        let mut t = context.transcript();
        t.append_message(b"pk", &self.public);
        let c = challenge(t, &self.proof.commitment);
        let r = RistrettoPoint::vartime_double_scalar_mul_basepoint(&-c, &pk.0, &s);
        if r.compress().to_bytes() != self.proof.commitment {
            return Err(KeyError::BadProof);
        }
        Ok(pk)
    }
}

/// The hand's joint ElGamal key `PK = Σ pk_i` over every seat's verified key. Nobody knows
/// its secret unless every seat colludes.
#[derive(Clone, PartialEq, Eq)]
pub struct JointKey {
    hand: u32,
    keys: BTreeMap<Seat, PublicKey>,
    joint: PublicKey,
}

impl JointKey {
    /// Aggregates the verified keys of hand `hand` (one per seat). Rejects an empty set and
    /// an identity sum.
    pub fn aggregate(hand: u32, keys: BTreeMap<Seat, PublicKey>) -> Result<Self, KeyError> {
        let sum: RistrettoPoint = keys.values().map(|k| k.0).sum();
        if keys.is_empty() || sum.is_identity() {
            return Err(KeyError::IdentityKey);
        }
        Ok(JointKey {
            hand,
            keys,
            joint: PublicKey(sum),
        })
    }

    /// Verifies a hand's whole key setup from public data alone (a replaying peer or a
    /// spectator): `shares` must hold exactly one valid share per seat of `seats`, each
    /// proved for `room`, `hand`, its seat and `seats`. Returns the joint key.
    pub fn from_shares(
        room: [u8; 32],
        hand: u32,
        seats: &SeatSet,
        shares: &BTreeMap<Seat, KeyShare>,
    ) -> Result<Self, DealError> {
        let invalid = |seat: Seat, reason: String| DealError::InvalidMessage { seat, reason };
        if let Some(&extra) = shares.keys().find(|&&s| !seats.contains(s)) {
            return Err(DealError::UnknownSeat(extra));
        }
        let mut keys = BTreeMap::new();
        for seat in seats.iter() {
            let share = shares
                .get(&seat)
                .ok_or_else(|| invalid(seat, "missing key share".into()))?;
            let context = KeyContext {
                room,
                hand,
                seat,
                seats: seats.clone(),
            };
            let pk = share
                .verify(&context)
                .map_err(|e| invalid(seat, e.to_string()))?;
            keys.insert(seat, pk);
        }
        let last = seats.iter().last().unwrap_or(Seat(0));
        JointKey::aggregate(hand, keys).map_err(|e| invalid(last, format!("joint key: {e}")))
    }

    /// Hand number.
    pub fn hand(&self) -> u32 {
        self.hand
    }

    /// The joint public key.
    pub fn public(&self) -> &PublicKey {
        &self.joint
    }

    /// Each seat's key, in seat order.
    pub fn keys(&self) -> &BTreeMap<Seat, PublicKey> {
        &self.keys
    }

    /// Seats that contributed.
    pub fn seats(&self) -> SeatSet {
        self.keys.keys().copied().collect()
    }
}

impl fmt::Debug for JointKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JointKey")
            .field("hand", &self.hand)
            .field("joint", &self.joint)
            .field("seats", &self.keys.len())
            .finish()
    }
}

#[cfg(test)]
impl SecretKey {
    pub(crate) fn scalar(&self) -> Scalar {
        self.0
    }
}
