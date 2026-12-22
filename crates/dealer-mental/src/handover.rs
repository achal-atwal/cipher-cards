//! Handing a face-down card from one seat to another
//! ([`DealerTask::Transfer`](cipher_cards_core::DealerTask::Transfer)).
//!
//! A card dealt privately to seat `O` is `(c1, c2)` with every other seat's decryption share
//! published, so what is left, `H = (c1, c2 − Σ_{j≠O} D_j)`, is an ElGamal encryption of the
//! card point `M` under `O`'s key alone (`M = H2 − sk_O·H1`). To give the card to seat `N`,
//! `O` re-encrypts it under `N`'s key with fresh randomness `k`:
//! `T = (k·G, H2 − sk_O·H1 + k·pk_N)`, and proves in zero knowledge that it did:
//! knowledge of `x` and `k` with `pk_O = x·G`, `T1 = k·G` and `T2 − H2 = k·pk_N − x·H1`
//! (a Schnorr-style proof of three linear relations, Fiat–Shamir over a `merlin`
//! transcript bound to room, hand, both seats, slot, the shuffled deck, both keys, `H` and
//! `T`). Anyone can check it from public data, so a bad hand-over is evidence against `O`.
//!
//! Only `N` can decrypt `T` (`M = T2 − sk_N·T1`); every other seat sees an encryption under
//! a key it does not hold (DDH). `O` knew the card already. `T` becomes the slot's held
//! ciphertext, so the card can be handed on again the same way, and opened later by its
//! holder alone with one decryption share of `T`.

use std::fmt;

use cipher_cards_core::{Seat, SlotId};
use curve25519_dalek::ristretto::RistrettoPoint;
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::VartimeMultiscalarMul;
use merlin::Transcript;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::{Ciphertext, PublicKey, SecretKey, ShareError, TRANSCRIPT_LABEL};

/// What a hand-over and its proof are bound to.
#[derive(Clone, Copy, Debug)]
pub struct HandoverContext<'a> {
    /// Room identity supplied by the session (the protocol room id).
    pub room: [u8; 32],
    /// Hand number.
    pub hand: u32,
    /// Seat handing the card over (its current holder).
    pub from: Seat,
    /// Seat receiving it.
    pub to: Seat,
    /// Slot of the card.
    pub slot: SlotId,
    /// Commitment of the shuffled deck the slot belongs to.
    pub deck: [u8; 32],
    /// `from`'s public key for the hand.
    pub from_key: &'a PublicKey,
    /// `to`'s public key for the hand.
    pub to_key: &'a PublicKey,
    /// The card's held ciphertext: an encryption under `from_key` alone.
    pub held: &'a Ciphertext,
}

impl HandoverContext<'_> {
    /// The transcript up to and including the new ciphertext.
    fn transcript(&self, ciphertext: &Ciphertext) -> Transcript {
        let mut t = Transcript::new(TRANSCRIPT_LABEL);
        t.append_message(b"proof", b"handover");
        t.append_message(b"room", &self.room);
        t.append_u64(b"hand", u64::from(self.hand));
        t.append_u64(b"from", u64::from(self.from.index()));
        t.append_u64(b"to", u64::from(self.to.index()));
        t.append_u64(b"slot", u64::from(self.slot.index()));
        t.append_message(b"deck", &self.deck);
        t.append_message(b"pk from", &self.from_key.to_bytes());
        t.append_message(b"pk to", &self.to_key.to_bytes());
        t.append_message(b"held", &self.held.to_bytes());
        t.append_message(b"ciphertext", &ciphertext.to_bytes());
        t
    }
}

/// The proof of a [`Handover`]: challenge `c` and responses `s_x = a + c·x`, `s_k = b + c·k`
/// for commitments `A1 = a·G`, `A2 = b·G`, `A3 = b·pk_to − a·H1`. The verifier recomputes
/// `A1 = s_x·G − c·pk_from`, `A2 = s_k·G − c·T1`, `A3 = s_k·pk_to − s_x·H1 − c·(T2 − H2)`
/// and checks that the transcript gives `c` again. Raw bytes.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HandoverProof {
    /// Canonical little-endian `c`.
    pub challenge: [u8; 32],
    /// Canonical little-endian `s_x`.
    pub key_response: [u8; 32],
    /// Canonical little-endian `s_k`.
    pub nonce_response: [u8; 32],
}

impl fmt::Debug for HandoverProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HandoverProof(")?;
        self.challenge
            .iter()
            .chain(&self.key_response)
            .chain(&self.nonce_response)
            .try_for_each(|b| write!(f, "{b:02x}"))?;
        f.write_str(")")
    }
}

/// One card handed over: the slot, the receiving seat, the card re-encrypted under its key,
/// and the proof.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handover {
    /// Slot of the card.
    pub slot: SlotId,
    /// Receiving seat.
    pub to: Seat,
    /// `T`: the card under the receiver's key.
    pub ciphertext: Ciphertext,
    /// Proof that `T` holds the same card as the held ciphertext.
    pub proof: HandoverProof,
}

impl Handover {
    /// Checks the hand-over and its proof for `context`. Variable time: all inputs are
    /// public.
    pub fn verify(&self, context: &HandoverContext<'_>) -> Result<(), ShareError> {
        if self.slot != context.slot || self.to != context.to {
            return Err(ShareError::WrongSlot);
        }
        let scalar = |bytes: [u8; 32]| -> Result<Scalar, ShareError> {
            Option::from(Scalar::from_canonical_bytes(bytes)).ok_or(ShareError::NonCanonicalScalar)
        };
        let c = scalar(self.proof.challenge)?;
        let sx = scalar(self.proof.key_response)?;
        let sk = scalar(self.proof.nonce_response)?;
        let (t1, t2) = (self.ciphertext.c1(), self.ciphertext.c2());
        let (h1, h2) = (context.held.c1(), context.held.c2());
        let a1 =
            RistrettoPoint::vartime_double_scalar_mul_basepoint(&-c, context.from_key.point(), &sx);
        let a2 = RistrettoPoint::vartime_double_scalar_mul_basepoint(&-c, t1, &sk);
        let a3 = RistrettoPoint::vartime_multiscalar_mul(
            [sk, -sx, -c, c],
            [*context.to_key.point(), *h1, *t2, *h2],
        );
        if challenge(context.transcript(&self.ciphertext), &a1, &a2, &a3) != c {
            return Err(ShareError::BadProof);
        }
        Ok(())
    }
}

impl SecretKey {
    /// Hands the card held under this key (`context.held`, `context.from_key` this key's
    /// public key) to `context.to`. Hedged and deterministic like
    /// [`decryption_share`](SecretKey::decryption_share): `k` and the proof nonces come
    /// from the context, the secret key and `randomness`.
    pub fn hand_over(&self, context: &HandoverContext<'_>, randomness: &[u8; 32]) -> Handover {
        let x = self.expose();
        let mut seed = context.transcript(context.held);
        let mut secret = x.to_bytes();
        seed.append_message(b"witness", &secret);
        secret.zeroize();
        seed.append_message(b"randomness", randomness);
        let mut k = wide_scalar(&mut seed.clone(), b"k");

        let card = context.held.c2() - x * context.held.c1();
        let ciphertext = Ciphertext::encrypt(&card, context.to_key.point(), &k);
        let t = context.transcript(&ciphertext);

        let mut a = wide_scalar(&mut seed.clone(), b"nonce x");
        let mut b = wide_scalar(&mut seed, b"nonce k");
        let a1 = RistrettoPoint::mul_base(&a);
        let a2 = RistrettoPoint::mul_base(&b);
        let a3 = b * context.to_key.point() - a * context.held.c1();
        let c = challenge(t, &a1, &a2, &a3);
        let key_response = a + c * x;
        let nonce_response = b + c * k;
        a.zeroize();
        b.zeroize();
        k.zeroize();
        Handover {
            slot: context.slot,
            to: context.to,
            ciphertext,
            proof: HandoverProof {
                challenge: c.to_bytes(),
                key_response: key_response.to_bytes(),
                nonce_response: nonce_response.to_bytes(),
            },
        }
    }

    /// The card point under this key in `ciphertext` (`c2 − sk·c1`): the receiver's
    /// decryption of a hand-over.
    pub(crate) fn decrypt(&self, ciphertext: &Ciphertext) -> RistrettoPoint {
        ciphertext.c2() - self.expose() * ciphertext.c1()
    }
}

/// 64 challenge bytes under `label`, reduced mod ℓ.
fn wide_scalar(t: &mut Transcript, label: &'static [u8]) -> Scalar {
    let mut wide = [0u8; 64];
    t.challenge_bytes(label, &mut wide);
    let s = Scalar::from_bytes_mod_order_wide(&wide);
    wide.zeroize();
    s
}

/// The Fiat–Shamir challenge for commitments `A1`, `A2`, `A3` on a transcript that holds
/// the new ciphertext.
fn challenge(
    mut t: Transcript,
    a1: &RistrettoPoint,
    a2: &RistrettoPoint,
    a3: &RistrettoPoint,
) -> Scalar {
    t.append_message(b"A1", a1.compress().as_bytes());
    t.append_message(b"A2", a2.compress().as_bytes());
    t.append_message(b"A3", a3.compress().as_bytes());
    wide_scalar(&mut t, b"c")
}
