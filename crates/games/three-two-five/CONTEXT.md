# crates/games/three-two-five

**Status:** done (M5 step 4: rules, registry entry, TUI table and sim scenarios; the real card pull through the hand-over since M5 step 5b, replacing owed tricks) — package `cipher-cards-three-two-five` (lib `cipher_cards_three_two_five`), game id `three-two-five`, shown as "3-2-5".

## Purpose
3-2-5 (325, Teen Do Paanch) `GameRules` impl: exactly 3 players, a 30-card pack (A–8 of every suit plus the 7♥ and 7♠), no coins. Quotas of 5, 3 and 2 tricks by seat; the 5-seat names trump after five cards and leads; follow suit, highest trump or else highest of the led suit wins; one point per trick over a match of 3, 6 or 9 deals. Each trick over quota lets that player pull a card blind from a player under quota in the next deal and give one back, through the dealer's private hand-over. Full rules as implemented, host options, house-rule choices and sources: [`docs/games/three-two-five.md`](../../../docs/games/three-two-five.md).

## Public API (implemented)
- `ThreeTwoFive` — `GameRules` (`meta` with rule sources, deck `DECK` and `shuffle_rounds` = `ShuffleRounds::MIN` (40); `new_hand`, `next_hand` (the match goes on; a changed seat set starts a new one), `deck`, `deal_plan`, `legal_actions`, `apply`, `on_reveal`, `view`, `public_view`); `plugin()` → `RulesPlugin<ThreeTwoFive>`; `sources()`.
- `DECK` — `DeckSpec::Stripped` with the 30 cards; `TRICKS` (10); `MATCH_LENGTHS` (`[3, 6, 9]`).
- `ThreeTwoFiveOptions { deals: u8, exchange: Exchange }` (default 6 deals, `Exchange::Pull`) — `to_bytes`. `Exchange` — `Pull` or `None` (`Pull` took `OweTricks`' encoding index 0).
- `ThreeTwoFiveAction` — `Trump(Suit)` (the 5-seat, after five cards), `Pull(slot)` (a slot of the short player's hand), `Give(slot)` (a card back), `Play(slot)`; `to_bytes`.
- `Chairs { five, three, dealer }` — `order()` (5, 3, dealer: deal and first-trick order), `quota(seat)`, `next()` (the 5-seat deals next).
- `MatchScore { deals, dealer, points, pulls }` — `leaders()`. `Pull { from, to, cards }` (pulls due). `Return { seat, to, pulled, slot, hand }` (a card given back, with the giver's hand at the time).
- `ThreeTwoFiveState` — public state of one deal: the match before it, the last deal's result, chairs, slots held per seat, trump, current trick, tricks counted per seat, pulls left, cards given back, cards played, voids shown, last trick, phase, result.
- `ThreeTwoFiveView` — `deals`, `score`, `last_deal`, `chairs`, `hand` (own cards), `hand_sizes`, `trump`, `trick`, `led`, `winning`, `taken`, `pulls`, `returns`, `voids`, `turn`, `step`, `tricks`, `last_trick`, `result`.
- `Step` (`Trump`, `Pull`, `Give`, `Play`, `Dealing`, `Over`), `Played { seat, slot, card }`, `TrickResult { cards, winner }`, `DealResult { chairs, tricks, revoke, bad_returns, after }`.

## Decisions (M5; approved by the user: 1 and 3–10 after PR #47, 2 with the real pull after PR #49)
House rules (numbered as in the rules doc): 1. a stripped deck in core (`DeckSpec::Stripped`, a core change); 2. the card given back must come from a suit the puller holds three of, checked once every card is up (a revoke-style penalty; not judged when a revoke ends the deal); 3. no permanent high sevens; 4. trump always named; 5. one point per trick; 6. first dealer = last seat, the deal always rotates; 7. no all-ten bonus; 8. follow suit checked once face up, a revoke ends the deal (revoker 0, the others at least their quota); 9. an aborted deal is replayed from the match before it; 10. 40 shuffle rounds.

Engine:
- **The deal is staged.** The deal plan gives five cards to each seat (slots 0–14, chair order); `Trump` returns `Effect::Deal` for slots 15–29 (three each, then two each) and the 5-seat's turn. The room accepts no move until that deal is done.
- **Following suit is checked after the reveal.** A card off the led suit is a claim of a void; a later card of that suit in the same deal is a revoke.
- **Pulls** are worked out when a deal ends, for the next deal's chairs, in the sources' pull order, and stored in `MatchScore::pulls`. None after the last deal or with `Exchange::None`.
- **The pull** comes after the whole deal and trump, before the first lead: `Pull(slot)` returns `Effect::Transfer` of that slot from the short player to the puller, then `Give(slot)` (any held slot but the one just pulled) one back. The rules move the slot when the effect is returned; the room takes no move until the dealer has handed the card over. Legal `Give`s are the cards of the giver's suits with three or more cards (its own device knows them).
- **Cards given back are judged at the end of the deal**, from the cards played: a giver whose card came from a suit it held fewer than three of (counting the `Return::hand` it recorded) is in `DealResult::bad_returns` and scores like a revoker. A revoke ends the deal before every card is up, so returns are then not judged.
- One room hand per deal; `HandOver { game_over }` is true after the match's last deal.

## Invariants
- Deterministic; ordered collections only; no coins.
- State never holds a face-down card's value: only slot ownership plus cards revealed through `on_reveal`.
- The public view equals any seat's view with its hand removed (tests check every seat after every move).
- Every dealt slot is in exactly one place: a hand (its holder after any hand-over), the current trick or a finished trick; only played cards are ever turned up (checked after every move).
- Tricks counted in a deal add up to 10 (no revoke), and match points to 10 per deal.
- Exactly one seat can act, except while the dealer works (none).
- `meta().sources()` and `docs/games/three-two-five.md` cite the same sources.

## Dependencies
`cipher-cards-core`, `serde`, `postcard` (options/action encoding). Dev: `cipher-cards-dealer` with `insecure-test-dealer` (whole matches through `Room` + dealer). Scenarios in `tools/sim` (`three-two-five`).
