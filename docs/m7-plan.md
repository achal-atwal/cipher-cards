# M7 plan — hardening

**Status: approved (user, before PR 1).** Every scope decision is listed under "Decisions". **M7 is done** (close-out: [`docs/m7-close-out.md`](m7-close-out.md)). PRs 1–6, 8, 9 and 10 are done (this plan, the M6 follow-up tests, hole-punched routes, who was removed and why, illegal-action kicks and failover from a cheating host, proof rounds across cores, log trimming, diagnostics, the close-out). PR 6 met the performance target (1.60 s), so PR 7 is not built.

Sources: [architecture](architecture.md) §13 (M7 row: "Cheat detection UX, perf, packaging for Win/macOS/Linux"), §5–§6 (cheating, performance, log trimming), §11–§12 (`tracing`), the M4–M6 close-outs (deferred items) and requirements FR-19, FR-21, NFR-3, NFR-5, NFR-7.

## Goal

Make what M1–M6 built **trustworthy and lighter to run**:
1. Cheating is caught in every case the requirements name, and players always understand what happened when someone cheats, stalls, times out or leaves.
2. Shuffles get faster on multi-core machines, so two decks stay within "a few seconds" (NFR-5).
3. The log stops growing with the game: late joiners start from the last checkpoint.
4. Diagnostics are available on request and never contain cards or secrets.

It also closes the cheap M6 follow-ups. Packaging and the real-network checks move to a new **M9 Release**, after M8 (see "M9"). There is no protocol version bump: nothing is released, so the wire format changes under version 1, as in M5 and M6.

## Where things stand (what M7 starts from)

- **Cheating is detected but barely shown.** Every peer rejects bad dealer messages and stalls, and a co-signed `Kick` removes the seat. But the TUI only says "The hand was aborted; the next one starts shortly": it doesn't say who, or why. The removed player sees "you were removed from the room" with no reason.
- **Illegal actions are refused, not kicked.** FR-21 and architecture §5 say an illegal move or bad signature is rejected *and the cheater kicked* (amended at the close-out: a bad signature is only rejected, since it proves no sender). Today the host's session refuses the envelope (`Rejected`), it is never logged, and only the host sees it, so nobody else can co-sign a kick. An honest client never sends one (the UI offers only legal moves), so this only matters against a modified client.
- **A cheating host stops the room.** Peers stop with `Diverged` if the host sequences an envelope their session rejects, instead of failing over to the next seat.
- **Performance.** 10 seats, one deck: 1.1 s at 40 rounds and 2.2 s at 80. Two decks at 80 rounds take 4.3 s. All of it runs on one core per peer, and the shuffle chain is about 97% of the time (`crates/dealer-mental/examples/deal_bench.rs`).
- **The log grows forever.** Late joiners and rejoining peers replay from genesis. Checkpoints carry only a state hash, and log trimming is a "future task" in architecture §5 and §13.
- **No logs.** `tracing` is planned in §12 but not used, and nothing is written to disk.
- **Wire versioning.** `PROTOCOL_VERSION` is 1 and the libp2p protocol is `/cipher-cards/room/1`, unchanged through several pre-release format changes. M7 adds more wire changes (PRs 5 and 8) under version 1, as M5 and M6 did. **No bump is planned (user decision):** nothing is released, so there are no older peers to interoperate with.
- **M6 follow-ups:**
  - no dedicated room-code squatter or stale-provider tests;
  - no internet play in the `cipher-cards-bot` process tests;
  - hole-punched connections show as "direct";
  - the manual real-network test has not been run;
  - Windows and macOS have not run M6 code.

## Scope

**In:**
- Cheat-detection UX.
- Kicks for illegal actions, and failover from a cheating host.
- Parallel proof rounds (plain `std::thread::scope`), and pipelined verification only if the target below is missed.
- Log trimming to the last checkpoint.
- `tracing` diagnostics, off unless `--log <file>` is given.
- The M6 follow-up tests and the hole-punched route label.
- The M7 close-out.

**Moved to M9:**
- Release packaging for Windows, macOS and Linux.
- The Windows and macOS check.
- The simulator on real `net` nodes.
- The M6 manual network test.

**Out (stay on the roadmap):**
- Bayer–Groth, unless PRs 6 and 7 miss the target.
- Rejoin after an app restart.
- The server modes.
- The relay's Docker image, token and deploy guide.
- Hotspot play.
- The move-history panel.
- M8 (WASM and web).

## Performance target (NFR-5)

**Target: 3.0 s, with a +20% margin, so a pass is ≤ 3.6 s.** The case is shuffle + deal for 10 seats, two decks (104 cards), 80 rounds. It's measured with `deal_bench`'s replay model, with each peer using 4 worker threads (a 4-core laptop). The figure is the median of 5 release runs.
- Anything at or under 3.6 s passes, and PR 6 alone is enough.
- Over 3.6 s, PR 7 is built.
- The one-deck numbers must not get worse.
- The margin absorbs machine-to-machine noise and thread start-up cost; it is not a goal to aim for.

## PR breakdown (final order, one open at a time)

Sizes are rough: **S** is under ~300 changed lines, **M** about 300–800, **L** more than 800.

### PR 1 — `docs: M7 plan` (S)
- **Files:** `docs/m7-plan.md` (this plan), README roadmap and status, architecture §5 and §13 (the M7 row; a new M9 row; log trimming, the performance row and the simulator on `net` moved to their milestones), the requirements' milestone line, `crates/net/CONTEXT.md` (log trimming).
- **Tests:** doc build only.

### PR 2 — `test(net,tui): M6 follow-up tests` (M)
- **Crates:** `crates/net` (tests), `apps/tui` (`cipher-cards-bot`, `tests/processes.rs`).
- **Approach:**
  - A squatter test: a DHT provider that serves another room under a code's key must be refused with `WrongRoom`.
  - A stale-provider test: an old host's record next to the live host's must be skipped, and the join must still succeed.
  - `cipher-cards-bot` gets `--internet`, `--relay` and `--bootstrap`, plus a process test where three bot processes meet by room code through an in-process `apps/relay`.
- **As built:**
  - A squatter that describes its own room is filtered out by the browser before any join: the joiner reaches the real host, and with the real host gone the code is `RoomNotFound`. A host lying about its room in the description is refused with `WrongRoom` by the genesis check, which `a_joiner_checks_the_room_it_asked_for` already tests.
  - Making a squatter needed a test-only hook, `Node::squat_code`, behind `test-support` like `hold_dealer`.
  - The stale provider is a former host that went offline, came back and stepped down: its record stays on the DHT, but as a peer it no longer describes the room. The case where an old host is gone for good was already covered by the failover test.
- **Tests:** the new tests themselves; no behaviour change.

### PR 3 — `feat(net,tui): hole-punched routes` (S)
- **Crates:** `crates/net` (the driver handles DCUtR's success event; a new `Route::HolePunched`, which changes `net`'s API), `apps/tui` (a "hole-punched" tag next to "direct" and "relayed").
- **Tests:** the loopback DCUtR test asserts the new route; a tag rendering test.
- **As built:** DCUtR reports success only on the side whose dial produced the connection. The side that accepts it marks a direct connection that opens to a peer it reached only through a relay, so both ends show "hole-punched". The tag is tested through `view::route_tag`, because `Snapshot` can't be built outside `net`.

### PR 4 — `feat(net,tui): who was removed and why` (M)
- **Crates:** `crates/net` (a new `Snapshot::removals`: a list of `{ seat, name, hand, reason }`, read from the logged `Kick` (stall or bad dealer message), `Timeout` and `Leave` entries; no protocol change), `apps/tui` (status and table lines, the removed player's screen, the results screen).
- **Approach:**
  - Every player sees, for example, "Bea was removed: her shuffle failed its proof check. The hand was aborted; the room is back to the last checkpoint."
  - Or "Cy was removed for holding up the deal for 60 s", or "Dev timed out after 60 s away".
  - The removed player sees the same reason, about themselves.
  - Spectators see it too.
  - No cards or evidence bytes are shown, only the kind of evidence.
- **Tests:** net tests for each removal kind (stall kick, evidence kick, timeout, leave), and TUI render tests of each message, including for the removed player.

- **As built:** the removals are recorded by `protocol`'s `Replica` as each entry is applied (`Replica::removals`; in memory, no wire change), because a `Leave` entry carries no hand number and only the replica knows it. `session` gains `EvidenceKind`, because only it can read a dealer message's kind. `Removal` has no `name`: the removed seat's name stays in `Snapshot::names`. The removed player gets its reason with `NodeEvent::Removed(Removal)`, since its node stops. The TUI shows removals in the aborted-hand banner (every removal aborts its hand or ends the game) and on Results.

### PR 5 — `feat(protocol,session,net): kick illegal actions and fail over from a cheating host` (M–L)
- **Crates:**
  - `crates/protocol`: an appended `KickReason::IllegalAction(envelope)`; existing encodings are unchanged.
  - `crates/session`: keeps a seat's rejected signed envelope as evidence. `propose_kick` and `endorse_kick` re-check it with the voter's own rules.
  - `crates/net`:
    - the host proposes the kick and sends the evidence with `Endorse`;
    - a peer whose host sequences an envelope its session rejects treats the host as lost and fails over, instead of stopping with `Diverged`;
    - it keeps that envelope as evidence for a kick of the old host.
  - `apps/tui`: PR 4's messages gain "made an illegal move" and "the host sent an invalid move".
- **Approach:** only *signed* inputs that are wrong at their own log position count as evidence. A merely stale input (`Stale`, a race) is never evidence. This closes the FR-21 and §5 gap.
- **Tests:**
  - protocol property tests: an illegal-action kick is accepted only with real evidence, and a resend or stale input is refused;
  - sim scenarios with a bot that sends illegal moves;
  - net tests: a cheating peer is kicked, and a cheating host is failed over from and then kicked.

- **As built:**
  - **Evidence by replay.** `Replica::check_illegal_action` replays the log up to the evidence's own position and requires that the envelope is valid there (signer, `seq`, `prev_hash`), is the target's `Act`, lies in the kicked hand, and that the rules reject it. A resend of a logged action is legal there; a stale or forked input fails verification; a removed seat's input is not a rules rejection. `receive_checked` runs this check before a kick with `IllegalAction` is applied, so every peer re-checks it.
  - **Honest nodes never sign an illegal action.** A race could otherwise make an honest action illegal at its own position. `Session::sign` now dry-runs a game action with a new `Room::check_act` in `crates/core` (it applies the action, then restores the game state) and refuses it if the rules do. This is the one change outside the planned crates. `legal_actions` couldn't serve, because it isn't complete (Bluff lists only single-card plays). `Session::sign_unchecked` (hidden) and `Node::cheat` (test support) skip the dry run.
  - **Kick API.** `propose_kick` and `endorse_kick` take the game plugins, since re-checking an action replays the log. `Session::holds_evidence(seat)` lets the host mark a suspect from any kept evidence.
  - **Cheating host.** A peer whose host sequences an envelope its session rejects marks the host as stalled and fails over (`NodeEvent::HostRejected`). If the session kept the envelope as evidence, the takeover kicks its signer: the host itself, if it signed the envelope. The kick comes before the handover, so the record shows the old host (`RemovalRecord::was_host`, `Removal::was_host`). Still `Diverged`: a peer with no other host candidate, and a resync whose fetched log holds a bad entry.
  - **Removal reason.** `RemovalReason::IllegalMove`. The TUI says "Bea was removed: they made an illegal move." or, for the host, "Bea was removed: the host sent an invalid move." The removed player reads "You were removed: you made an illegal move." or "You were removed: as the host, you sent an invalid move." Players who fail over see the notice "The host sent an invalid move; moving to another host."

### PR 6 — `perf(dealer-mental,session,net): proof rounds across cores` (M)
- **Crates:**
  - `crates/dealer-mental`: an `Executor` hook. Prove and verify map the independent rounds through it and absorb the results in round order, so proofs stay byte-identical. The default is sequential, so the dealer stays pure, with no threads.
  - `crates/session`: passes the hook through.
  - `crates/net`: supplies workers sized from `available_parallelism`, using plain `std::thread::scope`, so there's no `rayon` and no new dependency.
- **Tests:**
  - the same proof bytes with 1, 2 and 8 workers;
  - every existing dealer test with workers on;
  - `deal_bench` gains a worker count and is re-run against the target above. The tables in `crates/dealer-mental/CONTEXT.md` and architecture §6 are updated.
- **As built:**
  - **Hook.** `Executor::run(jobs, job)` runs a job once for each index, in any order. `Sequential` is the default. `ShuffleProofSystem` gains `prove_with` / `verify_with`; `prove` / `verify` use `Sequential`. Each round's shuffle and the compressed bytes it commits to (prove), or each opening's recomputation (verify), run as one job. The results are collected by index and absorbed in round order. Verify reports the first failing round's error, as before. A job an executor skips runs inline, so a faulty executor can't change a proof.
  - **Plumbing.** `MentalDealer::set_executor` and `HandVerifier::set_executor`. `Session::set_executor` and `Session::new_with_executor` (so catching up with a hand in progress already uses it); `session` re-exports `Executor` and `Sequential`, so `net` needs no new dependency. `net`'s internal `Workers` (`std::thread::scope`, helpers started per proof, a shared round counter, a helper the OS refuses skipped) sized by `available_parallelism`, set on every session a node creates.
  - **Optional, on by default (user request on the PR).** `NetConfig::parallel_proofs` (a `bool`, default `true`): on runs proofs on one thread per core; off runs them sequentially, starting no thread. There is no thread-count setting. The TUI and `cipher-cards-bot` take `--no-parallel-proofs`. Peers of one room may use different settings, since the proofs are the same.
  - **Tests.** The same proof bytes and verdicts with `Sequential` and 1, 2 and 8 threads, including broken proofs. Every dealer-mental test runs its dealers and verifiers on 4 threads, the crate's default under `cfg(test)`. `Workers` runs each job once for 1, 2 and 8 threads. Parallel proofs off run every round in order on the calling thread. A network room and the three-process Bluff test with players on and off agree.
  - **Result.** `deal_bench --workers 4` on the 8-core development VM, median of 5 release runs. Ten seats, two decks, 80 rounds: **1.60 s** (1.60–1.62 s), against the 3.6 s pass line, so PR 7 is not built. One deck: 0.49 s at 40 rounds and 0.82 s at 80, down from 1.45 s and 2.74 s; one worker (sequential) is unchanged from before this PR (5.44 s for two decks at 80 rounds). The full table is in `crates/dealer-mental/CONTEXT.md`.

### PR 7 — `perf(session,net): verify earlier shuffles while waiting` (M–L; only if PR 6 misses 3.6 s) — not needed: PR 6 measured 1.60 s
- **Crates:** `crates/session`, `crates/net`, possibly `crates/dealer-mental` (verify a shuffle in the background before it is the session's turn to apply it, with the result cached by message hash).
- **Approach:** the due seat proves on its predecessor's output while that shuffle's proof is verified on another core. Seats that are not due verify ahead. Order and acceptance are unchanged: the log still decides.
- **Tests:** results identical to sequential verification under random arrival orders; a bad proof still rejects at the same log position; the benchmark is re-measured.

### PR 8 — `feat(core,protocol,net): trim the log to the last checkpoint` (L)
- **What it does:** a room keeps only the entries since the last co-signed checkpoint (the end of the last hand) plus a snapshot of the state at that checkpoint. A late joiner or a reconnecting peer starts from the snapshot instead of replaying from genesis, so join time and memory stop growing with the length of the game.
- **Crates and approach:**
  - `crates/core`: decode for the room state (`Room::from_canonical_bytes`). `Room` already has a pinned canonical encoding, and the checkpoint's state hash is computed over it, so a decoded snapshot can be checked against the co-signed hash. This is a `core` change: approved as part of this decision, and recorded in `crates/core/CONTEXT.md`.
  - `crates/protocol`:
    - A `Snapshot { checkpoint: SignedCheckpoint, room: bytes, replica: … }` holding everything a `Replica` needs at a hand boundary: seat keys, removed seats, host order and spectators. If the checkpoint hash doesn't cover all of that yet, it is widened, which is a wire change made under version 1.
    - `Replica::from_snapshot`.
    - `Log` starting at a base `seq` other than 0, with the hash chain anchored at the checkpoint's `head`.
    - The dealer needs nothing, since every hand starts a fresh one.
  - `crates/net`:
    - `FetchLog` answers "trimmed before seq N" with the snapshot first.
    - The host trims after each checkpoint, but keeps the previous hand's entries as well, so peers who are one hand behind still catch up from entries.
    - Failover is unchanged, because every peer holds the same snapshot.
    - PR 4's `removals` for trimmed hands come from the snapshot, which carries the removal reasons.
  - `apps/tui`: nothing visible, apart from faster joins.
- **The trade-off (accepted by the user):** a late joiner trusts the checkpoint's voter signatures (a majority of the seated, connected players) for everything before it, instead of re-checking every move and proof itself. That relaxes FR-19 for late joiners only; seated players still check everything live. The FR-19 wording in requirements and architecture §5 is updated in this PR.
- **Tests:**
  - A joiner from a snapshot ends with the same state hash as one replaying from genesis.
  - Checkpoints whose signatures are forged or too few, and snapshots that don't match the hash, are refused.
  - The memory taken by the log stays bounded over 50 hands (a sim property).
  - Failover, rejoin and a removal shown after a trim.
- **As built:**
  - `ActionLog` lives in `core`, not `protocol`, so the base `seq` is a `core` change too (`ActionLog::trim`, `starting_at`, `record_checkpoint`, `base`, `base_head`; `LogError::Trimmed`, `NotACheckpoint`). `Room::from_canonical_bytes` refuses a room that ended with `EndReason::HandStartFailed` (its `RuleError` holds static text), so such a checkpoint is never trimmed to.
  - The snapshot is `protocol::RoomSnapshot { checkpoint, room, keys, removals }`, named apart from `net::Snapshot`. Host order is in the room bytes (host and seats). Spectators are not replica state (they live in `net`), so they are not in it.
  - The checkpoint hash did not cover the keys and removal records, so the signed checkpoint gains `seats_hash` (a wire change under version 1). `SeatKeys`, `RemovalRecord` and `RemovalCause` became serde.
  - A joiner requires every voter of the snapshot's room to have signed (`Quorum::All`), not a majority: that is what `net` completes a checkpoint with, so it is never weaker. Since the snapshot brings its own keys, a snapshot forged by whoever controls every signing key would pass (part of the accepted trade-off).
  - Trimming is done by every node, not only the host: each replica keeps a snapshot at each checkpoint, confirms the co-signed one and trims to the confirmed one before it (`Replica::checkpoint`, `confirm_checkpoint`, `trim`, `snapshot`); non-voters record checkpoints unsigned (`Session::record_checkpoint`). A node that resynced trims again after two more checkpoints.
  - A snapshot can exceed a frame (a kick's evidence per removed seat), so `net` serves it in chunks: `FetchLog` for a trimmed entry gets the first `Response::Snapshot { seq, offset, total, bytes }` chunk, and `Request::FetchSnapshot { seq, offset }` the rest (both appended last to their enums). `MAX_SNAPSHOT_BYTES` caps the whole. A node taking over still catches up from entries only.
  - `net::Snapshot::log_base`; the simulator's opt-in `Sim::set_trim`, with joins and rejoins from the sequencer's snapshot.

### PR 9 — `feat(tui,net,relay): diagnostics with tracing` (M)
- **Crates:** workspace deps `tracing` and `tracing-subscriber` (already in §12; new to the lockfile), `crates/net` (spans and events for connections, relays, the DHT, failover, motions and trimming), `apps/tui` and `apps/relay` (a `--log <file>` flag and `RUST_LOG`; the TUI never logs to the terminal it draws on).
- **Default (decided):** logging is off unless `--log <file>` is given, so nothing is written to disk by default, as today.
- **Approach:** a redaction rule. Log peer ids, seats, log positions, kinds of input and errors. Never log cards, keys, seeds, shares or decrypted values. Logging uses explicit fields, not `Debug` dumps of whole messages.
- **Tests:** a test that runs a whole mental-dealt game with logging captured and asserts no card text, key or seed bytes appear; a flag parsing test.
- **As built:**
  - `net` emits events with explicit fields only, inside a `node` span naming the node's peer id (on its logic thread and its swarm task): every `NodeEvent`, connections and routes, hole punching, relay reservations, DHT announcements and room-code lookups, failover, takeovers, step-downs, handovers, motions and ballots, bans, sequenced inputs (by name), rejected submissions, checkpoints, trims and snapshot fetches. Levels: `info` for what changes the room or the node's links, `debug` for per-input and per-connection detail, `trace` for every request and answer (by kind). Reason strings are logged: they come from rules and checks, which see public state only.
  - The file subscriber lives in `net` behind an optional `diagnostics` feature (`net::diagnostics::log_to_file`, `filter`, `DEFAULT_FILTER` = `info`), used by the TUI. The relay does not depend on `net`, so it has its own `relay::log_to_file` with the same behaviour; its events are reservations, circuits, DHT requests (by kind) and connections.
  - `--log <file>` appends plain text (no colours); `RUST_LOG` is read only when `--log` is given, and a bad filter or unopenable file is an error before the TUI takes over the terminal. The TUI installs no subscriber otherwise, so nothing reaches the terminal it draws on.
  - Room ids, room codes and invite codes are not logged (they let anyone find the room); addresses are, since connectivity is what the logs are for.
  - The capture test is `crates/net/tests/no_secrets_in_logs.rs`, its own test binary so it can install a global subscriber: three mental-dealt seats play until the room ends (a seat cannot cover the stake), and a spectator joins from a trimmed log, all logged at `debug` (libp2p) and `trace` (`net`). It checks that every node and the trimming and snapshot events were logged, and that no line holds a suit symbol, a `Card` dump, a session key or a dealer seed (hex in either case, or a `Debug` byte list). A second test checks that the leak check finds planted leaks. `net` enables its own `test-support` and `diagnostics` features for it through a dev-dependency on itself.

### PR 10 — `docs: M7 close-out` (S–M)
- Review against the requirements (FR-19 as amended, FR-21, NFR-5 with the measured numbers), the M7 findings, and a docs and test sweep. It records the wire changes made under version 1 and the M9 hand-over list.
- **As built:** [`docs/m7-close-out.md`](m7-close-out.md). It finds no behaviour gaps against this plan. The user approved the smaller choices as built and the amended FR-21 (a bad signature is only rejected, since it proves no sender), and kept NFR-5's text, with the measured record noted under it.

**Total:** 9 PRs if PR 6 meets the target, or 10 with PR 7.

| # | Title | Size |
|---|---|---|
| 1 | `docs: M7 plan` | S |
| 2 | `test(net,tui): M6 follow-up tests` | M |
| 3 | `feat(net,tui): hole-punched routes` | S |
| 4 | `feat(net,tui): who was removed and why` | M |
| 5 | `feat(protocol,session,net): kick illegal actions and fail over from a cheating host` | M–L |
| 6 | `perf(dealer-mental,session,net): proof rounds across cores` | M |
| 7 | `perf(session,net): verify earlier shuffles while waiting` (only if PR 6 misses 3.6 s) | M–L |
| 8 | `feat(core,protocol,net): trim the log to the last checkpoint` | L |
| 9 | `feat(tui,net,relay): diagnostics with tracing` | M |
| 10 | `docs: M7 close-out` | S–M |

## Decisions (all made by the user)

- **In scope:**
  - illegal-action kicks and failover from a cheating host (PR 5);
  - log trimming (PR 8), accepting the relaxed FR-19 for late joiners and the `core` decode change;
  - the hole-punched route label (PR 3).
- **Performance:** the target is 3 s with an offset, written as 3.0 s +20% (pass at ≤ 3.6 s). Pipelining (PR 7) is built only if PR 6 misses it.
- **Implementation choices:**
  - the worker pool is plain `std::thread::scope`, no `rayon`;
  - logs are off unless `--log <file>` is given;
  - `CC1-` invite codes stay.
- **No protocol version bump** in M7 or M9: nothing is released, so it isn't needed. `CC1-` invites stay.
- **Roadmap order:** M8 (web) stays next after M7; M9 Release comes after it (no swap).
- **Deferred to M9:**
  - packaging and the Windows and macOS check;
  - the simulator on `net`;
  - the M6 manual network test.

## M9

The roadmap had no M9 before this plan; it ended at M8 (web) and the "Future" items. PR 1 adds an **M9 Release** row after M8, holding the deferrals:
- **Packaging:** release builds for Windows, macOS and Linux. Open choices: `cargo-dist` or a hand-written workflow, targets, the first version number, signing, and sound in the Linux build. Plus the README install section.
- **The Windows and macOS check** of M6–M7 code, through CI, which needs Actions minutes. It covers UPnP, the DNS config read by `hickory-resolver`, QUIC through home routers, `apps/relay`, and the M4 terminal risks (OSC 8 and OSC 52, conhost fonts, Terminal.app).
- **The simulator on real `net` nodes,** for app-level failover and removal coverage.
- **The M6 manual network test** ([`docs/m6-manual-test.md`](m6-manual-test.md)), run before the first release so the release notes can say what was tried on real networks.

M9 comes after M8 (web), as the user decided; the first downloadable release follows the web work. It has no protocol version bump.

## Risks

- **Kick evidence for illegal actions.** A wrong rule could kick an honest player, for example over a race between two inputs. Only signed inputs that are illegal at their own log position count, `Stale` never does, and every voter re-checks with its own rules before signing.
- **Failover from a cheating host** reuses M3's failover. Its known limits (two would-be hosts, two-player rooms) also apply here.
- **Determinism under parallelism.** Proofs must be byte-identical however many cores run them, or peers disagree on the log. PR 6 keeps the round order fixed and tests it across worker counts. The dealer itself stays single-threaded and pure.
- **Log trimming.**
  - A bug in the snapshot or base-`seq` handling could split peers' state, so the tests compare a snapshot join against full replay.
  - A late joiner trusts the checkpoint majority for the history before it, which is the accepted FR-19 change.
  - It touches `core`, `protocol` and `net` at once, making it the largest PR in the plan.
- **Wire changes without a version bump.** PRs 5 and 8 change encodings under version 1, so builds from before and after M7 can't play together. That's harmless while nothing is released, and the user decided no bump is needed.
- **Windows and macOS stay unchecked until M9.** Platform bugs in M6–M7 code may surface late.
- **Logging leaks.** A careless `debug!` could print a card or key. Mitigated by the redaction rule and the capture test in PR 9.
