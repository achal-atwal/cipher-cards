# M5 close-out review — games

Review of milestone M5 against `docs/requirements.md`, the M5 row of architecture §13, the rules docs in `docs/games/` and the checklist in `docs/adding-a-game.md`. It covers Bhabhi, 3-2-5 and the card hand-over: PRs [#44](https://github.com/achal-paytm/cardgames/pull/44)–[#51](https://github.com/achal-paytm/cardgames/pull/51), all merged. Seep (M5 steps 1–2) was reviewed with M4 in `docs/m4-close-out.md`. Checks were run locally only, since CI is disabled.

**Verdict: M5 is complete.** Every M5 deliverable is built and tested:
- **Bhabhi:** the rules, the registry entry with both host options, the TUI table, the `cipher-cards-bot` player and `tools/sim` games on both dealers ([#44](https://github.com/achal-paytm/cardgames/pull/44), [#45](https://github.com/achal-paytm/cardgames/pull/45), [#46](https://github.com/achal-paytm/cardgames/pull/46), [#51](https://github.com/achal-paytm/cardgames/pull/51));
- **3-2-5:** the same set, for exactly 3 players with the 30-card pack ([#47](https://github.com/achal-paytm/cardgames/pull/47), [#49](https://github.com/achal-paytm/cardgames/pull/49));
- **Private card hand-over** between seats in both dealers ([#48](https://github.com/achal-paytm/cardgames/pull/48)). Three games use it: 3-2-5's real pull ([#49](https://github.com/achal-paytm/cardgames/pull/49)), Bluff's standard pickup ([#50](https://github.com/achal-paytm/cardgames/pull/50)) and Bhabhi's take ([#51](https://github.com/achal-paytm/cardgames/pull/51)).

The review found no behaviour gaps. The gaps it did find were stale or missing lines in the docs, all fixed in this PR (listed under "Fixed in this PR"). The open items are follow-ups, and none blocks M5. Some choices from #44–#48 had been merged without an explicit approval; the user approved them all at the close-out (finding 1). A flaky app test that failed CI on Windows and macOS is fixed (finding 6).

## Requirements coverage

| Requirement | Status | Evidence |
|---|---|---|
| §1 and §4 Games: Bhabhi (3–10 players, 52 cards) and 3-2-5 (3 players, 30 cards) | Met | `cipher-cards-bhabhi` and `cipher-cards-three-two-five`, each with its rules doc (`docs/games/bhabhi.md`, `docs/games/three-two-five.md`). Player ranges and decks: `bhabhi::rules_tests::meta_and_sources`, `options_round_trip_and_one_pack_is_dealt` and `three_two_five::rules_tests::the_pack_is_thirty_cards_with_two_sevens`, plus `registry::tests::every_entry_is_consistent`. |
| §4 Host-adjustable settings | Met | Bhabhi has the last-card rule (`Waste`, `DrawNext`, `GetAway`) and `take_hand`. 3-2-5 has the match length (6, 3 or 9 deals) and the exchange (`Pull` or `None`). Tests: `registry::tests::bhabhi_options_follow_the_choices` and `three_two_five_options_follow_the_choices`, which cover every combination. |
| §4 Rule notes (standard rules) | Met; choices recorded | Bhabhi: the A♠ opens, follow suit, a thulla stops the trick and the highest card of the led suit picks it up, and the last player holding cards loses (`a_small_game_from_the_opening_to_the_loser`, `a_thulla_stops_the_trick_and_the_highest_picks_up`). 3-2-5: the quotas, trump named after five cards, trick winners, the pull and the card back (`the_deal_gives_five_each_then_names_trump_then_three_and_two`, `the_highest_trump_wins_or_the_highest_of_the_led_suit`, `a_pull_takes_a_card_blind_and_gives_one_back`, `pulls_follow_the_pull_order_of_the_next_deal`). The approved name choice (the UI says "loser") is Bhabhi house rule 1. |
| FR-7 Spectators see public state | Met | Both games implement `public_view` (`bhabhi::rules_tests::observers_see_a_seat_view_without_the_hand`, `three_two_five::rules_tests::the_public_view_has_no_hand`). The TUI's watcher tables are tested in `table::*::a_watcher_sees_the_trick_and_counts_but_no_hand`, and in the app tests `three_players_play_bhabhi_to_the_end_while_one_watches` and `three_players_play_a_three_two_five_match_while_one_watches`. |
| FR-9 Games as plugins; no core change to add a game | Met, with four approved deviations | Each game depends only on `core` and is one registry entry. M5 needed four game-neutral core changes, each approved by the user before it was built: `GameRules::next_hand` (Seep), `Effect::Pick` (Bhabhi's waste draw, [#45](https://github.com/achal-paytm/cardgames/pull/45)), `DeckSpec::Stripped` (3-2-5, after [#47](https://github.com/achal-paytm/cardgames/pull/47)) and `Effect::Transfer` ([#48](https://github.com/achal-paytm/cardgames/pull/48)). Pick and Transfer also changed `dealer` and `dealer-mental`. Nothing changed in `net`. The Bluff and Bhabhi uses of Transfer ([#50](https://github.com/achal-paytm/cardgames/pull/50), [#51](https://github.com/achal-paytm/cardgames/pull/51)) needed no core or dealer change. |
| FR-10 UI offers only legal moves | Met | Both tables send only listed moves. Bhabhi offers followers or a thulla, the A♠ to open, and a draw or take only when legal (`table::bhabhi::tests::the_hand_is_grouped_by_suit_and_only_followers_are_played`, `the_leader_may_take_the_next_hand`). 3-2-5 offers the trump picker, a face-down pull, and only give-backs from a suit of three or more (`table::three_two_five::tests::the_puller_picks_a_card_back_blind_then_gives_one_back`). |
| FR-11 Every peer validates every action | Met | Every sim game checks that all peers agree after every step and that the same seed replays the same game (`seeded_bhabhi_games_agree_and_replay`, `seeded_three_two_five_matches_agree_and_replay`). The process tests report one state hash (`three_processes_play_bhabhi_until_one_is_left_holding_cards`, `three_processes_play_a_three_deal_match_of_three_two_five`). Following suit can only be checked after a card is up. Both games check it then, and a revoke gets the penalty from the rules doc (`playing_a_suit_you_showed_you_lack_is_a_revoke`, `a_revoke_ends_the_deal_and_scores_the_revoker_nothing`, `a_card_given_back_from_a_short_suit_is_penalized_at_the_end`). |
| FR-12, NFR-4 Each player sees only their own hidden cards | Met | `Room` games check privacy after every move (`bhabhi::tests::*`, `three_two_five::tests::*`). With mental dealing there are no private packets, and every card nobody has seen opens only for its holder (`mental_bhabhi_keeps_cards_private_and_conserves_the_pack`, `mental_three_two_five_deals_the_stripped_pack_privately`). Hand-overs reach only the new holder: neither the log nor a third seat nor a spectator can open them (`dealer-mental::handover_tests::a_handed_over_card_reaches_only_the_receiver`, `sim::transfer_tests::handed_over_cards_reach_only_their_new_holder`, `taken_hands_move_privately_with_both_dealers`). The waste draw picks only among public cards (`Effect::Pick`). The tables' `Debug` output shows no cards. |
| FR-13 Turn indicators and recent moves | Met (as scoped) | Both tables mark the turn and show the current trick, the last trick, pickups, pulls and takes. Bhabhi: `the_trick_sits_in_the_middle_of_the_players`. 3-2-5: `the_last_trick_and_deal_are_shown`. The full history panel is still a future item. |
| FR-17, FR-18, FR-21 Fair dealing and cheating | Met | The waste draw is uniform while one seat is honest: each seat's pick share carries a Chaum–Pedersen proof against its committed key (architecture §6 step 7). A hand-over is a re-encryption with a proof that it is the same card (§6 step 8). A bad one is rejected by every peer and leads to a kick, and a withheld one to a stall kick (`bad_hand_overs_are_rejected_by_everyone_and_blame_the_sender`, `a_seat_withholding_or_faking_a_hand_over_is_kicked`, `a_held_back_hand_over_stalls_the_room_until_it_arrives`). |
| FR-22–FR-24 Drop, rejoin, timeout | Met (unchanged) | Hand-overs and picks are dealer tasks like the deal, so pauses, stalls and aborts work the same way (the sim's stall and kick scenarios above). 3-2-5 replays an aborted deal from the match as it stood (house rule 9). |
| FR-25 Rules sources and card rendering | Met | Both games list their sources in `GameMeta`, and these equal their rules docs (`registry::tests::rule_sources_match_the_rules_docs`, `bhabhi::rules_tests::rules_doc_cites_every_source`). Both have round tables and list layouts for small terminals (`a_small_terminal_gets_the_lists`). |
| FR-26 Sound | Met | Each change has its cue, including Bhabhi's thulla pickup, and getting away or losing (`table::*::each_change_has_its_sound`). |
| NFR-5 Latency | Met | Bhabhi deals the whole deck to up to 10 players. At its default of 40 rounds that is the M2 figure of about 1.1 s. A hand-over costs about 183 µs to make and 116 µs to verify per card (§6 step 8), so a whole taken Bhabhi hand costs a few milliseconds. A random pick costs about 90 µs plus 80 µs per share. |
| NFR-7 Several instances | Met | Three processes play Bhabhi and a 3-deal 3-2-5 match over loopback (`tests/processes.rs`). The 3-2-5 run pulls cards and the Bluff run makes a challenge pickup, so hand-overs run over real `net` nodes with mental dealing. |
| NFR-8 Determinism | Met | No floats, clock or unseeded randomness in either game. Ordered maps are used throughout. The sims check that the same seed gives the same log head. |

## Fixed in this PR
- `apps/tui/src/tests.rs`: the seat-swap test waits for every node to reach the bid (finding 6).
- The approvals from the close-out are recorded (finding 1).
- `docs/requirements.md` §1 and §4: M5 is now marked done, and Bhabhi and 3-2-5 are listed as built.
- `docs/architecture.md`:
  - §13: the M5 row is marked done and no longer says "no core change expected"; it names the four core changes and links this review.
  - §9: a "Built in M5" bullet for the Bhabhi and 3-2-5 tables, the hand order and how hand-overs show. Before this, §9 named only the Bluff and Seep tables.
  - §10: the "no change to core" rule now notes the four approved M5 changes that later games can use.
- `docs/adding-a-game.md`: the core-change example lists all four M5 changes; `public_view` points at every built game, not just Bluff and Seep.
- Approvals recorded:
  - Bhabhi house rule 5 (the take limits) as approved after PR #51, in `docs/games/bhabhi.md` and `crates/games/bhabhi/CONTEXT.md`;
  - 3-2-5 house rule 2's details as approved after PR #49;
  - 3-2-5's header now says all ten house rules are approved.
- Status lines:
  - `crates/games/three-two-five/CONTEXT.md`: it still said "rules done"; it now gives the real pull since step 5b;
  - `apps/tui/CONTEXT.md`: M5 done;
  - `tools/sim/CONTEXT.md`: the hand-over scenarios of steps 5a–5d.
- `README.md`: the status line, the roadmap row (M5 done, linking this review) and an M5 close-out item.

## Findings

1. **Some merged choices had no explicit approval.** **All approved by the user at the close-out** and marked so in the rules docs and CONTEXT files (Bhabhi house rules 6–12 in `docs/games/bhabhi.md` and the Bhabhi CONTEXT; the tables in `apps/tui/CONTEXT.md`; the hand-over choices in a new Decisions section of `crates/dealer-mental/CONTEXT.md`):
   - **Bhabhi house rules 6–12** (in place since [#44](https://github.com/achal-paytm/cardgames/pull/44)). Rules 1–5 were the ones asked about; these seven were not:
     - the first trick is played in seat order;
     - the deal starts from the first seat;
     - following suit is checked once the card is up, with the revoke penalty;
     - a false opening is shown and stays in the hand;
     - with no waste card, the player draws from the next player;
     - there are no penalties for mistakes that cannot happen;
     - 40 shuffle rounds.

     Rule 10's fallback was approved with [#45](https://github.com/achal-paytm/cardgames/pull/45), so only its wording is new.
   - **The Bhabhi table's choices** ([#46](https://github.com/achal-paytm/cardgames/pull/46), "open for the user's review" in `apps/tui/CONTEXT.md`):
     - Seep's hand in value order with the ace low;
     - Bhabhi's suits grouped ♠ ♥ ♣ ♦ so colours alternate;
     - no "who is drawing" field in the view;
     - the stopped trick kept as the "last trick" line instead of being held on screen for a moment.
   - **The 3-2-5 table's choices** ([#47](https://github.com/achal-paytm/cardgames/pull/47); its house rules and the core change were approved, the table's choices were not):
     - trump named with a suit picker;
     - a shared match win shown as shared;
     - no new sound;
     - pulls due shown on the short player's badge and in the centre.
   - **The hand-over's review choices** ([#48](https://github.com/achal-paytm/cardgames/pull/48)):
     - one message per giving seat per task;
     - `Released` and `Private` emitted when the task completes;
     - only the current holder may hand a card over;
     - a bad proof reuses the share error text.
2. **The terminal bot never takes a hand in Bhabhi.** Takes are covered by the rule tests, the `Room` games, a TUI table test and the sim on both dealers. No process test runs with `take_hand` on, though hand-overs over `net` are covered by the 3-2-5 and Bluff process tests. A follow-up could teach `cipher-cards-bot` to take and add a `--choices 0,1` Bhabhi process run.
3. **The giver of a hand-over knows the cards it gave.** The short player in 3-2-5, each player whose cards went into a Bluff pile, and a Bhabhi player whose hand was taken all know those cards. The same is true at a real table, and it cannot be avoided (architecture §6 step 8). Recorded, not a gap.
4. **Wire formats changed without a protocol version bump.** Several M5 PRs changed encodings: `RoomState` hashes with the pick counter, `Exchange::Pull` taking index 0 in 3-2-5, and Bhabhi's new options field. `PROTOCOL_VERSION` stays 1 because nothing is deployed, as with earlier pre-release changes. Bump it once released peers have to interoperate (M7).
5. **Windows and macOS: checked once, by the user's manual CI run 73** (on `main` after #51; CI is otherwise disabled).
   - fmt, clippy (plain, with `clipboard` and with `sound`) and the build passed on all three systems.
   - macOS passed the workspace tests and the `clipboard` tests. It failed only finding 6's test, in the `sound` run.
   - Windows failed finding 6's test in the workspace tests. `cargo test` stops at the first failing test binary, so the test binaries after it, its `clipboard` and `sound` test runs and `cargo doc` did not run there.
   - Ubuntu passed everything.

   A run after this fix should confirm Windows. The terminal risks from the M4 close-out (OSC 8 and OSC 52 on the legacy console, conhost fonts, Terminal.app) are untested by CI and belong with M7's packaging.
6. **A flaky app test, fixed.** `tests::the_host_swaps_seats_to_pick_the_seep_partnerships` failed in GitHub Actions run 73 (on `main`) on Windows and on macOS (with the `sound` feature); Ubuntu passed. The test waited only until the host's screen showed its bid, then read Dev's screen. The host is the sequencer, so it applies the deal's last dealer report first; on a slow runner Dev had not yet received that entry and still showed "Shuffling and dealing". **Fix:** the wait now requires every node to have reached the bid (the host's bid prompt and "Waiting for Achal to bid" at the three others), within the tests' 60 s limit, so the check follows the replicated state instead of timing. On one CPU core (`taskset -c 0`) the old test failed 2 of 12 runs with the CI symptom; the fixed one passed 12 of 12. The other app tests already wait on every node they check.
7. **Variants not offered, all recorded in the rules docs:**
   - Bhabhi: two packs for big tables; a series of deals with a loss count (house rule 4 suggests a host option later); taking by any player at any time.
   - 3-2-5: high sevens, trump chosen by a turned-up card, and the bonus for all ten tricks.
   - Bluff: ranking all players after the first winner.

   None is required. Each could become a host option.
8. **Later work, unchanged:** room codes and internet play (M6); cheat-detection UX and packaging (M7); the full move-history panel (FR-13, future); Poker and Teen Patti with coins and pots (future); a dev `proptest` for Bluff.

## Decisions

**Approved by the user during M5:**
- **Bhabhi:**
  - house rules 1–5 (the name, the waste draw as default, blind draws of unknown cards, one deal per room game, and one pack);
  - the core and dealer change for the random draw (asked for after [#44](https://github.com/achal-paytm/cardgames/pull/44)) and its built form, `Effect::Pick`, with the draw's details (after [#45](https://github.com/achal-paytm/cardgames/pull/45));
  - the take option and its limits: leader only, before leading, not at the opening, three or more players in, once per trick, the taker's voids cleared, off by default (after [#51](https://github.com/achal-paytm/cardgames/pull/51)).
- **3-2-5:**
  - house rules 1 and 3–10 and the core change `DeckSpec::Stripped` (after [#47](https://github.com/achal-paytm/cardgames/pull/47));
  - the real pull with the card back checked at the end of the deal (house rule 2, after [#49](https://github.com/achal-paytm/cardgames/pull/49)).
- **Card hand-over:** building the core and dealer change `Effect::Transfer` and using it in every game that needs it (approved before [#48](https://github.com/achal-paytm/cardgames/pull/48)).
- **Bluff:** the sources' challenge. Only the challenged play is revealed, the rest of the pile goes to the loser face down, and the whole-pile reveal is dropped (after [#50](https://github.com/achal-paytm/cardgames/pull/50)).

**Approved by the user at the close-out:** the choices in finding 1: Bhabhi house rules 6–12, the Bhabhi table's and the 3-2-5 table's choices, and the hand-over's review choices.

**Open:** none.

**Roadmap:** M5 is done. Next is M6 (internet). Finding 2 is a small follow-up, finding 6 is fixed, findings 4 and 5 belong with M7, and finding 7 lists future host options.
