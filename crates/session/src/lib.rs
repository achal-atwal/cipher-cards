//! Transport-agnostic room driver.
//!
//! A [`Session`] is one peer of one room: its session key, its verified copy of the room
//! ([`Replica`](cipher_cards_protocol::Replica)), its dealer and its private hand. The app
//! (or the simulator) moves bytes; the session decides what they mean. It implements the
//! dealer contract in one place:
//!
//! - every incoming envelope goes through `Replica::receive_checked` with the session's
//!   dealer as the check, so a bad proof or a false `DealerDone` never enters the log;
//! - the dealer's own logged messages are fed back, the room's front task is passed to it
//!   once, and key setup starts when a hand the seat plays in begins;
//! - a peer outside the hand (a pending seat, or a removed seat still following the room)
//!   checks the hand's dealer traffic and reports with a public
//!   [`HandVerifier`](cipher_cards_dealer_mental::HandVerifier) rebuilt from the log;
//! - the mental dealer's seed comes from the OS CSPRNG ([`DealerSeed::from_os`]) and is
//!   never logged;
//! - a seat that stalls the dealing is reported with how long it has been due
//!   ([`Session::dealer_wait`]), and kicks are proposed and co-signed only on grounds the
//!   session checked itself: a stall past the deadline, or a dealer message of the target
//!   that its dealer rejects ([`Session::propose_kick`], [`Session::endorse_kick`]);
//! - a disconnected seat is timed out by a co-signed motion only once the session's own
//!   clock says the rejoin deadline passed ([`Session::rejoin_waits`],
//!   [`Session::propose_timeout`], [`Session::endorse_timeout`]), and a new host takes over
//!   by a co-signed handover that matches its own log ([`Session::propose_handover`],
//!   [`Session::endorse_handover`]). It signs checkpoints and motions only while seated and
//!   connected.
//!
//! [`EvidenceKind`] names the kind of dealer message a cheating kick's evidence is, so apps
//! can say why a seat was removed without showing its bytes.
//!
//! [`presets`] holds the shuffle-security presets every frontend's settings screen offers.
//!
//! Synchronous and sans-I/O: no sockets, threads, clock or async runtime; the caller passes
//! the time. Networking, the sequencer role and timers live with the transport (`net`) and
//! the apps.

mod error;
mod evidence;
pub mod presets;
mod seed;
mod session;
#[cfg(test)]
mod tests;

pub use cipher_cards_dealer_mental::{Executor, Sequential};
pub use error::SessionError;
pub use evidence::EvidenceKind;
pub use seed::DealerSeed;
pub use session::{DealerMode, DealerWait, RejoinWait, Session};
