# Adding a game — checklist

A step-by-step checklist for adding a card game, built from how Seep was added (M5 steps 1 and 2, M4 step 3). It follows `AGENTS.md`: small modules, one PR each, fmt, clippy, tests and doc clean after every step, and the user's approval before the next step.

The rule that shapes everything: **a game depends only on `core`, and adding one changes no code in `core`, `dealer` or `net`** (FR-9; architecture §10). If the game seems to need a core change (in M5 Seep needed `GameRules::next_hand` for whole matches, Bhabhi `Effect::Pick` for a random draw, 3-2-5 `DeckSpec::Stripped` for its 30 cards and its pull `Effect::Transfer`; all are game-neutral and now there for any game), stop and propose it as its own game-neutral change, with the user's approval, before building on it.

Seep's files are given as the worked example throughout.

## 1. The rules doc, with cited sources

Write it first, before any code: `docs/games/<id>.md` (Seep: [`docs/games/seep.md`](games/seep.md)).

- [ ] **Read the published rules and cite only what you actually consulted.** Seep cites pagat.com (the base rules), Seep Station and GameRules.com. It also says which source was looked for and not found (no Wikipedia article).
- [ ] Write the rules **as they will be implemented**, with sections like Seep's:
  - players and cards;
  - the deal (and any bid);
  - play;
  - the end of a hand;
  - scoring;
  - host options;
  - house-rule choices and variants;
  - UI notes;
  - sources.
- [ ] Number the house-rule choices and say which source each follows, or why it differs. Choices needing the user's decision are listed as open questions.
- [ ] In the sources section, give each source a link and a note on what was taken from it. The same list goes into `GameMeta` (step 2), and a test keeps the two equal.
- [ ] Get the user's answers on the open choices. Seep's three choices were approved after PR #29.

## 2. The game crate

`crates/games/<id>/` (Seep: `crates/games/seep/`).

- [ ] Set up `Cargo.toml`:
  - package `cipher-cards-<id>`, lib `cipher_cards_<id>`;
  - inherit `version`, `edition`, `publish`, `license` and `repository` from `[workspace.package]`;
  - set `[lints] workspace = true`;
  - dependencies: `cipher-cards-core`, `serde` and `postcard` only;
  - dev-dependency: `cipher-cards-dealer` with `insecure-test-dealer`.
- [ ] Add the crate to `[workspace] members` and to `[workspace.dependencies]` in the root `Cargo.toml`.
- [ ] Implement `GameRules` (Seep: `rules.rs`; split helpers into modules such as `floor.rs` and `score.rs`):
  - `meta`, with `with_sources(..)`;
  - `new_hand`, and `next_hand` if state carries across hands;
  - `deck` (a standard pack, or `DeckSpec::Stripped` with a `CardSet` for a game that plays with some cards only, like 3-2-5's 30);
  - `deal_plan`;
  - `legal_actions`, which lists every legal move, because the UI offers only these (FR-10);
  - `apply`, returning effects: `Effect::HandOver` to end the hand, `Effect::MoveCoins`, and for the dealers `Effect::Deal`, `Effect::Reveal` (turn cards face up), `Effect::Pick` (a random choice among public cards, as Bhabhi's waste draw) and `Effect::Transfer` (hand face-down cards to another seat so only it learns them, as 3-2-5's pull, Bluff's pickup and Bhabhi's take). A move that hands cards over needs no new core or dealer code;
  - `on_reveal`;
  - `view`;
  - `public_view` for spectators. Build it like the built games do: the view of no seat, with no hand.
- [ ] Add the options, action and view types, with `to_bytes()` helpers for options and actions.
- [ ] Keep to the invariants:
  - deterministic: no floats, wall-clock or randomness, and ordered maps only;
  - the state holds no face-down card, only slot ownership and cards revealed through `on_reveal`;
  - a seat's own cards come only from its `PrivateHand`;
  - every slot is in exactly one place (conservation).
- [ ] Write the tests (Seep: `rules_tests.rs`, `tests.rs`):
  - rule unit tests, including the source's worked examples;
  - whole hands (and matches) through `Room` and `InsecureTestDealer`, checking conservation and privacy after every move;
  - `meta().sources()` equals the doc's sources;
  - the public view equals every seat's view minus its hand.
- [ ] Write `crates/games/<id>/CONTEXT.md`: status, purpose, public API, decisions, UI notes, invariants, dependencies.

## 3. Shuffle default

- [ ] Choose the game's default shuffle-proof rounds with `GameMeta::with_shuffle_rounds`. Bluff, Seep, Bhabhi and 3-2-5 use `ShuffleRounds::MIN` (40); the core default is 80. The lobby's shuffle presets (`session::presets`: Low 40, Medium 80, High 128, Maximum 256) mark the preset equal to the game's default, and choosing it stores `None`, so the room keeps following the game. Pick the default from the game's deck size and the expected shuffle time (`session::presets::expected_shuffle_time`).
- [ ] Test the value in the crate. Seep's `rules_tests.rs` checks `meta.shuffle_rounds()`.

## 4. Registry entry and host options

`crates/registry/src/lib.rs` (Seep: `SEEP_FIELDS`, `seep_options`).

- [ ] Add the game crate as a dependency of `crates/registry/Cargo.toml`.
- [ ] Add one `GameEntry`:
  - `plugin`;
  - `fields`: each host option as an `OptionField` with fixed choices, the first being the default;
  - `encode`: from choice indexes to the options' bytes;
  - `teams`: how many partnerships a player count forms, or 0;
  - `hand_order`: how frontends sort a hand, a `HandOrder` that fits the play. `Rank { ace_low }` sorts by value (Bluff: claims name a rank; Seep: `ace_low: true`, since captures add values with the ace as 1). `Suit` groups the suits ♠ ♥ ♣ ♦ (colours alternate) and ranks each low to high, ace high (Bhabhi: players follow the led suit). It is presentation only; the rules never see it. Add a `HandOrder` variant (with a test) if none fits.
- [ ] Make the defaults equal `<Game>Options::default()`.
- [ ] Add the game's doc to the `rule_sources_match_the_rules_docs` test (`include_str!` of `docs/games/<id>.md`).
- [ ] Write the registry tests (every entry is already checked for unique ids, round trips and distinct combinations):
  - the labels;
  - the defaults;
  - a custom combination;
  - the deck;
  - the player range;
  - the teams;
  - the hand order (`hands_sort_in_each_games_order`).
- [ ] Update `crates/registry/CONTEXT.md` (the Entries section).

The Create Room and lobby settings forms read these fields, so no app change is needed for the options.

## 5. The TUI table

`apps/tui/src/table/<id>.rs` (Seep: `table/seep.rs`, M4 step 3, redrawn in step 4c).

- [ ] Add `cipher-cards-<id>` to `apps/tui/Cargo.toml`.
- [ ] Write the table type, with these methods:
  - `update(snapshot)`: takes `Snapshot::view`, or for a watcher `Snapshot::public_view`, decodes the legal actions and returns a sound `Cue`. Sort the hand with `table::sorted_hand(GAME_ID, &view.hand)`, which applies the registry's `hand_order`; never sort in the table;
  - `key`: sends only legal actions, and puts the reason for a refused key on the status line;
  - `keys`: the footer text;
  - `draw`: the round layout from `cards.rs` and `ring.rs`, with the list layout for small terminals;
  - `results`.
- [ ] Follow the UI notes in the rules doc.
- [ ] Add a variant to `Table` in `table/mod.rs`, and its id to `Table::for_game`. A game without a table falls back to `Table::Unsupported`, the seats view.
- [ ] Support watchers. Use `draw_watched` and `watching_note` for the bottom panel. Send no win or lose cue to a node without a hand.
- [ ] Add any new sound to `sound.rs` (Seep added the sweep, Bhabhi the thulla pickup).
- [ ] Teach `cipher-cards-bot` (`bot.rs`) to play the game, so the multi-process tests can run it with `--game <id>` and `--choices`.
- [ ] Write the tests:
  - table unit tests on built views: legal moves only, privacy (no other hand's cards drawn, `Debug` without cards), each sound, results, the watcher table;
  - `TestBackend` renders of the round table;
  - an app test with instances playing to the end (`tests.rs`; Bhabhi's has three players and a watcher);
  - a multi-process test (`tests/processes.rs`).

## 6. Simulator scenarios

`tools/sim/src/<id>.rs` (Seep: `sim::seep` and `seep_tests.rs`).

- [ ] Add the game crate to `tools/sim/Cargo.toml`.
- [ ] Add helpers (`view`, `legal_actions`, `act`) and a seeded bot that picks from the legal moves.
- [ ] Add `play(..)`, which runs whole games.
- [ ] Write the scenarios:
  - seeded games over the insecure test dealer, with every peer agreeing on the state hash and co-signed checkpoint after every step;
  - the same over mental dealing (cards reach only their owners, and every dealer report is checked);
  - drop and rejoin where it matters.

## 7. Docs and CONTEXT updates

With every step, in the same PR:

- [ ] `README.md`:
  - the status banner and the milestone checklist item;
  - the file structure line for the crate;
  - the documentation table (link `docs/games/<id>.md`);
  - new dependencies, if any (none should be needed).
- [ ] `docs/architecture.md`: the roadmap row (§13), and §4 or §10 only if a game-neutral core change was approved.
- [ ] The CONTEXT files of every crate touched: the game, `registry`, `apps/tui`, `tools/sim`, and `core` if it changed.
- [ ] Each step's open choices, recorded in the CONTEXT's "Decisions" with their status (proposed, then approved by the user, with the PR).

## 8. Before each PR

- [ ] Run the local checks:
  - `cargo fmt --all`;
  - `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo clippy -p tui --all-targets --features sound,clipboard -- -D warnings`;
  - `cargo test --workspace`;
  - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`.
- [ ] Use a Conventional Commit title (`feat(<id>): …`, `feat(tui): …`). The description names the FR IDs (FR-9, FR-10, FR-12, FR-25) and the milestone, the test evidence, the docs updated and the known issues.
- [ ] Check that no hidden card leaves its owner in plaintext: not in views, logs, `Debug` output or bot output.
