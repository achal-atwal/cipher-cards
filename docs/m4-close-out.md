# M4 close-out review — terminal UI

Review of milestone M4 (`apps/tui`, `crates/registry`, `session::presets`, and the display names, invite codes and seat swaps in `core`, `protocol` and `net`) against `docs/requirements.md` and the M4 row of architecture §13. It was done at the M4 wrap-up, after steps 1–4c (PRs [#27](https://github.com/achal-paytm/cardgames/pull/27), [#28](https://github.com/achal-paytm/cardgames/pull/28), [#30](https://github.com/achal-paytm/cardgames/pull/30), [#32](https://github.com/achal-paytm/cardgames/pull/32)–[#39](https://github.com/achal-paytm/cardgames/pull/39), all merged). Checks were run locally only, since CI is disabled.

**Verdict: M4 is complete.** Every M4 deliverable is built and tested:
- the Ratatui app with sound;
- Bluff (and Seep, from M5) playable over the LAN;
- tests with several instances in one process and in separate processes;
- since the wrap-up, the spectator-to-seat flow.

One gap was trivial and is fixed in the wrap-up PR: a watcher could not take a seat from the app (finding 1). Two requirements were only partly met and needed a decision rather than a quick fix (both decided by the user since; see Decisions):
- watchers see the seats but no table (FR-7, finding 2; **built since** in the M4 follow-up);
- the "action log" is the recent moves, not a full history (FR-13, finding 3; the full move-history panel is a **future item**).

Neither blocks M4: the watcher's table was deferred in step 2b, and FR-13's turn indicators and recent moves are built. The rest of the open items belong to M6 (room codes), M7 (packaging and checks on Windows and macOS) or the "future option" rows.

## Requirements coverage

| Requirement | Status | Evidence |
|---|---|---|
| FR-1 Anonymous room; the app shows a room code | Met for LAN; room code is M6 | Create Room hosts under a fresh per-room key with no account (`backend.rs`, `net::fresh_key`). The lobby shows the LAN invite code and its `IP:port`s at every node (`view.rs`; `view::tests::invites_wrap_to_the_panel`, `the_lan_line_leaves_out_the_loopback_flag`). Internet room codes need rendezvous (M6). |
| FR-2 Join by room code, LAN discovery, manual `IP:port`, invite code | Met except room codes (M6) | The Join screen offers the LAN list from `Browser`, a manual `IP:port` (`parse_address`) and a pasted invite, checked as typed (`invite_problem`). Tests: `app::tests::join_by_address_checks_it` and `join_by_invite_reports_typos_and_watches_without_a_name`; `tests::players_create_join_set_up_and_start_a_room` joins one player by invite and one from a real `Browser` lookup; `a_watcher_follows_and_a_wrong_invite_returns_to_join` checks the refusal of another room. The invite format is `net::Invite` (`CC1-`, 35 characters for one IPv4 address). |
| FR-3 Display name per session | Met | `core::DisplayName` sits in the genesis and the signed `Join`, and equal names are numbered. The app checks names as typed (`app::tests::create_needs_a_valid_name`, `the_profile_is_the_default_name`), and every lobby shows "Achal" and "achal (2)" (`tests::players_create_join_set_up_and_start_a_room`). |
| FR-4 Room size within the game's limits | Met | The registry gives each game's player range. The settings form bounds the connection limit at no less than the game's maximum (`settings::tests::limits_stay_in_bounds`), and the start is refused outside the range (core). |
| FR-5 Host selects game and settings | Met (coins wait for coin games: Poker and Teen Patti, moved to the future roadmap after the close-out) | Create Room and the lobby's `s` form cover the game, each game option, the shuffle presets, the stall and rejoin timeouts and the connection limit (`settings.rs`, `session::presets`). Tests: `settings::tests::*` and `session::presets` tests; the host raises the stall timeout and every player sees it (`tests::players_create_join_set_up_and_start_a_room`). The coins row is shown only for coin games, and none exist yet. |
| FR-6 Start within the range; host swaps seats before the start | Met | Enter starts the game (host only). In the lobby, `r` swaps seats with `RoomInput::SwapSeats` (tag 14, signed and logged). Tests: `tests::the_host_swaps_seats_to_pick_the_seep_partnerships` (four nodes agree on the new order and teams), plus the `core`, `protocol` and `net` swap tests from PR [#38](https://github.com/achal-paytm/cardgames/pull/38). |
| FR-7 Late joiners spectate (public state only) and take a seat at the next hand | Met since the M4 follow-up. Watching and taking a seat are met (the seat since the wrap-up), and the watcher's table since the follow-up (finding 2) | "Watch only" on Join follows the room without a seat (`Node::spectate`). **New at the wrap-up:** `j` makes a watcher a player (finding 1). Tests: `tests::a_watcher_follows_and_a_wrong_invite_returns_to_join` (seated in the lobby) and `a_watcher_takes_a_seat_for_the_next_hand_mid_game` (a pending seat mid-game); `net`'s `a_late_joiner_takes_a_pending_seat_and_plays_from_the_next_hand` covers seating at the next hand. Since the follow-up a watcher sees the table from the game's public view (finding 2); `tests::a_watcher_takes_a_seat_for_the_next_hand_mid_game` checks it. |
| FR-8 Host leaves; another player takes over | Met in `net`; the app follows it | The app redraws from each `Snapshot` (host mark, invite refreshed on change). The failover itself is tested in `net` (M3 step 4b-2); there is no app-level failover test (finding 5). |
| FR-9 Games as plugins | Met | The app reads games only from `crates/registry` (`registry::tests::every_entry_is_consistent`). A game without a table gets a seats view (`Table::Unsupported`). Seep was added without any change to `core`, `dealer` or `net`. |
| FR-10 UI offers only legal moves | Met | Bluff sends a pick only when each card is legal alone and the count fits (`table::bluff::tests::moves_the_rules_refuse_are_not_sent`). Seep offers only playable cards and the listed moves (`table::seep::tests::only_playable_cards_are_played`, `overlapping_captures_are_offered_and_highlighted`). |
| FR-11 Every peer validates every action | Met (unchanged from M3) | Each node's session re-applies every sequenced entry. The multi-process runs report one state hash (`tests/processes.rs`). |
| FR-12 Each player sees only their own hidden cards | Met | Tables draw only `Snapshot::view`. Cards seen picked up are never drawn (`table::bluff::tests::cards_seen_in_another_hand_are_not_drawn`), and `Debug` shows no cards (`table::seep::tests::the_debug_form_shows_no_cards`). `cipher-cards-bot` prints no cards. |
| FR-13 Turn indicators and an action log | Partly. Turn indicators are met; the action log is the recent moves | Turn: `▶` badges and a green hand panel (`table::bluff::tests::the_players_sit_around_the_pile_and_the_hand_is_cards`, `table::seep::tests::the_floor_is_cards_in_the_middle_of_the_players`). Log: Bluff shows the current round's plays and the last challenge; Seep shows the last move and last capture. There is no history of the whole game (finding 3). |
| FR-14–FR-16 Coins | Future (with Poker and Teen Patti; M5 when reviewed) | There are no coin games yet. The settings form has the coins row for them (`SettingsForm`). |
| FR-17–FR-21 Fair dealing, cheating | Met (unchanged from M2/M3) | The app always deals with the mental dealer through `net`. A removed node gets "you were removed from the room" (`backend.rs`). Cheat-detection UX is M7. |
| FR-22–FR-24 Drop, rejoin, timeout | Met; the app shows the waits | The banner names the rejoin wait ("Paused: waiting for Bea to rejoin (12 of 60 s)") and the dealer stall wait (`tests::players_create_join_set_up_and_start_a_room`: a player leaves, and the others see it away and the room paused). Rejoin and timeout are tested in `net`. |
| FR-25 Interactive TUI with card rendering and rules sources | Met | Keyboard menus on every screen. Rules sources show on Create Room and in the `?`/F1 panel as OSC 8 links over plain URLs (`view::tests::create_lists_the_games_sources_as_links`, `the_rules_panel_opens_scrolls_and_closes`, `links::tests::*`, `registry::tests::rule_sources_match_the_rules_docs`). Cards are box-drawn with the players around the table, with fallbacks for small, colourless and ASCII terminals (`table::cards::tests::*`, `table::ring::tests::*`, `look::tests::*`, `table::bluff::tests::plain_terminals_get_ascii_cards_without_colours`, the `a_small_terminal_gets_the_lists` tests). |
| FR-26 Sound effects, on by default, mute toggle | Met with an approved deviation | Tones for the deal, play, your turn, challenge, sweep, win and lose, with the mute toggle on `m` or `--mute` (`sound::tests::*`, `app::tests::m_mutes_where_it_is_not_typed`, `table::*::each_change_has_its_sound`). The sound is behind the optional `sound` feature, which is off by default (approved after PR [#35](https://github.com/achal-paytm/cardgames/pull/35)). A default build is silent. |
| NFR-1, NFR-2 Portability, extensibility | Met | The app is a frontend over `net`/`session`. Games come through the registry, and the shared shuffle presets live in `session::presets` for any frontend. |
| NFR-3, NFR-4 Trustlessness, privacy | Met (unchanged) | As FR-12. Nothing is written to disk, and secrets and cards are not logged or printed. |
| NFR-5 Latency | Unchanged from M2 | The shuffle presets show the expected time for the table (`session::presets` `expected_times_follow_the_benchmarks`). |
| NFR-6 Low infra | Met for LAN | No servers. |
| NFR-7 Testability: several instances on one device | Met | `--port` and `--profile` (manual tmux check in step 2a). In-process app tests run up to four instances. Separate processes over QUIC/TCP on loopback: `three_processes_play_bluff_to_the_same_end` and `four_processes_play_seep_in_partnerships` (`tests/processes.rs`, `cipher-cards-bot`). |
| NFR-8 Determinism | Met | The processes report the same final state hash. The app holds no game state of its own. |
| NFR-9 Low-end graphics | Met | Text terminal only, with ASCII and no-colour modes (`--ascii`, `--no-color`, `NO_COLOR`, `TERM=dumb`). |

## Change at the wrap-up
- **Spectator-to-seat flow** (FR-7; the M4 roadmap item; M3 close-out finding 4). In the room, a watcher presses `j` to join the room it watches as a player under its display name, the shared name field, which defaults to `--profile`.
  - The app keeps the target it watched through (`RoomScreen::watching`), and the backend stops the watching node and starts a joining node with a fresh key.
  - In the lobby the watcher takes a free seat. Mid-game it takes a pending seat and is seated at the next hand.
  - Without a valid name, the status line says to pick one on the Join screen.
  - The footer shows "j: take a seat" (at the table too), and the lobby adds "Press j to take a seat."
  - Tests: the two `tests::a_watcher_*` tests above.
- **Docs:** architecture §11 no longer promises a per-profile key and log directory. Keys are fresh per room and nothing is written to disk (finding 4).

## Findings

1. **A watcher could not take a seat from the app** (FR-7; the M4 roadmap item). **Fixed at the wrap-up** (above). The flow still swaps nodes instead of upgrading the watcher in place (M3 finding 4), so the log is fetched again; that is fine at LAN sizes.
2. **No watcher's table** (FR-7, "public state"). A watcher gets the seats, names, phase and banner but no pile, floor, card counts or turn marker, because `GameRules::view` is defined per seat and a spectator holds no seat. Building it needs a public view per game, which is a change to the core trait and to every game (for example a `public_view(state)`, or a view for a non-seat with an empty hand). **Built in the M4 follow-up** (core change approved by the user): `GameRules::public_view(state)`, the state's view with no hand, which Bluff and Seep implement, `net` sends to non-seated nodes as `Snapshot::public_view`, and the TUI draws with every hand face down. Watchers hear plays, challenges and sweeps, never a win or loss.
3. **The action log is the recent moves** (FR-13).
   - Bluff shows the current round's plays, cards discarded and the last challenge; Seep shows the last move, the last capture and the piles.
   - There is no scrollable history of the whole game. Building one needs each table to describe logged `RoomInput`s, plus a panel or key to open it.
   - **Decided by the user:** a full move-history panel is not built now; it is a future roadmap item (an app-only change, no protocol change).
4. **No logging yet; no profile directory** (a deviation from architecture §11 and §12 `tracing`). `--profile` is a label and the default name only, every room uses a fresh key, and nothing is written to disk. This is the approved step-2a decision, but §11 still said "each profile has its own temp key and log dir"; it is corrected at the wrap-up. `tracing` stays planned, for M7 (diagnostics without cards or secrets).
5. **App-level coverage gaps** (no change in behaviour). Host failover and removal are tested in `net` but not through the app; the app only redraws from snapshots. Also, the round table layouts are checked with `TestBackend` and a Linux terminal only. Worth an app-level failover test when the simulator moves onto `net`.
6. **Windows and macOS are unchecked since CI was disabled.** The CI matrix (`.github/workflows/ci.yml`) covers all three OSes, but recent PRs were checked on Linux only. Known risks, each listed in `apps/tui/CONTEXT.md`:
   - OSC 8 and OSC 52 on the legacy Windows console;
   - box-drawing heavy and double lines and the suit symbols in conhost raster fonts (`--ascii` is the workaround);
   - no `TERM` on Windows, so only the flags and `NO_COLOR` apply;
   - Terminal.app ignoring OSC 8.

   Belongs with M7's packaging, or with re-enabling CI.
7. **Small terminals get the list layout.** The round table needs about 72×18 for four Bluff players and about 80×30 for Seep (step 4c). These thresholds were approved by the user with the other step-4c choices.
8. **Later work, unchanged:** room codes and internet play (M6); rejoin after an app restart (future option); a request/accept flow for seat swaps (decided against in step 4b, players ask the host); a choice of sounds; the "warn when a play leaves the floor sweepable" Seep hint (step 3).

## Decisions

**Approved by the user:**
- display names and the invite format (after PR [#27](https://github.com/achal-paytm/cardgames/pull/27), shortened after [#32](https://github.com/achal-paytm/cardgames/pull/32), one version `CC1-` in [#34](https://github.com/achal-paytm/cardgames/pull/34));
- `arboard` as an optional clipboard fallback (after PR [#28](https://github.com/achal-paytm/cardgames/pull/28));
- Seep's bidding always on (after PR [#29](https://github.com/achal-paytm/cardgames/pull/29));
- tones made in code and `rodio` behind the optional `sound` feature, off by default (after PR [#35](https://github.com/achal-paytm/cardgames/pull/35)).

**Approved by the user at the close-out** (they were merged before an explicit approval; each is recorded under "Decisions" in `apps/tui/CONTEXT.md`, and the step 2a, 4b and Seep-option choices also in the `registry`, `session` and `protocol` CONTEXT files):
- **Step 2a:** OSC 52 as the main copy; leaving is stopping the node; `--profile` as a label only.
- **Step 2b:** the 4 s reveal; Esc clears picks instead of leaving.
- **Step 3:** Seep's two-step turn; the last deal's score until the bid or Esc.
- **Step 4a:** OSC 8 printed over the plain URL after each frame; links on by default with `--no-links`.
- **Step 4b:** the host swaps seats alone, with no request/accept flow.
- **Step 4c:** clockwise placement from your left; the 5×4 card size and the overlap limit; the fallback thresholds; colour and ASCII as one pass over the frame; FR-25's added sentence on card rendering.
- **Wrap-up:** the spectator-to-seat flow swaps nodes and uses the shared name field.

**After the close-out:**
- the core change for a watcher's table (`GameRules::public_view`), approved and built in the M4 follow-up (PR [#41](https://github.com/achal-paytm/cardgames/pull/41));
- that PR's app choices, approved after it: a waiting seat sees the watcher's table, watchers get no bluff hint, and watchers hear plays, challenges and sweeps only;
- the full move-history panel (finding 3) deferred to the future roadmap.

**Roadmap:** finding 2 is done (the "M4 follow-up" row), finding 3 is a future item, and the others are on their existing rows.
