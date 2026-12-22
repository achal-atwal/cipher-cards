# crates/registry

**Status:** M4 step 2a done (package `cipher-cards-registry`, lib `cipher_cards_registry`): the compile-time list of game plugins, with each game's host options described for frontends. Entries: Bluff, Seep since M4 step 3, Bhabhi since M5, and 3-2-5 since M5 step 4. Frontends show each entry's rules sources (`meta().sources()`) since M4 step 4a, each game's partnerships (`teams`) since M4 step 4b, and each game's hand order (`hand_order`) since M5 step 3c.

## Purpose
One place that knows every game this build can play: nodes get their plugins from here, and frontends draw each game's settings from the entry's option fields without knowing its options type, so a new game shows up in every frontend without frontend changes.

## Public API
- `all() -> &'static [GameEntry]` (frontends list games in this order), `get(&GameId) -> Option<&'static GameEntry>`, `plugins() -> Vec<Box<dyn GamePlugin>>` (a fresh plugin of every game, for `net::NodeSetup`). `ENTRIES` is the static list itself.
- `GameEntry` — `plugin()`, `meta()`, `fields() -> &[OptionField]`, `default_choices()` (the first choice of every field), `encode(&[usize]) -> Result<Vec<u8>, RuleError>` (the `RoomSettings::options` bytes for one choice index per field; wrong length or an index out of range is `InvalidOptions`), `default_options()`, `decode(&[u8]) -> Option<Vec<usize>>` (the choices that encode to these bytes, found by trying every combination, at most 4096; `None` for options no choice gives, e.g. another client's), `deck(&[usize]) -> DeckSpec` (for the expected shuffle time), `teams(players) -> usize` (M4 step 4b: how many partnerships that many players form, 0 when everyone plays alone) and `team_of(position, players) -> Option<usize>` (with `k` teams, the player at position `p` in seat order is on team `p % k`), so the lobby can mark teams without knowing the game, and `hand_order() -> HandOrder` (M5 step 3c).
- `OptionField { label, choices }` — one host option as a fixed list of choices, the first the default.
- `HandOrder` — how frontends sort a player's hand, presentation only (the rules never see it): `Rank { ace_low }` (by value, suits ♣ ♦ ♥ ♠ breaking ties; the ace below the two when `ace_low`) or `Suit` (grouped ♠ ♥ ♣ ♦ so colours alternate, low to high within a suit, ace high). `key(card) -> (u8, u8)`, and `sort(&mut [(Card, T)])` with `T` (a slot) breaking ties between equal cards.

## Entries
- **Bluff** (`cipher-cards-bluff`): one field, "Decks": "1 (52 cards)" (default) or "2 (104 cards)", encoded as `BluffOptions { decks }`. Hand order by rank, ace high (claims name a rank).
- **Seep** (`cipher-cards-seep`, M4 step 3): five fields, first choice the default, encoded as `SeepOptions`: "Lead for a baazi" (100, 50, 150 or 200 points; `target_lead`), "Baazis to win" (1, 2, 3 or 5; `baazis`), "Under 9 points" (loses a baazi, or no penalty; `minimum_points`), "Scoring" (standard, or card majority; `scoring`), "Houses" (any number, or at most two; `limited_houses`). The defaults equal `SeepOptions::default()`. Always one 52-card deck. Two teams with 4 players (positions 0 and 2 against 1 and 3, as `Team::of_position`), none with 2. Hand order by value with the ace low (it counts 1 in captures and builds). The rules accept any lead from 1 to 1000 and 1 to 20 baazis; the list offers pagat's 100 and a few round values (approved by the user at the M4 close-out).

- **Bhabhi** (`cipher-cards-bhabhi`, M5): two fields, first choice the default, encoded as `BhabhiOptions`: "Last card wins a clean trick" ("draw from the waste pile", "draw from the next player" or "get away"; `last_card` `Waste` / `DrawNext` / `GetAway`) and "Taking the next hand" ("not allowed" or "the leader may take it"; `take_hand`, M5 step 5d). One 52-card pack. The defaults equal `BhabhiOptions::default()`. No teams. Hand order by suit (players follow the led suit).
- **3-2-5** (`cipher-cards-three-two-five`, M5 step 4): two fields, first choice the default, encoded as `ThreeTwoFiveOptions`: "Deals in a match" ("6", "3" or "9"; `deals`) and "Under quota" ("pull cards next deal" or "no exchange"; `exchange` `Pull` / `None`). The defaults equal `ThreeTwoFiveOptions::default()`. The 30-card stripped pack (`cipher_cards_three_two_five::DECK`). Exactly 3 players, no teams. Hand order by suit (players follow suit and count trumps).

## Invariants
- Adding a game = one `GameEntry` in `ENTRIES` + one dependency line in `Cargo.toml` + its `games/<name>` crate; no change to `core`, `dealer`, `net` or the frontends.
- Every combination of choices encodes to distinct options that the game's plugin accepts, and decodes back (tested for every entry).
- No I/O; game ids are unique.

## Decisions (M4 step 2a; approved by the user at the M4 close-out)
- **Options as fields with fixed choices**, not free values: enough for today's house rules (deck count) and simple to draw in a terminal or a web form. A game with a numeric option (a stake, say) lists the values it offers; a free-form option kind can be added to `OptionField` when a game needs one.
- **Decoding by trying every combination** instead of a per-game decoder, so an entry only supplies `encode`; the 4096-combination cap keeps it cheap.

## Tests
- Every entry: unique id, `get` finds it, no empty field, every combination creates the game and decodes back to its choices, all combinations distinct; `plugins()` has one per entry.
- Seep: the five labels, the defaults equal `SeepOptions::default()`, a custom combination encodes and decodes, one deck, up to 4 players.
- Rules sources (M4 step 4a): every entry's `GameMeta::sources()` URLs equal, in order, the links in the "Sources" section of its `docs/games/<id>.md` (read with `include_str!` at compile time), and none is empty, so the links frontends show stay the cited ones.
- Partnerships (M4 step 4b): Seep has none with 2 players and two with 4, equal to `Team::of_position`; Bluff has none at any size.
- Bhabhi: the label, the defaults equal `BhabhiOptions::default()`, every combination of choices encodes and decodes, one pack, 3–10 players, no teams.
- 3-2-5: the labels, the defaults equal `ThreeTwoFiveOptions::default()`, a custom combination encodes and decodes, the 30-card deck, exactly 3 players, no teams, hand order by suit.
- Hand order (M5 step 3c): one hand sorted in each game's order (Bluff by rank, Seep with the ace low, Bhabhi by suit), and equal cards keep their slot order.
- Bluff: the field, the default options equal `BluffOptions::default()`, one and two decks, unknown bytes decode to `None`, bad choices are refused, unknown games are not found.

## Dependencies
`cipher-cards-core`, `cipher-cards-bluff`, `cipher-cards-seep`, `cipher-cards-bhabhi`, `cipher-cards-three-two-five` (and each later `games/*` crate).
