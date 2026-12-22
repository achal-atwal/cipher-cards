//! Random picks among public slots ([`DealerTask::Pick`](cipher_cards_core::DealerTask::Pick)).
//!
//! The candidates of a pick are face up already, so nothing has to be hidden or shuffled:
//! the dealers only need a random value that no seat can predict or steer. Each seat
//! publishes `P_i = sk_i·H`, where `H` is a group point hashed from room, hand, pick number
//! and candidates and `sk_i` is the secret behind the key share it committed to at the start
//! of the hand, with a Chaum–Pedersen proof that `log_G pk_i = log_H P_i` (the same proof as
//! a decryption share). `P_i` is fixed by the committed key, so a seat cannot choose it; the
//! sum `Σ P_i = sk·H` is unknown until every seat's share is in, so no seat can predict it
//! while any other seat is honest. The pick is a hash of the sum reduced to an index.
//!
//! A seat that has seen every other share can compute the result before publishing its own
//! and withhold it, but that only stalls the hand (and gets the seat timed out), exactly as
//! withholding a decryption share does; it cannot pick another card.

use cipher_cards_core::{Seat, SlotId};
use curve25519_dalek::ristretto::RistrettoPoint;
use merlin::Transcript;
use serde::{Deserialize, Serialize};

use crate::share::verify_dleq;
use crate::{DleqProof, PublicKey, SecretKey, ShareError, TRANSCRIPT_LABEL};

/// One seat's share of a pick, with its proof.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PickMsg {
    /// The hand's pick number ([`DealerTask::Pick::pick`](cipher_cards_core::DealerTask::Pick)).
    pub pick: u32,
    /// The candidates, in task order.
    pub slots: Vec<SlotId>,
    /// Compressed `P = sk·H`.
    pub share: [u8; 32],
    /// Proof that `P` uses the same secret as the seat's public key.
    pub proof: DleqProof,
}

/// What a pick share and its proof are bound to.
#[derive(Clone, Copy, Debug)]
pub struct PickContext<'a> {
    /// Room identity supplied by the session (the protocol room id).
    pub room: [u8; 32],
    /// Hand number.
    pub hand: u32,
    /// Seat publishing the share.
    pub seat: Seat,
    /// The hand's pick number.
    pub pick: u32,
    /// The candidates, in task order.
    pub slots: &'a [SlotId],
    /// The seat's public key for the hand.
    pub key: &'a PublicKey,
}

/// The pick's transcript prefix: room, hand, pick number and candidates (not the seat).
fn pick_transcript(room: &[u8; 32], hand: u32, pick: u32, slots: &[SlotId]) -> Transcript {
    let mut t = Transcript::new(TRANSCRIPT_LABEL);
    t.append_message(b"pick", b"random pick");
    t.append_message(b"room", room);
    t.append_u64(b"hand", u64::from(hand));
    t.append_u64(b"pick number", u64::from(pick));
    t.append_u64(b"candidates", slots.len() as u64);
    for slot in slots {
        t.append_u64(b"slot", u64::from(slot.index()));
    }
    t
}

impl PickContext<'_> {
    /// The pick's base point `H`, the same for every seat.
    pub fn base(&self) -> RistrettoPoint {
        let mut t = pick_transcript(&self.room, self.hand, self.pick, self.slots);
        let mut wide = [0u8; 64];
        t.challenge_bytes(b"base", &mut wide);
        RistrettoPoint::from_uniform_bytes(&wide)
    }

    /// The proof transcript up to and including the share.
    fn transcript(&self, share: &[u8; 32]) -> Transcript {
        let mut t = pick_transcript(&self.room, self.hand, self.pick, self.slots);
        t.append_message(b"proof", b"chaum-pedersen");
        t.append_u64(b"seat", u64::from(self.seat.index()));
        t.append_message(b"pk", &self.key.to_bytes());
        t.append_message(b"share", share);
        t
    }
}

impl PickMsg {
    /// Checks the share and its proof for `context`; returns the share point `P`.
    /// Variable time: all inputs are public.
    pub fn verify(&self, context: &PickContext<'_>) -> Result<RistrettoPoint, ShareError> {
        if self.pick != context.pick || self.slots != context.slots {
            return Err(ShareError::WrongSlot);
        }
        verify_dleq(
            context.key,
            &context.base(),
            &self.share,
            &self.proof,
            context.transcript(&self.share),
        )
    }
}

impl SecretKey {
    /// This key's share of the pick in `context` (`context.key` must be this key's public
    /// key). Deterministic like [`decryption_share`](SecretKey::decryption_share).
    pub fn pick_share(&self, context: &PickContext<'_>, randomness: &[u8; 32]) -> PickMsg {
        let (share, proof) = self.dleq_share(
            &context.base(),
            |share| context.transcript(share),
            randomness,
        );
        PickMsg {
            pick: context.pick,
            slots: context.slots.to_vec(),
            share,
            proof,
        }
    }

    /// The point `P = sk·H` of this key's share of the pick in `context`.
    pub(crate) fn pick_point(&self, context: &PickContext<'_>) -> RistrettoPoint {
        self.expose() * context.base()
    }
}

/// The candidate the pick chooses, given the sum of every seat's share point. Uniform up to
/// a bias below `len / 2^128`.
pub fn picked(
    room: &[u8; 32],
    hand: u32,
    pick: u32,
    slots: &[SlotId],
    sum: &RistrettoPoint,
) -> Option<SlotId> {
    let len = u128::try_from(slots.len()).ok().filter(|&n| n > 0)?;
    let mut t = pick_transcript(room, hand, pick, slots);
    t.append_message(b"sum", sum.compress().as_bytes());
    let mut bytes = [0u8; 16];
    t.challenge_bytes(b"index", &mut bytes);
    let index = usize::try_from(u128::from_le_bytes(bytes) % len).ok()?;
    slots.get(index).copied()
}
