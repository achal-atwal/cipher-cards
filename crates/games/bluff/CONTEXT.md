# crates/games/bluff

**Status:** rules done (M1 step 9); default shuffle rounds declared (M2 step 5); the sources' challenge (only the challenged play shown, the pile taken face down) since M5 step 5c — package `cipher-cards-bluff` (lib `cipher_cards_bluff`), game id `bluff`.

## Purpose
Bluff `GameRules` impl: 2–10 players, 52 or 104 cards. Players play face down claiming a rank, the next player may challenge, the loser takes the pile, and the first to empty their hand wins. Full rules as implemented, house-rule choices and sources: [`docs/games/bluff.md`](../../../docs/games/bluff.md).

## Public API (implemented)
- `Bluff` — `GameRules` (`meta` with rule sources and `shuffle_rounds` = `ShuffleRounds::MIN` (40), `new_hand`, `deck` from options, `deal_plan`, `legal_actions`, `apply`, `on_reveal`, `view`, `public_view`: a watcher's view, every seat's public state and no hand); `plugin()` → `RulesPlugin<Bluff>`; `sources()` → the `RuleSource` list also returned by `meta().sources()`.
- `BluffOptions { decks: 1 | 2 }` (default 1) — `to_bytes`, `deck`.
- `BluffAction` — `Lead { rank, slots }`, `Play { slots }`, `Pass`, `Challenge`; `to_bytes`.
- `BluffState` — public state: slots held per seat (the pile's after a pickup), revealed cards (challenged plays only), round claim, pile, passed seats, discarded slots, last challenge, phase.
- `BluffView` — `hand` (own cards), `hand_sizes`, `known_held` (cards shown in a challenge, per hand), `claim`, `pile` (seat, count per play), `discarded`, `passed`, `turn`, `leading`, `final_play`, `last_challenge`, `winner`.
- `ChallengeOutcome { challenger, challenged, claim, shown, truthful }`.

## Decisions (step 9; approved by the user after step 9)
House rules (also in the rules doc):
- Same rank for the whole round (pagat "Bluff" variant).
- Only the seat to act may challenge, and only the previous play (requirements §4 wording; avoids races between peers).
- First seat leads.
- At most "cards per rank" (4 / 8) per play.
- Passing on a going-out play accepts it.
- The game ends at the first winner.

Engine:
- **A challenge reveals only the challenged play; the loser takes the rest face down** (M5 step 5c, user decision; the sources' rule). `Challenge` returns `Effect::Reveal` of the challenged play's cards not yet public (none when they all are). Once known, `resolve` gives the loser every pile slot and returns `Effect::Transfer` of each pile card still face down from the seat that played it (cards the loser played itself, and public ones, need none). No hand-over when the challenge ends the game. The room takes no move until the dealer has handed the cards over. Until M5 the whole pile was revealed (the Wikipedia variant), because the dealer had no face-down hand-over.
- **`legal_actions` lists single-card leads/plays plus Pass/Challenge.** Every subset would be too many. A multi-card play is legal exactly when each card is legal alone, the slots are distinct and the count is within the limit. UIs compose multi-card plays from the singles.
- One hand per game (`HandOver { game_over: true }`); no coins.

## Decisions (M2 step 5; approved by the user after step 5)
- **Default shuffle rounds: 40, the floor** (`GameMeta::with_shuffle_rounds(ShuffleRounds::MIN)`). No coins ride on hidden cards, so `2^-40` soundness is enough, and it halves the shuffle time (about 1.1 s instead of 2.2 s for 10 seats). The host can raise it per room (`RoomSettings::shuffle_rounds`). Only `core`'s `GameMeta` API is used; no core, dealer or net change was needed for this game.

## UI notes
- **Challenge display (user requirement):** when a challenge resolves, show the challenged play's cards (`BluffView::last_challenge.shown`) face up to every player for a moment. Once the pile is picked up, stop displaying them: render picked-up cards like any other card in a hand (own hand face up, other hands as backs). The engine still keeps the challenged cards public (`known_held`); this only limits what the UI draws.

## Invariants
- Deterministic; ordered collections only; no coins.
- State never holds a face-down card's value: only slot ownership plus cards already revealed through `on_reveal`. A seat's own face-down cards come only from its `PrivateHand`.
- The public view equals any seat's view with its hand removed, so it holds only cards already revealed (a test checks this for every seat, through the plugin too).
- Every slot is in exactly one place: a hand, the pile, or the discard (unseen, never revealed). Conservation is checked by tests after every move.
- Challenges reveal only the challenged play's slots not yet public, via `Effect::Reveal` (the dealer's `OpenOwned`); the rest of the pile reaches the loser by `Effect::Transfer`, so a holder knows every card in its hand (tests check both after every move, over `Room` and in `tools/sim` with mental dealing).
- `meta().sources()` and `docs/games/bluff.md` cite the same sources (checked by a test).

## Dependencies
`cipher-cards-core`, `serde`, `postcard` (options/action encoding helpers). Dev: `cipher-cards-dealer` with `insecure-test-dealer` (whole games through `Room` + dealer). Scenarios in `tools/sim` (`bluff`; the face-down pickup over both dealers since M5 step 5c). Planned: dev `proptest`.
