# crates/games/poker

**Status:** planned (future; moved off M5 after the M4 close-out). Needs the coin and pot changes first: pots/escrow and side pots in `core` (coins move only seat-to-seat today).

## Purpose
Texas Hold'em `GameRules` impl: 2–10 players; hole cards, flop/turn/river, blinds, betting rounds, side pots, showdown.

## Planned public API
- `Poker` (`GameRules` + `GamePlugin`), `PokerOptions { small_blind, big_blind }`, `PokerAction` (check/call/raise/fold/all-in), `PokerView`, hand evaluator

## Invariants
- Uses coins; total coins conserved; side pots exact (integer math).
- Board cards stay undealt until their street; showdown via `open_owned`.

## Dependencies
`core`, `serde`. Dev: `proptest`, `tools/sim`.
