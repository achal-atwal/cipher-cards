//! Bluff (Indian "Bluff", also known as Cheat / I Doubt It): play cards face down claiming a
//! rank, the next player may challenge, the loser of a challenge takes the pile, and the first
//! seat to empty its hand wins.
//!
//! The rules as implemented, house-rule choices and sources are in `docs/games/bluff.md`;
//! [`Bluff`]'s [`GameMeta::sources`](cipher_cards_core::GameMeta::sources) lists the same
//! sources for UIs.

mod rules;
#[cfg(test)]
mod tests;

pub use rules::{Bluff, BluffAction, BluffOptions, BluffState, BluffView, ChallengeOutcome};
