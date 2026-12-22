use cipher_cards_core::{Digest, RoomError, RuleError, Seat};
use cipher_cards_dealer::DealError;
use cipher_cards_protocol::ProtocolError;
use cipher_cards_session::SessionError;
use thiserror::Error;

/// Why a simulation step failed.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum SimError {
    /// The sequencer rejected an envelope (every honest peer would).
    #[error("{seat}'s envelope was rejected: {error}")]
    Rejected {
        /// Signer.
        seat: Seat,
        /// Why.
        error: ProtocolError,
    },
    /// Connected peers disagree on the room state or log head.
    #[error("peers disagree: {seat} has {what} {got}, sequencer has {expected}")]
    Disagreement {
        /// The peer that differs.
        seat: Seat,
        /// `state hash` or `log head`.
        what: &'static str,
        /// Sequencer's value.
        expected: Digest,
        /// The peer's value.
        got: Digest,
    },
    /// A peer accepted an envelope it received from the sequencer that the sequencer had
    /// accepted, or rejected one it should have accepted.
    #[error("{seat} rejected a sequenced envelope: {error}")]
    PeerRejected {
        /// The peer.
        seat: Seat,
        /// Why.
        error: ProtocolError,
    },
    /// An injected fault was accepted by a peer.
    #[error("{0} accepted an injected fault")]
    FaultAccepted(Seat),
    /// The seat is not connected (or has no state).
    #[error("{0} is not connected")]
    NotConnected(Seat),
    /// A scripted game did not finish within its move budget.
    #[error("game not finished after {0} moves")]
    Stuck(usize),
    /// The dealer failed.
    #[error(transparent)]
    Dealer(#[from] DealError),
    /// A protocol operation failed.
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    /// The room failed (e.g. computing its state hash).
    #[error(transparent)]
    Room(#[from] RoomError),
    /// The game rejected a query.
    #[error(transparent)]
    Rules(#[from] RuleError),
    /// A peer's session failed outside an envelope rejection (e.g. its dealer emitted a
    /// private card of another seat, or its replay failed).
    #[error("{seat}'s session failed: {error}")]
    Session {
        /// The peer.
        seat: Seat,
        /// Why.
        error: SessionError,
    },
    /// The seat already has a peer.
    #[error("{0} already has a peer")]
    SeatTaken(Seat),
    /// Bytes from the game could not be decoded.
    #[error("malformed {0}")]
    Decode(&'static str),
}
