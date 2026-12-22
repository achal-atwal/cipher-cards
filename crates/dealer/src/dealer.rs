//! The [`Dealer`] trait and the messages it consumes and produces.

use std::fmt;

use cipher_cards_core::{
    Card, DealerTask, DeckSpec, Revealed, Room, Seat, SeatSet, ShuffleRounds, SlotId,
};
use serde::{Deserialize, Serialize};

use crate::DealError;

/// What a hand is dealt from: its number, deck, seats and shuffle rounds. The session
/// passes it to the dealer ([`DealerInput::Shuffle`]) whenever the room starts a new hand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandSetup {
    /// [`Room::hand_number`] of the hand.
    pub hand: u32,
    /// Deck to shuffle ([`GameInstance::deck`](cipher_cards_core::GameInstance::deck)).
    pub deck: DeckSpec,
    /// Seats in the hand.
    pub seats: SeatSet,
    /// Proof rounds for a mental-poker shuffle ([`Room::shuffle_rounds`]: the host's
    /// override, else the game's default). The same on every peer, because it comes from
    /// the logged room state. Dealers without shuffle proofs ignore it.
    pub shuffle_rounds: ShuffleRounds,
}

impl HandSetup {
    /// The setup of `room`'s current hand, or `None` before the game starts.
    pub fn for_room(room: &Room) -> Result<Option<Self>, DealError> {
        let Some(game) = room.game() else {
            return Ok(None);
        };
        Ok(Some(HandSetup {
            hand: room.hand_number(),
            deck: game.deck()?,
            seats: room.seats().clone(),
            shuffle_rounds: room.settings().shuffle_rounds_for(&game.meta()),
        }))
    }
}

/// A message between the dealers of one room's peers (e.g. mental-poker keys, shuffles,
/// decryption shares). The body is defined by the dealer implementation; it never carries a
/// plaintext private card.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DealerMsg {
    /// Hand the message belongs to.
    pub hand: u32,
    /// Implementation-defined payload.
    pub body: Vec<u8>,
}

/// An input to a [`Dealer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DealerInput {
    /// A new hand starts: set up and shuffle its deck. Forgets the previous hand.
    Shuffle(HandSetup),
    /// The room's front [`DealerTask`] (`Room::dealer_task`). Passed once; the next task is
    /// passed after this one's [`DealerOutput::Done`] has been applied to the room.
    Task(DealerTask),
    /// A message from the dealer of `from` (already checked to be signed by that seat).
    Message {
        /// Sender seat.
        from: Seat,
        /// The message.
        msg: DealerMsg,
    },
}

/// Something a [`Dealer`] asks the session to do.
#[derive(Clone, PartialEq, Eq)]
pub enum DealerOutput {
    /// Send this message to the other peers' dealers.
    Send(DealerMsg),
    /// `card` at `slot` now belongs to `seat`: put it in that seat's
    /// [`PrivateHand`](cipher_cards_core::PrivateHand), on that seat's device only.
    Private {
        /// Owner.
        seat: Seat,
        /// Dealt slot.
        slot: SlotId,
        /// The card; never logged or sent to another seat.
        card: Card,
    },
    /// `seat` gave the face-down card at `slot` to another seat ([`DealerTask::Transfer`]):
    /// take it out of that seat's [`PrivateHand`](cipher_cards_core::PrivateHand), on that
    /// seat's device only.
    Released {
        /// The seat that held it.
        seat: Seat,
        /// The slot.
        slot: SlotId,
    },
    /// The current task is complete; these are exactly its public cards
    /// ([`DealerTask::public_slots`]). The session submits them as a `DealerDone` room
    /// input.
    Done(Revealed),
}

impl fmt::Debug for DealerOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DealerOutput::Send(msg) => f.debug_tuple("Send").field(msg).finish(),
            DealerOutput::Private { seat, slot, .. } => f
                .debug_struct("Private")
                .field("seat", seat)
                .field("slot", slot)
                .finish_non_exhaustive(),
            DealerOutput::Released { seat, slot } => f
                .debug_struct("Released")
                .field("seat", seat)
                .field("slot", slot)
                .finish(),
            DealerOutput::Done(cards) => f.debug_tuple("Done").field(cards).finish(),
        }
    }
}

/// Deals one room's cards (FR-20). Implementations: `InsecureTestDealer` (feature
/// `insecure-test-dealer`), the mental-poker dealer (`dealer-mental`, M2), a server dealer
/// (later).
///
/// Synchronous and message-driven: [`handle`](Dealer::handle) takes one input and returns
/// what to do next, in order. A central dealer (the test dealer) finishes a task within one
/// call; a distributed one (mental poker, one instance per peer) emits
/// [`DealerOutput::Send`] and finishes after the other peers' messages arrive. Each peer's
/// dealer emits [`DealerOutput::Private`] only for cards that peer may see, and
/// [`DealerOutput::Released`] when a card leaves a hand ([`DealerTask::Transfer`]).
///
/// Games never call a dealer; the session drives it from the room and the network.
pub trait Dealer: Send {
    /// Processes one input. On error the dealer is unchanged.
    fn handle(&mut self, input: DealerInput) -> Result<Vec<DealerOutput>, DealError>;

    /// Checks a dealer message from `from` (encoding, hand, proofs) without applying it, so
    /// a peer can reject a bad message as cheating evidence. [`handle`](Dealer::handle)
    /// verifies messages itself.
    fn verify(&self, from: Seat, msg: &DealerMsg) -> Result<(), DealError>;

    /// Checks a finished-task report (`DealerDone`, signed by any seated seat) for hand
    /// `hand`'s front `task` against what this dealer can verify, before the session accepts
    /// it: a distributed dealer recomputes the public `cards` from the logged messages and
    /// rejects a report that is premature or names other cards ([`DealError::BadReport`]).
    /// Read-only. The default accepts: a central dealer's other peers hold nothing to check
    /// against.
    ///
    /// The session must have passed every logged dealer message of the hand to
    /// [`handle`](Dealer::handle), its own included, so the dealer knows which of its own
    /// messages are logged.
    fn check_done(&self, hand: u32, task: &DealerTask, cards: &Revealed) -> Result<(), DealError> {
        let _ = (hand, task, cards);
        Ok(())
    }
}
