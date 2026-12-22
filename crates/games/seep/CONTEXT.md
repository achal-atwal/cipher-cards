# crates/games/seep

**Status:** rules done (M5 step 1); whole matches across room hands (M5 step 2, through the core's `GameRules::next_hand`) — package `cipher-cards-seep` (lib `cipher_cards_seep`), game id `seep`. The three open decisions were approved by the user after PR #29 (see Decisions).

## Purpose
Seep (Sweep, Sip) `GameRules` impl: 2 or 4 players (4 = two partnerships), 52 cards. Capture floor cards by value or sum; build, break and cement houses of 9–13; bid for the first house; score spades, aces, 10♦ and sweeps; baazi at a 100-point lead. Full rules as implemented, house-rule choices, UI notes and sources: [`docs/games/seep.md`](../../../docs/games/seep.md).

## Public API (implemented)
- `Seep` — `GameRules`:
  - `meta`, with rule sources and `shuffle_rounds` = `ShuffleRounds::MIN` (40);
  - `new_hand` (2 or 4 seats; a new match, the last seat deals), `next_hand` (the next deal of the match, see below), `deal_plan` (the bidder's 4 cards), `legal_actions`, `apply`, `on_reveal`, `view`, `public_view` (a watcher's view: every seat's public state, no hand and no `team`);
  - `plugin()` → `RulesPlugin<Seep>`; `sources()`.
- `SeepOptions { target_lead (100), minimum_points (on), scoring (Standard), limited_houses (off), baazis (1; 1–20) }` — `to_bytes`, `match_rules`.
- `SeepAction`:
  - `Bid(9..=13)`, `ThrowIn`;
  - `Play(slot)`, then one of `Capture { loose }`, `Build { value, base: Base::Loose(slots) | Base::Break(house value), extra }` or `Throw`;
  - `to_bytes`.
- `SeepState` — public state:
  - slots held per seat and cards shown by a throw-in;
  - the bid and the floor;
  - captured piles and sweeps per side, the last capture and the last move;
  - the play count, the next undealt slot, the phase and the result;
  - the match: `start` (the `SeepMatch` before this deal, whose dealer deals it) and `last_deal` (the match's previous scored deal).
- `SeepView`:
  - seating: `order` (play order from the bidder), `teams` (fixed by seat order), `team`, `dealer`, `bidder`;
  - the match: `score` (lead, baazis won and dealer before this deal), `last_deal` (the previous scored deal's `DealResult`, for the score screen while the next deal starts);
  - cards: `bid`, `hand` (own cards), `hand_sizes`, `shown`, `floor`;
  - piles and history: `captured` (counts), `sweeps`, `last_capture`, `last_move`;
  - progress: `turn`, `step` (`Step::{Bid, Play, Resolve { slot, card }, Dealing, Redeal, Over}`), `plays`, `result`.
- `Floor { loose, houses }`, `House { value, cards, cemented, owners }`, `HOUSE_VALUES` (9..=13).
- `Scoring::{Standard, CardMajority}` — `card_points`, `sweep_points`; `capture_value`; `SWEEP` (50), `MINIMUM_POINTS` (9).
- `Team::{A, B}`, `Sweep { seat, play, points }`, `LastMove`, `PLAYS` (48).
- `DealResult`:
  - piles, `unclaimed`, `forfeited_houses`;
  - `card_points`, `sweep_points`, `totals`;
  - `after: SeepMatch`, `baazi`, `next_dealer`.
- `SeepMatch { lead, baazis, dealer }` with `new`, and `record(totals, MatchRules, order)`, which applies the lead, the 9-point instant baazi, the target and pagat's dealer rotation. `MatchRules { target_lead, minimum_points }`.

## Decisions
The full list is in the rules doc ("House-rule choices and variants"). Approved by the user after PR #29:
- **Whole matches through the core.** The core's game-neutral `GameRules::next_hand(opts, prev, seats, coins)` (approved and built in M5 step 2) gives each later hand the previous hand's state. Seep carries the match in its state:
  - after a scored deal, the next deal starts from its `DealResult::after` (lead, baazis, next dealer);
  - after a throw-in redeal or an aborted deal (a seat removed, then `Room::next_hand`), it starts from the same `start` again, so the same dealer deals;
  - a changed seat set starts a new match (the sides are no longer the same); 3 seats are still refused, ending the room game;
  - a deal that decides a baazi ends the room game (`HandOver { game_over: true }`) once a side has `baazis` wins (host option, default 1); every other deal returns `HandOver { game_over: false }`.
- **The bid is always on.** Requirements §4 listed "bidding" as a host setting; no source describes Seep without it.
- **The minimum of 9 counts sweeps** (pagat's "scores"); Seep Station counts card points only.

Further choices (not yet reviewed): the `baazis` host option (first side to N baazis ends the game; default 1, so one baazi is one room game); the first dealer is the last seat.

Engine:
- **Two-step turn:** `Play` reveals the card (`Effect::Reveal`), then the move is checked by every peer against public cards only.
- **Staged deal:**
  1. 4 private cards to the bidder.
  2. After the bid, 4 public floor cards (`Effect::Deal`, back through `on_reveal`).
  3. After the bidder's first play, the rest in packets of 4.
  4. With 2 players, the second hands after 24 plays.
  - A throw-in reveals the bidder's cards: with nothing above 8, `HandOver { game_over: false }` makes the room redeal with a fresh shuffle; otherwise the cards stay shown and the bidder must bid.
- **Keep-a-card rule:** enforced only by `legal_actions` on the owner's device (it needs the private hand). A house left at the end proves a breach; it goes to the side that owned none of it.
- **Fallback:** if the played card has no public move at all (only possible on a first play that cannot use the bid), `Throw` is accepted.
- **`legal_actions` enumerates every move** (captures as distinct maximal card sets, builds by value, base and extra sets). The searches use bitmasks over the loose cards, with memoized packing.
- **Shuffle rounds: 40.** No coins at stake, and about 13% of deals are redealt (a full new shuffle), so the faster shuffle matters more.

## UI notes
See the rules doc. In short:
- the bid prompt, and a redeal notice after a throw-in;
- houses shown with their value, a cemented mark, owners and cards;
- the turn may be composed as card plus move;
- the last capture stays visible until the next play, then only per-side counts;
- sweeps marked with their bonus;
- the terminal app's Seep table (`apps/tui`, M4 step 3) follows these notes, without sweepable-floor hints; the game is in `cipher-cards-registry` with its host options;
- the running match (`score`: lead, baazis) throughout, and the previous deal's score (`last_deal`: piles, points, baazi, next dealer) when a new deal starts, since the room moves on to the next deal at once; the final deal's score in `result`.

## Invariants
- Deterministic; ordered collections only; no floats; no coins.
- Sides are fixed by position in seat order (A even, B odd) for the whole match; only the dealer and bidder rotate. The match lives in the deal state, so state hashes, checkpoints and log replay cover it.
- State never holds a face-down card's value, only slot ownership plus cards revealed through `on_reveal` (floor, played cards, a throw-in). A seat's own face-down cards come only from its `PrivateHand`.
- Every dealt slot is in exactly one place: a hand, the floor (loose or in one house), a side's pile, or `unclaimed` at the end. Played-but-unresolved cards are in the phase. Tests check conservation after every move.
- The public view equals any seat's view with its hand and `team` removed, so it holds only cards already revealed (checked by a test for every seat).
- At most one house per value; no loose card shares a house's value; houses are worth 9–13.
- `meta().sources()` and `docs/games/seep.md` cite the same sources (checked by a test).

## Dependencies
- `cipher-cards-core`, `serde`, `postcard` (options and action encoding helpers).
- Dev: `cipher-cards-dealer` with `insecure-test-dealer` (whole matches through `Room` + dealer).
- `tools/sim` drives Seep in seeded and mental-dealing scenarios (`sim::seep`).
