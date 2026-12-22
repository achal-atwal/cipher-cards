//! [`ProtocolError`]: why a message, envelope or checkpoint was rejected.

use cipher_cards_core::{GameId, LogError, RoomError, Seat};
use thiserror::Error;

/// Why a message was rejected. A rejected message changes nothing.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ProtocolError {
    /// A value could not be encoded.
    #[error("cannot encode {0}")]
    Encode(&'static str),
    /// Bytes are not a valid encoding (or have trailing bytes).
    #[error("cannot decode {0}")]
    Decode(&'static str),
    /// The message was made for another protocol version.
    #[error("protocol version {got} not supported (expected {expected})")]
    Version {
        /// Version this build speaks.
        expected: u16,
        /// Version in the message.
        got: u16,
    },
    /// The message belongs to another room.
    #[error("message for another room")]
    WrongRoom,
    /// The envelope is not the next entry of the log.
    #[error("expected entry {expected}, got {got}")]
    Seq {
        /// Next sequence number of the log.
        expected: u64,
        /// Sequence number in the envelope.
        got: u64,
    },
    /// The envelope does not chain onto the log head.
    #[error("entry {seq} does not chain onto the log head")]
    PrevHash {
        /// Sequence number in the envelope.
        seq: u64,
    },
    /// A log entry and the envelope it holds disagree on `seq` or `prev_hash`.
    #[error("log entry {seq} does not match its envelope")]
    EntryMismatch {
        /// Sequence number of the log entry.
        seq: u64,
    },
    /// The sender seat has no registered key.
    #[error("{0} has no key")]
    UnknownSeat(Seat),
    /// A join names a seat that already has a key.
    #[error("{0} is already taken")]
    SeatTaken(Seat),
    /// A join uses a key that already belongs to another seat.
    #[error("key already belongs to {0}")]
    KeyInUse(Seat),
    /// A join claimed a different seat than the room assigned.
    #[error("join claimed {claimed}, but the room assigns {assigned}")]
    JoinSeat {
        /// Seat in the envelope.
        claimed: Seat,
        /// Seat the room gives the joiner.
        assigned: Seat,
    },
    /// A signature does not verify with the seat's key.
    #[error("bad signature from {seat}")]
    BadSignature {
        /// Claimed signer.
        seat: Seat,
    },
    /// The sender may not send this input.
    #[error("{seat} may not send {input}")]
    NotAuthorized {
        /// Sender seat.
        seat: Seat,
        /// Input name.
        input: &'static str,
    },
    /// No known plugin implements the room's game.
    #[error("unknown game {0}")]
    UnknownGame(GameId),
    /// A host handover does not match the room's host or the log head.
    #[error("host handover does not match the room")]
    HandoverMismatch,
    /// A room snapshot (a trimmed log's starting point) is not what its signed checkpoint
    /// commits to, or is not signed by every voter of its room.
    #[error("bad room snapshot: {0}")]
    BadSnapshot(&'static str),
    /// The entries asked for were trimmed from this peer's log.
    #[error("entry {seq} was trimmed from this log")]
    Trimmed {
        /// The first entry asked for.
        seq: u64,
    },
    /// A checkpoint does not match the log (entry hash or recorded state hash).
    #[error("checkpoint at entry {seq} does not match the log")]
    CheckpointMismatch {
        /// Entry the checkpoint covers.
        seq: u64,
    },
    /// A checkpoint or motion signature from a seat that may not sign it: neither a voter
    /// (a seated, connected seat) nor removed (whose signatures are ignored) — e.g. a
    /// spectator, a pending or disconnected seat, or the motion's own target. Refused, never
    /// just ignored.
    #[error("{seat} may not sign this")]
    NotEligible {
        /// Claimed signer.
        seat: Seat,
    },
    /// A motion names another hand than the room's current one.
    #[error("{motion} for hand {got}, the room is in hand {expected}")]
    MotionHand {
        /// Which motion.
        motion: &'static str,
        /// The room's hand number.
        expected: u32,
        /// Hand in the motion.
        got: u32,
    },
    /// A kick's evidence does not prove that `seat` cheated.
    #[error("kick evidence against {seat} rejected: {reason}")]
    BadEvidence {
        /// The kick's target.
        seat: Seat,
        /// Why.
        reason: String,
    },
    /// Too few valid checkpoint or motion signatures.
    #[error("{signed} of {needed} needed signatures")]
    NoQuorum {
        /// Valid signatures from the required seats.
        signed: usize,
        /// Signatures needed.
        needed: usize,
    },
    /// An encoded message or a dealer body over its size cap, rejected before decoding.
    #[error("{what} of {size} bytes is over the {max}-byte cap")]
    TooLarge {
        /// What was too large.
        what: &'static str,
        /// Its size in bytes.
        size: usize,
        /// The cap.
        max: usize,
    },
    /// A dealer message arrived while no hand is in progress.
    #[error("dealer message while no hand is in progress ({phase})")]
    NoHand {
        /// Name of the room's phase.
        phase: &'static str,
    },
    /// A dealer message names another hand than the room's current one.
    #[error("dealer message for hand {got}, the room is in hand {expected}")]
    DealerHand {
        /// The room's hand number.
        expected: u32,
        /// Hand in the message.
        got: u32,
    },
    /// The receiving session's dealer rejected a dealer message (bad encoding or proof;
    /// cheating evidence against `seat`).
    #[error("{seat}'s dealer message was rejected: {reason}")]
    Dealer {
        /// Signer of the message.
        seat: Seat,
        /// The dealer's reason.
        reason: String,
    },
    /// The room rejected the input.
    #[error(transparent)]
    Room(#[from] RoomError),
    /// The action log rejected the entry or checkpoint.
    #[error(transparent)]
    Log(#[from] LogError),
}
