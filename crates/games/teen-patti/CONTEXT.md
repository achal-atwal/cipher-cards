# crates/games/teen-patti

**Status:** planned (future; moved off M5 after the M4 close-out). Needs the coin and pot changes first: a pot (escrow) in `core` (coins move only seat-to-seat today).

## Purpose
Teen Patti `GameRules` impl: 2–10 players, 3 cards each; boot, blind/seen betting (seen pays double), show, side-show; ranks trail > pure sequence > sequence > color > pair > high card.

## Planned public API
- `TeenPatti` (`GameRules` + `GamePlugin`), `TeenPattiOptions { boot, pot_limit, chaal_limit }`, `TeenPattiAction`, `TeenPattiView`

## Invariants
- Uses coins; total coins conserved.
- A blind player's cards stay unseen by them until they choose "seen".

## Dependencies
`core`, `serde`. Dev: `proptest`, `tools/sim`.
