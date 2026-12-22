//! Decryption shares with Chaum–Pedersen proofs.
//!
//! A card at a slot of the shuffled deck is `(c1, c2) = (r·G, M + r·PK)` with
//! `PK = Σ pk_i`. Seat `i`'s decryption share is `D_i = sk_i·c1`; with every seat's share,
//! `M = c2 − Σ D_i`. A seat proves its share is honest with a non-interactive
//! Chaum–Pedersen proof that `log_G pk_i = log_{c1} D_i` (Fiat–Shamir over a `merlin`
//! transcript bound to room, hand, seat, slot and the shuffled deck), so a wrong share is
//! rejected as cheating evidence instead of corrupting the card.
//!
//! A private card is dealt by every seat except the recipient publishing its share; the
//! recipient adds its own share locally and is the only one who learns the card. A public
//! card needs every seat's share.

use std::fmt;

use cipher_cards_core::{Seat, SlotId};
use curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::VartimeMultiscalarMul;
use merlin::Transcript;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroize;

use crate::{Ciphertext, PublicKey, SecretKey, TRANSCRIPT_LABEL};

/// Why a decryption share was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ShareError {
    /// The share names another slot than the one it is checked for.
    #[error("share is for another slot")]
    WrongSlot,
    /// The share is not the canonical encoding of a Ristretto255 point.
    #[error("share is not a valid group element")]
    InvalidPoint,
    /// The proof's challenge or response is not a canonical scalar.
    #[error("non-canonical scalar")]
    NonCanonicalScalar,
    /// The Chaum–Pedersen proof does not verify for this key, ciphertext and context.
    #[error("decryption share proof does not verify")]
    BadProof,
}

/// What a decryption share's proof is bound to.
#[derive(Clone, Copy, Debug)]
pub struct ShareContext<'a> {
    /// Room identity supplied by the session (the protocol room id).
    pub room: [u8; 32],
    /// Hand number.
    pub hand: u32,
    /// Seat publishing the share.
    pub seat: Seat,
    /// Slot of the card.
    pub slot: SlotId,
    /// Commitment of the shuffled deck the slot belongs to.
    pub deck: [u8; 32],
    /// The seat's public key for the hand.
    pub key: &'a PublicKey,
    /// The card's ciphertext at `slot` in the shuffled deck.
    pub ciphertext: &'a Ciphertext,
}

impl ShareContext<'_> {
    /// The transcript up to and including the share.
    fn transcript(&self, share: &[u8; 32]) -> Transcript {
        let mut t = Transcript::new(TRANSCRIPT_LABEL);
        t.append_message(b"proof", b"chaum-pedersen");
        t.append_message(b"room", &self.room);
        t.append_u64(b"hand", u64::from(self.hand));
        t.append_u64(b"seat", u64::from(self.seat.index()));
        t.append_u64(b"slot", u64::from(self.slot.index()));
        t.append_message(b"deck", &self.deck);
        t.append_message(b"pk", &self.key.to_bytes());
        t.append_message(b"c1", self.ciphertext.c1().compress().as_bytes());
        t.append_message(b"share", share);
        t
    }
}

/// A Chaum–Pedersen proof that `log_G pk = log_{c1} D`: challenge `c` and response
/// `s = w + c·sk` for commitments `A = w·G`, `B = w·c1`. The verifier recomputes
/// `A = s·G − c·pk` and `B = s·c1 − c·D` and checks that the transcript gives `c` again.
/// Raw bytes; checked by [`DecryptionShare::verify`].
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DleqProof {
    /// Canonical little-endian `c`.
    pub challenge: [u8; 32],
    /// Canonical little-endian `s`.
    pub response: [u8; 32],
}

impl fmt::Debug for DleqProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DleqProof(")?;
        self.challenge
            .iter()
            .chain(&self.response)
            .try_for_each(|b| write!(f, "{b:02x}"))?;
        f.write_str(")")
    }
}

/// One seat's decryption share of the card at `slot`, with its proof. Raw bytes on the
/// wire; [`verify`](Self::verify) validates them.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DecryptionShare {
    /// Slot of the card.
    pub slot: SlotId,
    /// Compressed `D = sk·c1`.
    pub share: [u8; 32],
    /// Proof that `D` uses the same secret as the seat's public key.
    pub proof: DleqProof,
}

impl fmt::Debug for DecryptionShare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DecryptionShare({}, ", self.slot)?;
        self.share.iter().try_for_each(|b| write!(f, "{b:02x}"))?;
        write!(f, ", {:?})", self.proof)
    }
}

impl DecryptionShare {
    /// Checks the share and its proof for `context`; returns the share point `D`.
    /// Variable time: all inputs are public.
    pub fn verify(&self, context: &ShareContext<'_>) -> Result<RistrettoPoint, ShareError> {
        if self.slot != context.slot {
            return Err(ShareError::WrongSlot);
        }
        verify_dleq(
            context.key,
            context.ciphertext.c1(),
            &self.share,
            &self.proof,
            context.transcript(&self.share),
        )
    }
}

/// Checks `proof` that `share` is `sk·base` for the `sk` behind `key`, on transcript `t`
/// (which already holds the share); returns the share point. Variable time: all inputs are
/// public.
pub(crate) fn verify_dleq(
    key: &PublicKey,
    base: &RistrettoPoint,
    share: &[u8; 32],
    proof: &DleqProof,
    t: Transcript,
) -> Result<RistrettoPoint, ShareError> {
    let point = CompressedRistretto(*share)
        .decompress()
        .ok_or(ShareError::InvalidPoint)?;
    let scalar = |bytes: [u8; 32]| -> Result<Scalar, ShareError> {
        Option::from(Scalar::from_canonical_bytes(bytes)).ok_or(ShareError::NonCanonicalScalar)
    };
    let c = scalar(proof.challenge)?;
    let s = scalar(proof.response)?;
    let a = RistrettoPoint::vartime_double_scalar_mul_basepoint(&-c, key.point(), &s);
    let b = RistrettoPoint::vartime_multiscalar_mul([s, -c], [*base, point]);
    if challenge(t, &a, &b) != c {
        return Err(ShareError::BadProof);
    }
    Ok(point)
}

impl SecretKey {
    /// This key's decryption share of `context.ciphertext`, with a proof bound to
    /// `context`. `context.key` must be this key's public key. The nonce is hedged like the
    /// key proof's: derived from the transcript, the secret key and `randomness`, so the
    /// same key and context always give the same share and proof.
    pub fn decryption_share(
        &self,
        context: &ShareContext<'_>,
        randomness: &[u8; 32],
    ) -> DecryptionShare {
        let (share, proof) = self.dleq_share(
            context.ciphertext.c1(),
            |share| context.transcript(share),
            randomness,
        );
        DecryptionShare {
            slot: context.slot,
            share,
            proof,
        }
    }

    /// `sk·base` and a Chaum–Pedersen proof that it uses this key, on the transcript
    /// `transcript(share)` builds. The nonce is hedged: derived from that transcript, the
    /// secret key and `randomness`.
    pub(crate) fn dleq_share(
        &self,
        base: &RistrettoPoint,
        transcript: impl FnOnce(&[u8; 32]) -> Transcript,
        randomness: &[u8; 32],
    ) -> ([u8; 32], DleqProof) {
        let share = (self.expose() * base).compress().to_bytes();
        let t = transcript(&share);

        let mut nonce_t = t.clone();
        let mut secret = self.expose().to_bytes();
        nonce_t.append_message(b"witness", &secret);
        secret.zeroize();
        nonce_t.append_message(b"randomness", randomness);
        let mut wide = [0u8; 64];
        nonce_t.challenge_bytes(b"nonce", &mut wide);
        let mut nonce = Scalar::from_bytes_mod_order_wide(&wide);
        wide.zeroize();

        let a = RistrettoPoint::mul_base(&nonce);
        let b = nonce * base;
        let c = challenge(t, &a, &b);
        let response = nonce + c * self.expose();
        nonce.zeroize();
        let proof = DleqProof {
            challenge: c.to_bytes(),
            response: response.to_bytes(),
        };
        (share, proof)
    }

    /// `sk·c1`: this key's share of `ciphertext`, kept local (the recipient's last step).
    pub(crate) fn local_share(&self, ciphertext: &Ciphertext) -> RistrettoPoint {
        self.expose() * ciphertext.c1()
    }
}

/// The Fiat–Shamir challenge for commitments `A`, `B` on a transcript that holds the share.
fn challenge(mut t: Transcript, a: &RistrettoPoint, b: &RistrettoPoint) -> Scalar {
    t.append_message(b"A", a.compress().as_bytes());
    t.append_message(b"B", b.compress().as_bytes());
    let mut wide = [0u8; 64];
    t.challenge_bytes(b"c", &mut wide);
    Scalar::from_bytes_mod_order_wide(&wide)
}
