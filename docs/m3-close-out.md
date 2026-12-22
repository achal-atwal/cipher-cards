# M3 close-out review — LAN

Review of milestone M3 (`session`, `net` and the room-lifecycle changes in `core` and `protocol`) against `docs/requirements.md`, done at the M3 wrap-up after steps 1–4b-2 (PRs [#20](https://github.com/achal-paytm/cardgames/pull/20)–[#25](https://github.com/achal-paytm/cardgames/pull/25), all merged).

**Verdict:** M3 is complete. Every requirement in scope for LAN play is met and tested over real nodes: discovery and manual dial, the lobby and its settings, play with mental dealing, drop, pause, rejoin, timeout, co-signed kicks with bans, spectators, late joiners, checkpoints and host failover. One coverage gap was found and closed at the wrap-up (late joiners had no network test). The open items are either UI work for M4 (display names, the spectator-to-seat flow), internet play for M6 (room codes, invite codes, relays), or known limits of the failover and the tracked `net` gaps, all now on the roadmap. None of them needs a change to the dealing, the signed log or the sequencer design.

## Requirements coverage

| Requirement | Status | Evidence |
|---|---|---|
| FR-1 Anonymous room; the app shows a room code | Met for LAN; room code is M6 | `Node::create` hosts a room under a per-session key (`fresh_key`), with no account. A LAN room is found by mDNS (`Browser`, `RoomInfo`) or an address; the room code needs internet rendezvous (M6). |
| FR-2 Join by room code, LAN discovery, manual `IP:port`, invite code | Partly: LAN discovery and `IP:port` met | mDNS discovery and room browsing (ignored tests, need multicast); `manual_addrs` dials QUIC then TCP (loopback TCP and QUIC tests); a joiner tries addresses in order and refuses a host of another room. Room codes are M6; the invite code is open (finding 2). **Update (M4 step 1):** the LAN invite code is built (`net::Invite`, `CC1-` + base32 with a checksum, shortened after M4 step 2a; `Node::invite`, `Node::join_invite`); only room codes (M6) remain. |
| FR-3 Display name per session | Not built; **met since M4 step 1** | No name was carried anywhere (finding 3). **Update (M4 step 1):** `core::DisplayName` (1–20 ASCII characters, checked on decode) in the genesis and the signed `Join`; equal names shown numbered ("Achal (2)"), fixed at join and stored in the room state; tested in `core`, `protocol` and over the network. |
| FR-4 Room size within the game's limits, global cap 10, 1 player is a lobby | Met | `core::MAX_SEATS` 10 and each game's `max_players` bound `Room::join_seat` (`RoomError::RoomFull`); a game starts only within the game's player range. The `connection_limit` setting (game maximum to 32, host included) caps peers including spectators; tested with a full room of 10. |
| FR-5 Host selects game and settings | Met | Lobby-only host settings in the genesis: game, rejoin timeout, `stall_timeout` (30–180 s), `connection_limit`, shuffle rounds; others are refused with `NotHost`. Starting coins wait for coin games (M5). |
| FR-6 Host starts within the player range | Met | `Room` refuses a start outside the range; over the network the host starts the game, including a host that took over in the lobby (failover test). |
| FR-7 Spectators (public state only); late joiners take a seat at the next hand | Met; spectator-to-seat flow is M4 | `Node::spectate` follows the public log, holds no seat, signs nothing and has every input refused (test). **New at the wrap-up:** a late joiner takes a pending seat mid-hand, has no legal actions and plays from the next hand (test). A spectator takes a seat through a new joining node (finding 4). |
| FR-8 Host leaves; another player takes over automatically | Met | Step 4b-2: host lost mid-hand and in the lobby (with a spectator), host stalling the deal, old host returning and stepping down (tests). Known limits in finding 5. |
| FR-9 Games as plugins | Met | `net` and `session` take `GamePlugin`s and never name a game; no `core` change for any game. |
| FR-10 UI offers only legal moves | Met at the API; UI is M4 | `Snapshot::legal_actions` per seat (empty for a pending seat, tested). |
| FR-11 Every peer validates every action | Met | The host's session is the judge of order; every peer re-applies each sequenced envelope and stops (`Diverged`) on a rejected one; inputs over the caps are refused before sending or by the host (test). |
| FR-12 Each player sees only their own hidden cards | Met | Only mental dealing runs over the network; each seat's view shows its own card only (test); `Snapshot` and `NodeSetup` `Debug` hide views and keys. |
| FR-13 Turn indicators and action log shown | M4 (UI) | The data is in `Snapshot` and the log. |
| FR-14–FR-16 Coins | M5 | Coin snapshot and restore on abort already exist in `core` (M1). |
| FR-17, FR-18 Host cannot see or rig cards; joint shuffle | Met | Unchanged from M2; the host is only the sequencer over the network too. |
| FR-19 Signed, verifiable history | Met | Joiners and rejoiners fetch and replay the whole signed log; hand-end checkpoints are co-signed by every voter over the network and checked by every peer (test). |
| FR-20 Single `Dealer` interface | Met | Unchanged; the session drives any `Dealer`. |
| FR-21 Cheating rejected; cheater kicked; hand aborted | Met | Co-signed kick on dealer-message evidence (garbage dealer message test) and for a stall (withholding test), each told to the kicked peer (`Removed`), who is then banned. |
| FR-22 Drop pauses and waits for rejoin up to the timeout | Met | The host sequences `Disconnect` when the last connection closes; the room pauses (test). |
| FR-23 Rejoin with the same seat and hand | Met | Redial, re-fetch, `resync_replica` keeping the dealer and hand, `Reconnect` (test); a seat freed in the lobby joins again (`SeatLost`, test). Rejoin after an app restart is a future option. |
| FR-24 Timeout aborts the hand; out for good; no key backups | Met | Co-signed timeout after the rejoin deadline; the returning peer sees `Removed` and is blocked; the next hand starts without it (test). |
| FR-25, FR-26 TUI, sound | M4 | **Update (M4 step 2a):** FR-25 partly: `apps/tui` with keyboard menus for Home, Create, Join and Lobby over `net`; card rendering comes with the Bluff table (step 2b), sound (FR-26) with step 2c. **Update (M4 step 2b):** FR-25 met for Bluff: the table renders the seat's own cards, the players, the pile and the challenge reveal, driven by keys; Results follow the game. FR-26 (sound) remains for step 2c. **Update (M4 step 2c):** FR-26 met with the `sound` feature: tones for the deal, plays, your turn, challenges and the end, on by default with a mute toggle (`m`, `--mute`). |
| NFR-1, NFR-2 Portability, extensibility | Met | No game or platform code in `net`; the memory transport serves in-process apps. |
| NFR-3 Trustlessness | Met | No peer is trusted: motions need a majority of the voters other than the target, each judging by its own clock and log; a peer follows only a node that holds the host seat by the log it serves; a takeover's catch-up applies only entries its session accepts. |
| NFR-4 Privacy | Met | As FR-12; no secret or private card is sent, logged or printed. |
| NFR-5 Latency | Unchanged from M2 | Proof checks run on each node's logic thread, so they never stall heartbeats; the speed-ups and Bayer–Groth stay on the roadmap. |
| NFR-6 Low infra | Met for LAN | No servers at all on a LAN; public libp2p rendezvous and relays come with M6. |
| NFR-7 Testability | Met | Many nodes per process over the memory transport; loopback TCP and QUIC on separate ports. |
| NFR-8 Determinism | Met | `session` and the rules stay sans-I/O with an injected clock; the network tests use a shared manual clock and agree on log head and state hash. |
| NFR-9 Low-end graphics | M4 | |

## Tests added at the wrap-up
- `net` room test `a_late_joiner_takes_a_pending_seat_and_plays_from_the_next_hand`: two players start a hand; a third node joins mid-hand and is given the pending seat 2. Every node agrees while the seat set stays at seats 0 and 1 and the joiner has no legal actions; after the hand, all three are seated and play a further hand to agreement (FR-7; until now late joiners were covered only in `core`, `protocol` and `tools/sim`).

## Findings

1. **Late joiners had no network test** (FR-7; coverage gap). **Fixed at the wrap-up** with the test above.
2. **No invite code** (FR-2 fallback). A long copy-paste code (for example the room id plus the host's listen addresses, base32-encoded) needs a format decision and belongs with the M4 join screen or with M6's room codes. Not built; on the roadmap. On a LAN, discovery and `IP:port` already work. **Built in M4 step 1:** `net::Invite` (format approved by the user after PR #27; recorded in `crates/net/CONTEXT.md`), joining by invite in `net`, and the lobby's place for it in architecture §9.
3. **No display names** (FR-3). The natural place is `RoomInput::Join` (signed, logged, so every peer agrees on the names), which changes the wire format and the pinned hashes; it needs a user decision on length and character limits and on whether names may change mid-game. Not built; proposed as the first M4 sub-step. **Built in M4 step 1:** in `RoomGenesis` and `RoomInput::Join`, with the rules the user approved; numbering stored at join (`crates/core/CONTEXT.md`); pinned hashes updated deliberately.
4. **A spectator cannot take a seat in place** (FR-7). A spectating `Node` never joins; to take a seat the app starts a joining node (the spectator's log fetch is repeated). Fine for M4's UI flow; an in-place upgrade is a small later `net` change if wanted. **Update (M4 wrap-up):** the app's flow is built: `j` in the room makes a watcher a player through a new joining node (`docs/m4-close-out.md`).
5. **Known failover limits** (FR-8; documented in `crates/net/CONTEXT.md`, now each on the roadmap):
    - two would-be hosts (a partition, or peers whose logs name different hosts) both take over; only one gets a majority, the other waits until it is lonely and steps down; in a two-player room each side is a majority of one, so both carry on until they find each other;
    - entries only the old host (or a voter outside the gathering) held are lost;
    - a dealer message the old host logged alone is dropped when it steps down while its dealer counts it as sent, so its seat may stall and be kicked;
    - a host kicked for stalling is never told and keeps hosting nobody until shut down;
    - stall detection uses each peer's own clock, so peers abandon a stalling host at different times;
    - a lonely host steps down on any peer's `Describe` answer for the room (it then checks the served log);
    - every peer re-fetches the whole log from a new host (no delta).
6. **No test forces a successor to catch up from a longer peer log.** The catch-up path runs in every failover test, but the logs gathered are equal or the successor's is longest; a test needs a way to hold back one sequenced entry from the successor. Listed; worth adding with the delta catch-up work.
7. **Tracked `net` gaps from steps 4b-1 and 4b-2** (unchanged): backpressure on the logic thread's input queue; finishing a checkpoint when a voter drops before signing; checking checkpoints from before a resync; bans shared beyond the host.
8. **`tools/sim` still runs on its own synchronous transport.** `net`'s own tests run real nodes, but the simulator's scripted games and fault injection do not go over `net` yet. On the roadmap.
9. **Later work, unchanged:** log trimming (needs a user decision; relaxes FR-19 for late joiners), rejoin after an app restart, internet play (room codes, relays, hole-punching; M6), and the speed-ups (parallel proof rounds, pipelined verification) before Bayer–Groth.

## Decisions taken at the wrap-up
- **The six step-4b-2 decisions are approved** (the user's go-ahead after PR #25): the failover timings, the successor rule, address bytes instead of libp2p's serde feature, stall detection by local clock with a kick that falls back to a disconnect, catch-up from the longest log followed by a full re-fetch, and stepping down on a `Describe` answer with the log replaced. Recorded in `crates/net/CONTEXT.md`.
- **Proposed (needs user approval):** display names (finding 3) and the invite code (finding 2) are listed rather than built, as both change a format; display names are proposed as the first M4 sub-step.
- **Roadmap:** every deferred item above has a row in architecture §13 and a line in the README status list.
