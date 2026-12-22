//! Headless N-peer simulator.
//!
//! [`Sim`] runs every peer of one room in one process over an in-memory [`Network`]: each
//! peer holds its own [`Replica`](cipher_cards_protocol::Replica) and session key, actions are
//! signed by their actor, ordered by the sequencer (the host) and verified by every peer, the
//! sequencer drives the insecure test dealer (private cards go only to their owner), and every
//! hand end yields a co-signed checkpoint. After every step all connected peers must agree on
//! the state hash and log head.
//!
//! Faults ([`Fault`]) — illegal moves, tampered payloads, forged or corrupt signatures,
//! bad dealer reports — must be rejected by the sequencer and by every peer. Peers can drop
//! and rejoin by replaying the log, including the host (host handover).
//!
//! [`bluff`], [`seep`], [`bhabhi`] and [`three_two_five`] have seeded players and a game driver for each game.
//! Synchronous and deterministic: same config, seed and moves ⇒ same log. No threads,
//! sockets or clock.

pub mod bhabhi;
#[cfg(test)]
mod bhabhi_tests;
pub mod bluff;
mod error;
mod net;
#[cfg(test)]
mod props;
pub mod seep;
#[cfg(test)]
mod seep_tests;
mod sim;
#[cfg(test)]
mod tests;
pub mod three_two_five;
#[cfg(test)]
mod three_two_five_tests;
#[cfg(test)]
mod transfer_tests;
#[cfg(test)]
mod trim_props;

pub use error::SimError;
pub use net::{NetStats, Network, Packet};
pub use sim::{Fault, FaultReport, Peer, Sim, SimConfig};
