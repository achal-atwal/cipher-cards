//! 3-2-5 (also 325, Teen Do Paanch): three players, a 30-card pack and trick quotas of 5, 3
//! and 2 set by the seat. The 5-seat names trump after five cards; players follow suit and
//! score a point per trick. Before each later deal is played, a player over quota pulls a card
//! blind from a player who fell short for every trick over, giving one back each time.
//!
//! The rules as implemented, host options, house-rule choices and sources are in
//! `docs/games/three-two-five.md`; [`ThreeTwoFive`]'s
//! [`GameMeta::sources`](cipher_cards_core::GameMeta::sources) lists the same sources for UIs.

mod rules;
#[cfg(test)]
mod tests;

pub use rules::{
    Chairs, DealResult, Exchange, MatchScore, Played, Pull, Return, Step, ThreeTwoFive,
    ThreeTwoFiveAction, ThreeTwoFiveOptions, ThreeTwoFiveState, ThreeTwoFiveView, TrickResult,
    DECK, MATCH_LENGTHS, TRICKS,
};
