//! Bhabhi (also Getaway, Thulla, Get Away): the A♠ opens, everyone follows suit, a player who
//! cannot follow plays a thulla and the highest card of the led suit picks the trick up.
//! Players who run out of cards get away; the last player holding cards loses.
//!
//! The rules as implemented, host options, house-rule choices and sources are in
//! `docs/games/bhabhi.md`; [`Bhabhi`]'s [`GameMeta::sources`](cipher_cards_core::GameMeta::sources)
//! lists the same sources for UIs.

mod rules;
#[cfg(test)]
mod tests;

pub use rules::{
    Bhabhi, BhabhiAction, BhabhiOptions, BhabhiState, BhabhiView, LastCard, Played, Step, Take,
    TrickEnd, TrickResult, OPENER,
};
