use cipher_cards_core::{RuleError, Seat};
use cipher_cards_dealer::DealError;
use cipher_cards_protocol::ProtocolError;
use thiserror::Error;

/// Why a session step failed.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum SessionError {
    /// An incoming envelope was rejected (bad signature, illegal input, failed dealer
    /// check); the session is unchanged. An honest sequencer never forwards one.
    #[error("envelope rejected: {0}")]
    Rejected(ProtocolError),
    /// A protocol operation failed (signing, replaying a log, recording a checkpoint).
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    /// The peer's dealer failed after an envelope was accepted.
    #[error(transparent)]
    Dealer(#[from] DealError),
    /// The game rejected a query.
    #[error(transparent)]
    Rules(#[from] RuleError),
    /// The room has no game yet (lobby).
    #[error("the room has no game")]
    NoGame,
    /// The peer's dealer emitted a private card for another seat.
    #[error("the dealer emitted a private card of {owner}")]
    PrivateLeak {
        /// The card's owner.
        owner: Seat,
    },
    /// A private card or a release arrived from outside, but this session deals mentally
    /// (its cards come and go only through its own dealer).
    #[error("unexpected private card: this session deals mentally")]
    UnexpectedPrivate,
    /// This seat may not sign a checkpoint or motion now: it is not a voter (seated and
    /// connected; for a kick or timeout, not the target).
    #[error("{seat} may not sign this")]
    NotEligible {
        /// This session's seat.
        seat: Seat,
    },
    /// This session will not propose or co-sign a motion because its own view does not
    /// support it: a kick without a stall past the deadline or a dealer message the dealer
    /// rejects; a timeout before the rejoin deadline by its own clock; a handover that does
    /// not match its room and log.
    #[error("{motion} for {seat} refused: {reason}")]
    Refused {
        /// Which motion: `"kick"`, `"timeout"` or `"host handover"`.
        motion: &'static str,
        /// The target (the new host for a handover).
        seat: Seat,
        /// Why.
        reason: String,
    },
    /// The OS secure random generator failed.
    #[error("OS random generator failed: {0}")]
    Random(String),
    /// This session's key moved to another seat after its dealer started a hand (the room
    /// swaps seats only in the lobby, so a valid log never does this).
    #[error("cannot move to {0} once a hand has started")]
    Reseat(Seat),
}
