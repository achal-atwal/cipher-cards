//! Trustless mental-poker dealer (architecture §6): ElGamal on Ristretto255 with a joint
//! key, Barnett–Smart style, behind the [`Dealer`](cipher_cards_dealer::Dealer) trait.
//!
//! Every seated peer runs a [`MentalDealer`]; the dealers talk only through
//! [`DealerMsg`](cipher_cards_dealer::DealerMsg)s whose body is a postcard [`MentalMsg`].
//!
//! Implemented:
//! - **Key setup** (M2 step 1). Each seat publishes a fresh per-hand public key with a
//!   Schnorr proof of knowledge of its secret ([`KeyShare`], Fiat–Shamir over a `merlin`
//!   transcript bound to room, hand, seat and seats). Every dealer verifies every share and
//!   aggregates the hand's [`JointKey`] `PK = Σ pk_i`; [`JointKey::from_shares`] does the
//!   same from public data alone.
//! - **Card encoding and the initial deck** (M2 step 2). Each card is a fixed group point
//!   ([`card_point`], [`CardPoints`]); the hand's [`EncryptedDeck::initial`] encrypts the
//!   canonical deck under `PK` with public, deterministic randomness, so anyone can
//!   recompute and check it.
//!
//! - **Shuffle** (M2 step 3). Each seat in turn re-randomizes and permutes the latest deck
//!   ([`ShuffleWitness`]) and publishes a [`ShuffleMsg`] naming its input by commitment,
//!   with a zero-knowledge proof behind the swappable [`ShuffleProofSystem`] interface:
//!   [`CutAndChoose`] (Fiat–Shamir, `k` rounds, soundness `2^-k`) now, Bayer–Groth later.
//!   [`HandVerifier`] checks a hand's whole public transcript without secrets.
//!
//! - **Deal** (M2 step 4). Cards leave the shuffled deck through [`DecryptionShare`]s, each
//!   with a Chaum–Pedersen proof bound to room, hand, seat, slot and the shuffled deck. A
//!   private card gets every share except its recipient's, who adds its own locally and is
//!   the only one to learn it ([`DealerOutput::Private`](cipher_cards_dealer::DealerOutput));
//!   a public card gets every share; opening an owned card (Bluff's challenge) needs only
//!   the owner's. Each dealer publishes one [`SharesMsg`] per task.
//!
//! - **Picks** (M5). A random choice among public slots (Bhabhi's draw from the waste
//!   pile) needs no shuffle: each seat publishes its hand key applied to a hashed point,
//!   with the same Chaum–Pedersen proof ([`PickMsg`]), and the sum picks the slot
//!   ([`picked`]). Nobody can predict or steer it while one seat is honest.
//!
//! - **Hand-overs** (M5 step 5a). A face-down card moves from its holder to another seat
//!   so only the receiver learns it: the holder re-encrypts what is left of the card under
//!   the receiver's key and proves it is the same card ([`Handover`], [`TransferMsg`]);
//!   anyone can check the proof. The receiver can hand it on or open it alone.
//!
//! Shuffle proofs run their independent rounds through an [`Executor`] (M7 PR 6):
//! [`Sequential`] by default, or the caller's worker threads
//! ([`MentalDealer::set_executor`], [`HandVerifier::set_executor`]). Proofs are the same
//! bytes either way.
//!
//! Pure: no I/O, clock, threads or OS randomness; the session supplies a secret seed and,
//! optionally, an executor.

mod dealer;
mod deck;
#[cfg(test)]
mod deck_tests;
mod executor;
mod handover;
#[cfg(test)]
mod handover_tests;
mod keys;
mod msg;
mod pick;
#[cfg(test)]
mod pick_tests;
#[cfg(test)]
mod props;
mod share;
#[cfg(test)]
mod share_tests;
mod shuffle;
#[cfg(test)]
mod shuffle_tests;
#[cfg(test)]
mod tests;
mod verifier;

pub use dealer::MentalDealer;
pub use deck::{card_point, CardPoints, Ciphertext, EncryptedDeck};
pub use executor::{Executor, Sequential};
pub use handover::{Handover, HandoverContext, HandoverProof};
pub use keys::{
    JointKey, KeyContext, KeyError, KeyShare, PublicKey, SchnorrProof, SecretKey, TRANSCRIPT_LABEL,
};
pub use msg::{MentalMsg, SharesMsg, ShuffleMsg, TransferMsg};
pub use pick::{picked, PickContext, PickMsg};
pub use share::{DecryptionShare, DleqProof, ShareContext, ShareError};
pub use shuffle::{
    CutAndChoose, CutAndChooseProof, Opening, ShuffleError, ShuffleProof, ShuffleProofConfig,
    ShuffleProofSystem, ShuffleStatement, ShuffleWitness, DEFAULT_ROUNDS, MAX_ROUNDS, MIN_ROUNDS,
};
pub use verifier::{HandVerifier, OpenError};
