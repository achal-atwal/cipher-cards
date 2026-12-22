# M7 close-out review — hardening

Review of milestone M7 against `docs/requirements.md`, the M7 row of architecture §13 and the plan with its decisions in `docs/m7-plan.md`. It covers PRs [#60](https://github.com/achal-paytm/cardgames/pull/60)–[#67](https://github.com/achal-paytm/cardgames/pull/67), all merged. Checks were run locally only, since CI is skipped while the GitHub Actions quota is used up.

**Verdict: M7 is complete**, pending the user's sign-off on this PR. Every planned PR is merged and tested; PR 7 (pipelined verification) was not needed:
- **The plan** and its decisions ([#60](https://github.com/achal-paytm/cardgames/pull/60));
- **M6 follow-up tests:** a room-code squatter, a former host still announced on the DHT, and three `cipher-cards-bot` processes meeting by room code through an `apps/relay` ([#61](https://github.com/achal-paytm/cardgames/pull/61));
- **Hole-punched routes:** `Route::HolePunched` and a "hole-punched" tag in the TUI ([#62](https://github.com/achal-paytm/cardgames/pull/62));
- **Who was removed and why**, for players, spectators and the removed player ([#63](https://github.com/achal-paytm/cardgames/pull/63));
- **Kicks for illegal actions and failover from a cheating host** ([#64](https://github.com/achal-paytm/cardgames/pull/64));
- **Proof rounds across cores**, optional and on by default: 1.60 s against the 3.6 s pass line ([#65](https://github.com/achal-paytm/cardgames/pull/65));
- **Log trimming** to the last checkpoint, with late joiners and rejoins starting from a snapshot ([#66](https://github.com/achal-paytm/cardgames/pull/66));
- **`tracing` diagnostics**, off unless `--log <file>`, under a redaction rule checked by a capture test ([#67](https://github.com/achal-paytm/cardgames/pull/67)).

There is no protocol version bump (user decision): the wire changes were made under version 1, so builds from before and after M7 cannot play together (finding 2). Real networks and Windows and macOS are still unchecked; they are M9 (finding 1). The review found no behaviour gaps against the plan. It found one wording gap in FR-21, about bad signatures, which the user resolved by amending FR-21 (finding 3), and fixed two stale status lines.

## Requirements coverage

| Requirement | Status | Evidence |
|---|---|---|
| FR-21 (as amended in this PR) Detected cheating is rejected by every peer; the signer of an illegal move or bad proof is kicked and the hand aborted; a bad signature is only rejected | Met (finding 3) | Illegal move: `Replica::check_illegal_action` replays to the evidence's own position, and every voter re-checks it (`replica::tests::an_illegal_action_kick_needs_an_action_illegal_at_its_own_position`, `illegal_action_evidence_still_replays_on_a_trimmed_log`, the protocol property test's `IllegalKick` steps, `sim` `an_illegal_move_is_evidence_for_an_immediate_kick`, `net` `a_peer_sending_an_illegal_move_is_kicked`). Cheating host: `players_fail_over_from_a_host_sequencing_an_illegal_move_and_kick_it`. Bad proofs and stalls (from M3): `a_bad_dealer_message_gets_its_sender_kicked`, `a_stalling_dealer_is_kicked`, `players_kick_a_stalling_host_and_the_next_seat_takes_over`. Each kick aborts the hand back to the last checkpoint, as before. |
| FR-19 (as amended in [#66](https://github.com/achal-paytm/cardgames/pull/66)) Signed actions; a joiner after a trim trusts the checkpoint | Met | Seated players still verify every action live. A joiner from a snapshot requires every voter's signature (`Quorum::All`) and the `seats_hash` over keys and removals: `a_trimmed_log_keeps_one_hand_and_a_snapshot_joiner_matches_a_genesis_replay`, `forged_short_and_mismatched_snapshots_are_refused`, `sim` `trimmed_logs_stay_bounded_and_match_an_untrimmed_room` (50 hands, 2–4 seats, a drop and rejoin), `net` `trimmed_logs_serve_late_joiners_rejoins_and_a_failover`. The trust in self-asserted keys is the accepted trade-off (finding 4). |
| FR-22–FR-24 Drop, rejoin, timeout, failover | Met (unchanged), now also after a trim and from a cheating host | `trimmed_logs_serve_late_joiners_rejoins_and_a_failover`, `players_fail_over_from_a_host_sequencing_an_illegal_move_and_kick_it`, `a_lost_seat_is_timed_out_banned_and_the_game_goes_on`, `a_player_leaving_mid_game_is_removed_as_departed`. The M3 failover limits still apply (finding 7). |
| §1 / FR-21 Players understand removals (cheat-detection UX) | Met | `Replica::removals` and `Snapshot::removals`; `NodeEvent::Removed` for the removed player. TUI: `view::tests::removals_say_why_to_others_and_to_the_removed_player`, `tests::players_and_watchers_are_told_who_was_removed_and_why`. No cards or evidence bytes are shown. |
| NFR-5 Shuffle + deal for 10 players within a few seconds | Met against the M7 target | 10 seats, two decks, 80 rounds, 4 workers: **1.60 s** (median of 5; 1.60–1.62 s) against 3.0 s +20% (pass ≤ 3.6 s). One deck: 0.49 s at 40 rounds and 0.82 s at 80 (were 1.45 s and 2.74 s). Measured with `deal_bench`'s replay model on the 8-core development VM, not on a laptop or a real network (finding 5). Table in `crates/dealer-mental/CONTEXT.md`. |
| NFR-8 Determinism | Met | Proofs are byte-identical with any number of workers: `shuffle_tests::proofs_and_verdicts_are_the_same_with_any_number_of_workers` (sequential and 1, 2 and 8 threads, broken proofs included), every dealer-mental test on 4 threads, and `peers_with_parallel_proofs_on_and_off_agree`. The dealer itself stays single-threaded and pure. A snapshot joiner matches a genesis replay (above). |
| NFR-3 Trustlessness | Met | A cheating host is failed over from and kicked instead of stopping the room. Evidence only counts if it is signed and illegal at its own position, and a stale input never counts. Squatters and former hosts on the DHT: `a_squatter_announcing_a_rooms_code_is_never_joined`, `a_former_host_still_announced_on_the_dht_is_skipped`. |
| NFR-4, FR-12 Hidden cards stay private; no secrets in logs | Met | Logging is off unless `--log`. Events use explicit fields under the redaction rule (no cards, keys, seeds, shares, decrypted values, message bytes, room ids, codes or invites). `crates/net/tests/no_secrets_in_logs.rs` logs a whole mental-dealt game and a snapshot-joining spectator at `trace`, and checks it for suit symbols, `Card` dumps and session keys and dealer seeds in hex and as byte lists; `the_leak_check_finds_planted_secrets` checks the checker (finding 6). |
| NFR-7 Several instances on one device | Met | The process tests now include internet play: `three_processes_meet_by_room_code_through_a_relay_and_play_bluff`. |
| §1 Connectivity: route shown per seat | Met in-process | `a_relayed_connection_is_upgraded_by_hole_punching_and_shown_as_such` (both ends); the TUI tag through `view::route_tag`. Real networks: the M6 manual test (M9). |
| FR-9, NFR-2 Games as plugins; core changes only with approval | Met | No game changed. Two `core` changes, both covered by the plan's decisions: `Room::from_canonical_bytes` and `ActionLog`'s base `seq` for trimming (PR 8, approved with log trimming), and `Room::check_act` for the dry run before signing (PR 5, recorded in its "As built"; finding 8). |

## Wire changes under version 1

`PROTOCOL_VERSION` stays 1 and the libp2p protocol stays `/cipher-cards/room/1` (user decision: nothing is released, so there are no older peers). Changes since M6's close-out:
- `KickReason::IllegalAction(envelope)`, appended ([#64](https://github.com/achal-paytm/cardgames/pull/64));
- `seats_hash` in the signed checkpoint, which changes the checkpoint encoding ([#66](https://github.com/achal-paytm/cardgames/pull/66));
- `Request::FetchSnapshot` and `Response::Snapshot`, appended ([#66](https://github.com/achal-paytm/cardgames/pull/66));
- and, from M6, `Request::Addrs`.

`Route::HolePunched`, `Removal`, `NodeEvent::Removed` and `NodeEvent::HostRejected` change `net`'s Rust API, not the wire. No bump is planned in M9 either.

## Docs and test sweep

- Every test named in the plan's "As built" sections and in the table above exists. `cargo test --workspace --locked` passes: 609 tests, 0 failed, 4 ignored; the 4 ignored tests are the three mDNS tests (they need multicast on a real interface) and a hand-over timing test, as before.
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings` and `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked` are clean.

## Fixed in this PR

- **Stale status lines:**
  - `crates/session/CONTEXT.md`: its status did not mention PR 8's `record_checkpoint`, `confirm_checkpoint` and `trim`;
  - `tools/sim/CONTEXT.md`: its status did not mention the illegal-move scenario (PR 5) or `set_trim` and `trim_props.rs` (PR 8);
  - `docs/m7-plan.md`, architecture §13, `docs/requirements.md`'s milestone line and `README.md` (status line, roadmap row, docs table, the M7 list) now say M7 is done and link this review.
- **The user's close-out decisions:** FR-21 amended in `docs/requirements.md`, architecture §5 and `docs/project-context.md` (finding 3); NFR-5's current record noted under it (finding 5); finding 8's approvals recorded here and in `docs/m7-plan.md`.
- **Restart-rejoin on the roadmap:** architecture §7 and §13 and the README now carry a rough size for it (finding 10).

## Findings

1. **Real networks, Windows and macOS are unchecked.** The M6 manual test has not been run, and Windows and macOS have not run M6 or M7 code (the last run there was CI run 73, before M6). Diagnostics, parallel proofs (`available_parallelism`, thread start-up) and file logging are new platform-touching code. All of this is in M9 (below).
2. **Wire changes without a version bump** (above). Harmless while nothing is released; the user decided no bump is needed in M7 or M9. Once released peers must interoperate, a bump of both `PROTOCOL_VERSION` and `/cipher-cards/room/N` comes with the first change after the release.
3. **A bad signature cannot be kicked.** FR-21 lists "illegal move, bad signature or proof" as kickable. An envelope with a bad signature is rejected by every peer, but it proves nothing about who sent it: anyone can put bytes claiming to be seat X on the wire, so there is no evidence other voters could check. Only the host sees which connection it came from, and nobody else could co-sign a kick on that. Illegal moves and bad proofs are signed by their author and are kicked. **The user amended FR-21 at the close-out:** a bad signature is rejected; a signed illegal move or bad proof gets its signer kicked. Architecture §5 and `docs/project-context.md` were updated to match.
4. **Snapshot keys are self-asserted.** A snapshot brings the seat keys that check its own checkpoint (covered by `seats_hash`). So a snapshot forged by whoever controls every voter's key at that hand end passes. This is the accepted FR-19 trade-off for late joiners; seated players still check everything.
5. **NFR-5 was measured with a model, not on a laptop.** `deal_bench`'s replay model has no network transfer, and the development VM has 8 cores (4 workers were used, as for a 4-core laptop). NFR-5 still says "target to be measured", and the user kept that text; the current record (1.60 s for 10 seats, two decks, 80 rounds, 4 threads) is noted under it, outside the requirement, and in architecture §6. Thread start-up on Windows and macOS is unmeasured (finding 1).
6. **The leak check cannot prove a negative.** It finds the encodings it knows (suit symbols, `Card` dumps, hex and byte-list forms of keys and seeds), at the levels it runs. A secret logged in another encoding would pass. The redaction rule (explicit fields, no `Debug` dumps of messages) is the main protection; new log events should follow it.
7. **Failover limits from M3 apply to a cheating host too:** two would-be hosts, the two-player split, entries only the old host held. A peer with no other host candidate still stops with `Diverged`, as does a resync whose fetched log holds a bad entry. These stay on the tracked `net` list.
8. **Smaller choices recorded only in the plan's "As built" sections.** **All approved by the user as built at the close-out:**
   - `Room::check_act` in `core` (PR 5): an action is dry-run before signing, so an honest seat never signs one that could be evidence against it; `Session::sign_unchecked` (hidden) and `Node::cheat` (test support) skip it;
   - removals are recorded by `Replica` in memory, with no wire change (PR 4);
   - the joiner requires `Quorum::All` rather than a majority, and every node (not only the host) trims, keeping one hand of slack (PR 8);
   - snapshots are served in chunks, capped by `MAX_SNAPSHOT_BYTES` (PR 8);
   - a room that ended with `HandStartFailed` is never trimmed to its last checkpoint, because that state does not decode (PR 8). Such a room has ended, so the cost is one extra hand of replay for a late spectator;
   - room ids, codes and invites are not logged; addresses are (PR 9);
   - `net` enables its own `test-support` and `diagnostics` features through a dev-dependency on itself, for the capture test (PR 9);
   - the relay has its own `log_to_file`, a near-copy of `net`'s, so it doesn't depend on `net` (PR 9);
   - the test-only `Node::squat_code` hook behind `test-support` (PR 2).
9. **Parallel proofs are optional** (user request on [#65](https://github.com/achal-paytm/cardgames/pull/65)): `NetConfig::parallel_proofs`, on by default, and `--no-parallel-proofs` in the TUI and `cipher-cards-bot`. Peers in one room may differ, since the proofs are the same.
10. **Rejoin after an app restart stays future work.** It was out of M7's scope. A rough size, about 6 PRs:
    1. a plan (S);
    2. `session` rebuilding a hand in progress from the saved seed and the log (L);
    3. `net` resuming with the saved key, seed and address book (M);
    4. the TUI's saved rooms: key and seed in the OS keychain, the rest in a file, with a lock against two instances and a version check (M);
    5. the TUI's resume screen and a process test (M);
    6. a close-out (S).

    The main risks are a stolen seed or key, two instances running with the same key, and version drift between the saved state and the app. The dealer's randomness already comes from its seed, room, seat and hand number, and the current hand stays in the log after trimming, which is what makes it feasible.

## M9 hand-over

M9 Release (after M8; no protocol version bump):
- **Packaging** for Windows, macOS and Linux. Open choices: `cargo-dist` or a hand-written workflow, the targets, the first version number, signing, sound in the Linux build, and the README install section.
- **The Windows and macOS check** of M6–M7 code through CI (UPnP, `hickory-resolver`'s DNS config, QUIC through home routers, `apps/relay`, the M4 terminal risks, and M7's threads and file logging).
- **The M6 manual network test** (`docs/m6-manual-test.md`), before the first release.
- **The simulator on real `net` nodes**, for app-level failover and removal coverage.

## Decisions

**Approved by the user during M7:**
- the plan and its decisions (before PR 1): illegal-action kicks and failover from a cheating host, log trimming with the relaxed FR-19 and the `core` decode change, the hole-punched label, the 3.0 s +20% target, `std::thread::scope` with no `rayon`, logs off unless `--log`, `CC1-` invites kept, no protocol version bump in M7 or M9, M9 after M8;
- parallel proofs optional and on by default, with no thread-count setting ([#65](https://github.com/achal-paytm/cardgames/pull/65));
- PR 7 not built, since PR 6 met the target;
- FR-19's amended wording ([#66](https://github.com/achal-paytm/cardgames/pull/66));
- restart-rejoin stays on the future roadmap (finding 10).

**Approved by the user at the close-out:**
- the choices in finding 8, from PRs 2–9, as built;
- FR-21 amended: a bad signature is rejected; a signed illegal move or bad proof gets its signer kicked (finding 3);
- NFR-5's text kept as it is, with the current record noted under it (finding 5).

**Open, for the user:**
- declare M7 done by merging this PR.

**Roadmap:** M7 is done once this PR merges. Next is M8 (WASM core and web UI), which is not started; then M9 Release.
