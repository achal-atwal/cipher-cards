//! [`MentalMsg`]: the body of a `dealer-mental` [`DealerMsg`].

use cipher_cards_core::Seat;
use cipher_cards_dealer::{DealError, DealerMsg};
use serde::{Deserialize, Serialize};

use crate::{Ciphertext, DecryptionShare, Handover, KeyShare, PickMsg, ShuffleProof};

/// One mental-poker dealer message, postcard-encoded as the [`DealerMsg::body`]. The hand
/// number travels in the [`DealerMsg`]; the sender is the seat that signed the envelope
/// carrying it. Variant order is part of the wire format: new variants are appended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MentalMsg {
    /// Key setup: the sender's public key for the hand and its proof of knowledge.
    KeyShare(KeyShare),
    /// Shuffle: the sender's re-randomized, permuted deck and its proof. Seats shuffle one
    /// after another in seat order, each starting from the previous output.
    Shuffle(ShuffleMsg),
    /// Decryption shares: the sender's shares for one dealer task (a deal round or an
    /// open), once the deck is shuffled.
    Shares(SharesMsg),
    /// Pick share: the sender's contribution to one random pick among public slots.
    Pick(PickMsg),
    /// Hand-overs: face-down cards the sender holds, each re-encrypted to its new holder
    /// with a proof, for one transfer task.
    Transfer(TransferMsg),
    /// Held shares: the holder's decryption shares of handed-over cards' held ciphertexts,
    /// to open them (one task).
    HeldShares(SharesMsg),
}

/// One seat's hand-overs for one transfer task, each slot at most once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferMsg {
    /// The cards handed over.
    pub handovers: Vec<Handover>,
}

/// One seat's decryption shares for one dealer task, in task order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharesMsg {
    /// One share per slot, each slot at most once.
    pub shares: Vec<DecryptionShare>,
}

/// One seat's shuffle of the hand's current deck.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShuffleMsg {
    /// Commitment ([`EncryptedDeck::commitment`](crate::EncryptedDeck::commitment)) of the
    /// deck that was shuffled: the initial deck for the first seat, then the previous
    /// seat's output.
    pub input: [u8; 32],
    /// The shuffled deck, in slot order.
    pub output: Vec<Ciphertext>,
    /// Proof that `output` is a shuffle of the input deck.
    pub proof: ShuffleProof,
}

impl MentalMsg {
    /// The dealer message from `seat` for hand `hand`.
    pub fn to_dealer_msg(&self, seat: Seat, hand: u32) -> Result<DealerMsg, DealError> {
        let body = postcard::to_allocvec(self).map_err(|_| DealError::InvalidMessage {
            seat,
            reason: "cannot encode".into(),
        })?;
        Ok(DealerMsg { hand, body })
    }

    /// Decodes the body of `msg` from `from`; trailing bytes are rejected.
    pub fn from_dealer_msg(from: Seat, msg: &DealerMsg) -> Result<Self, DealError> {
        match postcard::take_from_bytes::<MentalMsg>(&msg.body) {
            Ok((decoded, [])) => Ok(decoded),
            _ => Err(DealError::InvalidMessage {
                seat: from,
                reason: "undecodable message".into(),
            }),
        }
    }
}
