# crates/games/bhabhi

**Status:** done (M5; one pack and the random draw from the waste pile since the follow-up PR; the TUI table, `apps/tui/src/table/bhabhi.rs`, and the `cipher-cards-bot` player since M5 step 3c; the `take_hand` option since M5 step 5d) — package `cipher-cards-bhabhi` (lib `cipher_cards_bhabhi`), game id `bhabhi`.

## Purpose
Bhabhi (Getaway, Thulla) `GameRules` impl: 3–10 players, one 52-card pack, no coins. The A♠ opens, everyone follows suit, a thulla (a card off the led suit) stops the trick and the highest card of the led suit picks it up; clean tricks go to the waste pile. Players who run out get away; the last one holding cards loses. Full rules as implemented, host options, house-rule choices and sources: [`docs/games/bhabhi.md`](../../../docs/games/bhabhi.md).

## Public API (implemented)
- `Bhabhi` — `GameRules` (`meta` with rule sources and `shuffle_rounds` = `ShuffleRounds::MIN` (40), `new_hand`, `deal_plan`, `legal_actions`, `apply`, `on_reveal`, `view`, `public_view`: a watcher's view, every seat's public state and no hand); `plugin()` → `RulesPlugin<Bhabhi>`; `sources()` → the `RuleSource` list also returned by `meta().sources()`.
- `BhabhiOptions { last_card: LastCard, take_hand: bool }` (default `LastCard::Waste`, `take_hand: false`) — `to_bytes`.
- `LastCard` — `Waste` (default: the dealers pick a random card from the waste pile as it was before the trick just won, and it is led; with no candidate, draw from the next player), `DrawNext` (blind draw from the next player's hand and lead it) or `GetAway` (get away while two or more others are in, else draw from the waste pile).
- `BhabhiAction` — `Play(slot)` (open, lead or follow), `Draw(slot)` (a face-down card from the next player's hand), `Take` (with the lead, take the next player's whole hand; `take_hand` only); `to_bytes`. `Take` is the last variant, so the other actions encode as before.
- `OPENER` — the A♠.
- `BhabhiState` — public state: slots held per seat, cards known in hands, voids shown per seat, the current trick, waste pile, seats away, trick count, last trick, last take, phase.
- `Take { by, from, cards, trick }` — the last hand taken (`last_take` in the state and view), with the trick count it was taken before.
- `BhabhiView` — `hand` (own cards), `hand_sizes`, `known_held`, `trick`, `led`, `highest`, `drawn_lead`, `opening`, `voids`, `turn`, `step`, `waste`, `away`, `tricks`, `last_trick`, `last_take`, `loser`.
- `Step` (`Open`, `Lead`, `Follow`, `Draw { from }`, `Dealing` (a card being turned up or picked from the waste pile), `Over`), `Played { seat, slot, card }`, `TrickResult { cards, end }`, `TrickEnd` (`Opening`, `Discarded`, `PickedUp { by, thulla }`, `Revoke { by }`).

## Decisions (M5; house rules 1–5 approved by the user, 5 as rewritten after PR #51, 6–12 at the M5 close-out)
House rules (numbered as in the rules doc):
1. **(approved)** Name "Bhabhi" kept; the UI says "loser". One 52-card pack only.
2. **(approved)** The random draw from the waste pile is the default (`Effect::Pick`, a dealer service added for it); the candidates leave out the trick just won. The blind draw from the next player is the `DrawNext` option.
3. **(approved)** A blind draw takes only cards nobody has seen, while there are any.
4. **(approved)** One deal per room game.
5. **(approved after PR #51)** Taking the next hand is the host option `take_hand` (off by default). Only the leader may take, before leading and not at the opening; at least three players must be in; once per trick per seat; the taker's voids are cleared.
6. First trick in seat order; 7. deal from the first seat; 8. follow suit checked once face up, revoke = pick up the trick and lead; 9. a false opening is shown and stays in the hand; 10. with no waste candidate, draw from the next player; 11. no penalties for impossible mistakes; 12. 40 shuffle rounds.

Engine:
- **Following suit is checked after the reveal.** Peers cannot see a hand, so a thulla is a claim; a later card of a suit the seat showed it lacks (since its last pickup) is a revoke. Honest clients offer only legal cards (`legal_actions` uses the seat's `PrivateHand`).
- **Picked-up cards are public** (`known_held`): a picked-up trick was played face up. A draw from the next player moves a face-down slot from one hand to the trick and turns it up.
- **A waste-pile draw** returns `Effect::Pick(candidates)` from the move that ends the clean trick (phase `Pick`, no seat acts); `on_reveal` accepts exactly one candidate with the card the waste pile holds, removes it from the pile and leads it as a drawn card.
- **Taking a hand** moves every slot of the next player still in to the taker, marks that player away and returns `Effect::Transfer` for the slots nobody has seen (none if all are known); known slots just change hands in the state. Nothing is revealed.
- When the game ends, every seat still in except the loser counts as got away.
- One hand per game (`HandOver { game_over: true }`); no coins. Only `core`'s API is used; the waste draw relies on the approved `Effect::Pick` and the take on `Effect::Transfer` (M5 step 5a), both in core and the dealers.

## Tests
- `rules_tests.rs`: rule unit tests, including taking (the leader takes the next hand and that player gets away; the option, the lead and once per trick are required).
- `tests.rs`: whole games through `Room` + `InsecureTestDealer` for 3–10 players with conservation and privacy checks after every move; with `take_hand` on, the bots take, a take reveals nothing, the victim holds nothing and is away.

## Invariants
- Deterministic; ordered collections only; no coins.
- State never holds a face-down card's value: only slot ownership plus cards revealed through `on_reveal`. A seat's own face-down cards come only from its `PrivateHand`.
- The public view equals any seat's view with its hand removed (tests check every seat after every move).
- Every slot is in exactly one place: a hand, the current trick, or the waste pile (checked after every move).
- Exactly one seat can act, except while the dealer works (none).
- `meta().sources()` and `docs/games/bhabhi.md` cite the same sources (checked by a test).

## Dependencies
`cipher-cards-core`, `serde`, `postcard` (options/action encoding). Dev: `cipher-cards-dealer` with `insecure-test-dealer` (whole games through `Room` + dealer). Scenarios in `tools/sim` (`bhabhi`).
