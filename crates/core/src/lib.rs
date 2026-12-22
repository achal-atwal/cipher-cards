//! Pure, deterministic card-game engine.
//!
//! Provides card primitives ([`Card`], [`Suit`], [`Rank`]), deck descriptions
//! ([`DeckSpec`], [`SlotId`]), seats and turn order ([`Seat`], [`SeatSet`]), virtual coins
//! ([`Coins`], [`CoinBalances`]), players' [`DisplayName`]s, game descriptions ([`GameMeta`], citing [`RuleSource`]s), the
//! [`GameRules`] trait
//! with its supporting types, object-safe [`GamePlugin`] / [`GameInstance`] wrappers and the
//! [`Room`] state machine with its canonical [`Room::state_hash`], and the hash-chained
//! [`ActionLog`] with hand-end [`Checkpoint`]s ([`Digest`] = BLAKE3).
//!
//! The `test-support` feature exposes the `testing` module, a tiny test game for room and
//! simulator tests.

mod card;
mod coins;
mod deck;
mod hash;
mod log;
#[cfg(test)]
mod log_props;
mod meta;
mod name;
mod plugin;
mod room;
mod rules;
mod seat;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;

pub use card::{Card, CardError, Rank, Suit};
pub use coins::{CoinBalances, CoinError, Coins};
pub use deck::{CardSet, DeckError, DeckSpec, SlotId};
pub use hash::Digest;
pub use log::{verify_chain, ActionLog, Checkpoint, LogEntry, LogError};
pub use meta::{
    ConnectionLimit, GameId, GameMeta, MetaError, RuleSource, ShuffleRounds, StallTimeout,
    MIN_PLAYERS,
};
pub use name::{DisplayName, NameError, SeatName, NAME_PUNCTUATION};
pub use plugin::{GameInstance, GamePlugin, RulesPlugin};
pub use room::{DealerTask, EndReason, Phase, Resume, Room, RoomError, RoomSettings, MAX_SEATS};
pub use rules::{
    DealStep, DealTarget, Effect, GameRules, PrivateHand, Revealed, RuleError, Transfer,
};
pub use seat::{Seat, SeatSet};

/// Name of this crate, used to confirm the workspace links together.
pub const CRATE_NAME: &str = "cipher-cards-core";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_is_set() {
        assert_eq!(CRATE_NAME, "cipher-cards-core");
    }
}
