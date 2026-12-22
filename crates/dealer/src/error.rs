use cipher_cards_core::{DeckError, RuleError, Seat, SlotId};
use thiserror::Error;

/// Why a dealer rejected an input. A rejected input leaves the dealer unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum DealError {
    /// A task or message arrived before the hand's shuffle.
    #[error("no hand has been shuffled")]
    NoHand,
    /// A slot outside the deck.
    #[error(transparent)]
    Deck(#[from] DeckError),
    /// A deal to a seat that is not in the hand.
    #[error("{0} is not in the hand")]
    UnknownSeat(Seat),
    /// The slot was already dealt this hand.
    #[error("{0} was already dealt")]
    AlreadyDealt(SlotId),
    /// The slot to open was never dealt to a seat.
    #[error("{0} was not dealt to a seat")]
    NotDealt(SlotId),
    /// The slot to open is already public.
    #[error("{0} is already public")]
    AlreadyPublic(SlotId),
    /// A pick candidate that is not face up (or is listed twice), or a pick with no
    /// candidates.
    #[error("{0} is not a public slot to pick from")]
    NotPublic(SlotId),
    /// A dealer message for another hand.
    #[error("dealer message for hand {got}, current hand is {expected}")]
    WrongHand {
        /// Current hand number.
        expected: u32,
        /// Hand number in the message.
        got: u32,
    },
    /// This dealer does not expect a message from that seat now.
    #[error("unexpected dealer message from {0}")]
    UnexpectedMessage(Seat),
    /// A dealer message failed verification (bad encoding or proof).
    #[error("invalid dealer message from {seat}: {reason}")]
    InvalidMessage {
        /// Sender.
        seat: Seat,
        /// What was wrong.
        reason: String,
    },
    /// The room's game could not describe the hand (e.g. its deck).
    #[error(transparent)]
    Rules(#[from] RuleError),
    /// A task arrived while the previous one is still in progress (a distributed dealer
    /// finishes a task only after the other peers' messages arrive).
    #[error("a dealer task is already in progress")]
    TaskPending,
    /// A finished-task report does not match what this dealer can verify
    /// ([`Dealer::check_done`](crate::Dealer::check_done)).
    #[error("dealer report rejected: {0}")]
    BadReport(String),
    /// A transfer of a slot its `from` seat does not hold face down, to the seat itself or
    /// to a seat outside the hand, or a slot listed twice.
    #[error("{slot} cannot move from {from} to {to}")]
    BadTransfer {
        /// Slot.
        slot: SlotId,
        /// Seat named as its holder.
        from: Seat,
        /// Seat named to receive it.
        to: Seat,
    },
}
