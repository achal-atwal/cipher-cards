use cipher_cards_protocol::ProtocolError;
use cipher_cards_session::SessionError;
use thiserror::Error;

/// Why a node could not start or stopped.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum NetError {
    /// Building the swarm, listening or an address failed.
    #[error("transport: {0}")]
    Transport(String),
    /// The node's session failed after accepting an envelope, or could not be created.
    #[error(transparent)]
    Session(#[from] SessionError),
    /// Signing, encoding or replaying failed.
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    /// A node must be started inside a tokio runtime.
    #[error("no tokio runtime to run the node on")]
    NoRuntime,
    /// The node's task has ended; it takes no more commands.
    #[error("the node has stopped")]
    Stopped,
    /// The host sequenced an envelope this peer's session rejects: the host is faulty or
    /// malicious, and this peer's copy can no longer follow it.
    #[error("the host sequenced entry {seq}, which this peer rejects: {reason}")]
    Diverged {
        /// The rejected entry's log position.
        seq: u64,
        /// Why this peer rejected it.
        reason: String,
    },
    /// The dialed host answered for another room, or does not hold the room's host seat
    /// by the log it served (a peer that followed a host before tries the next candidate
    /// instead).
    #[error("the host answered for another room")]
    WrongRoom,
    /// The host's room is at its connection limit and refused this peer.
    #[error("the room is full: it takes at most {limit} peers")]
    RoomFull {
        /// The room's connection limit, in peers.
        limit: u8,
    },
    /// No invite could be made: the room is not known yet, or its host has no address
    /// to put in one.
    #[error(transparent)]
    Invite(#[from] crate::InviteError),
    /// No host answered for the room code in time: on the LAN (mDNS) and, in internet
    /// play, on the DHT.
    #[error("no room {code} was found (check the code, or ask the host for its invite code)")]
    RoomNotFound {
        /// The code looked for.
        code: crate::RoomCode,
    },
    /// The OS secure random generator failed.
    #[error("OS random generator failed: {0}")]
    Random(String),
}
