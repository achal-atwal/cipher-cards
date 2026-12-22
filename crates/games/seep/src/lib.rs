//! Seep (also Sweep or Sip), the North Indian fishing game: capture floor cards by value or
//! sum, build houses of 9 to 13 that only a card of their value can take, bid for the first
//! house, and score spades, aces, the ten of diamonds and sweeps, two against two.
//!
//! The rules as implemented, house-rule choices and sources are in `docs/games/seep.md`;
//! [`Seep`]'s [`GameMeta::sources`](cipher_cards_core::GameMeta::sources) lists the same
//! sources for UIs.

mod floor;
mod rules;
mod score;
#[cfg(test)]
mod tests;

pub use floor::{Floor, House, HOUSE_VALUES};
pub use rules::{Base, LastMove, Seep, SeepAction, SeepOptions, SeepState, SeepView, Step, PLAYS};
pub use score::{
    capture_value, DealResult, MatchRules, Scoring, SeepMatch, Sweep, Team, MINIMUM_POINTS, SWEEP,
};
