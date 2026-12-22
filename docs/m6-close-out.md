# M6 close-out review — internet play

Review of milestone M6 against `docs/requirements.md`, the M6 row of architecture §13 and the plan with its approved decisions in `docs/m6-plan.md`. It covers PRs [#54](https://github.com/achal-paytm/cardgames/pull/54)–[#58](https://github.com/achal-paytm/cardgames/pull/58), all merged. Checks were run locally only, since CI is skipped while the GitHub Actions quota is used up.

**Verdict: M6 is complete** (the user declared it done at the close-out; the real-network manual test has not been run yet and is a follow-up). Every planned PR is merged and tested in-process:
- **Internet transports** in `net`: identify, AutoNAT, relay reservations, DCUtR hole punching, UPnP, relayed addresses in the address book and routes per seat ([#55](https://github.com/achal-paytm/cardgames/pull/55));
- **Room codes:** one `XXXXX-XXXXX` code for every room, found by mDNS on the LAN and on the Kademlia DHT over the internet, checked against the genesis ([#56](https://github.com/achal-paytm/cardgames/pull/56));
- **A self-hostable relay**, `apps/relay`: a circuit relay with limits sized for games, plus a DHT server for room codes ([#57](https://github.com/achal-paytm/cardgames/pull/57));
- **The TUI's internet play:** Create's "Play over" row, the room code in the lobby with the invite as fallback, one Join box with a LAN-then-online lookup that can be cancelled, the per-seat route, and the `--internet`, `--relay`, `--bootstrap` and `--no-upnp` flags ([#58](https://github.com/achal-paytm/cardgames/pull/58)).

Nothing in `core`, `protocol`, `dealer`, `dealer-mental`, `session`, the games or `tools/sim` changed in M6, as the plan required (the only change under those paths is one CONTEXT line).

What the automated tests cannot show is real networks: home routers and carrier NAT, the public IPFS DHT, public relays, UPnP and hole punching. That is the user's manual test (`docs/m6-manual-test.md`, decision 7). It has not been run yet (manual test not yet run), so its results table below is empty. The user declared M6 done without waiting for it, and the test is carried as a follow-up. The review found no behaviour gaps. It fixed stale status lines, added a test for the TUI's internet flags and fixed a race in the lookup's status line (listed under "Fixed in this PR"). Several smaller choices from #55–#58 had been merged without an explicit approval; the user approved them all as built at the close-out (finding 2).

## Requirements coverage

| Requirement | Status | Evidence |
|---|---|---|
| FR-1 Anonymous room; the app shows a room code | Met | Every room's code is the first 50 bits of its room id (`RoomCode::of`, `Snapshot::room_code`); rooms are still created under a fresh per-room key with no account. Tests: `code::tests::a_room_code_is_the_start_of_the_room_id`, `the_encoding_is_pinned`. The lobby shows "Room code  XXXXX-XXXXX" and `c` copies it (`app::tests::c_copies_the_room_code_and_i_the_invite`, and the render check in `tests::players_behind_nat_meet_by_room_code_over_the_internet`). |
| FR-2 Join by room code, LAN discovery, `IP:port` or invite | Met in-process; real networks verified only by the manual test (not yet run) | A code is found by mDNS on the LAN (`mdns_finds_a_room_by_its_code_on_the_lan`, ignored: it needs multicast on a real interface) and on the DHT (`a_player_and_a_spectator_join_by_room_code_over_the_dht`, `a_browser_finding_a_code_reports_only_that_room`); an unknown code gives `RoomNotFound` (`a_room_code_nobody_hosts_is_not_found`). The Join box reads either form, with typo errors for each (`code::tests::the_join_box_reads_either_form`, `bad_room_codes_say_why`, `case_spacing_and_look_alikes_are_tolerated`, `app::tests::the_join_box_takes_a_room_code`). The TUI looks a code up on the LAN, then online (`players_behind_nat_meet_by_room_code_over_the_internet`, `a_room_code_found_nowhere_returns_to_join_and_says_so`, `leaving_a_room_code_lookup_aborts_it_at_once`). LAN discovery, `IP:port` and the invite are unchanged from M4. |
| §1 Connectivity: internet P2P with hole punching and relay fallback | Met in-process; real networks verified only by the manual test (not yet run) | Rooms play with every node reachable only through a relay (`tests::internet::a_room_plays_through_a_relay`, and through `apps/relay` in `players_behind_nat_find_a_room_by_its_code_and_play_through_the_relay`). A relayed connection is upgraded by DCUtR on loopback (`a_relayed_connection_is_upgraded_by_hole_punching`). UPnP, real NATs, carrier NAT and the public servers are manual checks 2–5. |
| §1 Dealing on the internet (trustless) | Met | Mental dealing runs unchanged over relayed connections: `a_room_plays_through_a_relay` deals and plays a whole hand through the relay, and the `apps/relay` test deals through it. Relayed streams are Noise-encrypted end to end, so a relay sees no cards (`apps/relay/CONTEXT.md` invariants). |
| FR-22–FR-24 Drop, rejoin, timeout; failover across the internet | Met in-process | Every voter keeps a relay reservation in internet play (decision 6), and the next seat takes over through the relay (`the_next_seat_takes_over_through_the_relay`). A seat that takes over announces the room code, so new joiners find the new host (`the_seat_that_takes_over_announces_the_room_code`). Real networks: manual check 7. |
| NFR-3 Trustlessness | Met | A squatter on a code's DHT key fails the genesis check (`WrongRoom`, as for invites); it would have to grind about 2^50 genesis hashes. A stale provider (an old host) is skipped because only a host answers `Describe`. Both are covered by the existing `WrongRoom` and failover tests rather than tests of their own (finding 6). |
| NFR-4, FR-12 Hidden cards stay private | Met | Unchanged: no private card is sent in plaintext. What the DHT holds is a BLAKE3-derived key with the host's peer id and addresses, which anyone with the code can read (decision 2). |
| NFR-6 Low infra: public libp2p servers only | Met for the defaults | The defaults are the public IPFS bootstrap nodes and relays met through them (`InternetConfig::public`); there is no project-run server. `apps/relay` is optional and run by players themselves (decision 1). In practice public relays cut a relayed game within minutes, so players whose NATs cannot be punched need a self-run relay (finding 7). |
| NFR-7 Several instances on one device | Met | The in-process tests run several app instances and nodes on one machine. The multi-process `cipher-cards-bot` tests still pass, but over loopback without internet play (finding 5). |
| NFR-8 Determinism | Met (unchanged) | No change to the deterministic core; all of M6 lives in `net`, `apps/relay` and `apps/tui`. |
| FR-9, NFR-2 Games as plugins; no core change for networking | Met | No game, `core`, `protocol`, `dealer` or `session` change in M6. |
| FR-20 One `Dealer` interface | Met (unchanged) | A server dealer and the other server modes are a future entry, not scheduled (architecture §13 "Future (server)", added in #58). |

## Manual test on real networks (not yet run)

The checklist is `docs/m6-manual-test.md`. Nothing has been run yet; the results go here when it is.

| Check | Networks (A / B / C) | Result | Notes (times, messages) |
|---|---|---|---|
| 1 LAN stays LAN | | not yet run | |
| 2 Public servers | | not yet run | |
| 3 Own relay (`apps/relay`) | | not yet run | |
| 4 UPnP | | not yet run | |
| 5 Hole punching / relay fallback | | not yet run | |
| 6 Errors | | not yet run | |
| 7 Failover across the internet | | not yet run | |

## Fixed in this PR
- **A test for the TUI's internet flags.** `main.rs` now builds the internet settings in `internet_config(&Args)`. New tests: without flags the public servers are used; `--relay` (repeated), `--bootstrap` and `--no-upnp` set the relays, replace the bootstrap nodes and turn UPnP off; an `IP:port` given as a relay is refused.
- **Stale status lines:**
  - `crates/net/CONTEXT.md` still said "`apps/relay` next"; it now lists PRs 4 and 5 and points to this review. Its known issues and `apps/relay/CONTEXT.md` no longer say "before the M6 close-out" but "until the manual test", with a link here.
  - `docs/requirements.md`: the milestone line and §1's Dealing and Connectivity rows say M6 is done, with the real-network manual test not yet run.
  - `docs/architecture.md` §13: the M6 row is marked done, links this review and names PR 5's lookup cancel.
  - `docs/m6-plan.md`: the status says M6 is done, with the manual test not yet run.
  - `docs/m6-manual-test.md`: the intro says where the results go.
  - `README.md`: the status line, the roadmap row, the docs table and the M6 close-out item.
  - `apps/tui/CONTEXT.md`: the flag tests.
- **The lookup's status-line race (finding 8).** Lookup progress now travels as its own update, `Update::Lookup`, which the app shows only while the room screen is still connecting. A step that arrives after the user left goes nowhere. Test: `app::tests::a_lookup_step_shows_only_while_connecting`.
- **The approvals from the close-out** are recorded (finding 2), here and in `docs/m6-plan.md`.

## Findings

1. **The manual test has not been run yet.** Real NATs, carrier NAT, the public DHT, public relays, UPnP and hole punching were never exercised: this build environment has no internet route, so every automated test runs on loopback or the memory transport with an in-process relay and DHT. M6's internet claims rest on that until the checklist is run. The user declared M6 done anyway; the test is a follow-up.
2. **Choices merged without an explicit approval.** The plan and its seven decisions were approved after [#54](https://github.com/achal-paytm/cardgames/pull/54). These smaller choices were made while building. **All approved by the user as built at the close-out:**
   - **Internet transports** ([#55](https://github.com/achal-paytm/cardgames/pull/55)):
     - a relay whose reservation fails or closes is tried again every 5 s;
     - up to 2 relayed addresses are advertised ahead of direct ones, within the 8-address cap;
     - a new wire request, `Request::Addrs`, tells the host about addresses that change after the `Hello` (see finding 3).
   - **Room codes** ([#56](https://github.com/achal-paytm/cardgames/pull/56)):
     - no checksum: a mistyped code names no room, or a room the host must serve;
     - a 60 s lookup timeout (`CODE_LOOKUP_TIMEOUT`);
     - up to 2 relays met on the DHT are reserved on (`AUTO_RELAYS`);
     - DNS: `hickory-resolver` reads the system DNS config and falls back to Cloudflare's public resolvers when it cannot (Android), instead of failing the node. This means a third-party resolver is a default fallback, though not a project-run server.
   - **`apps/relay`** ([#57](https://github.com/achal-paytm/cardgames/pull/57)):
     - the game limits: 128 reservations, 64 circuits, 8 per peer, 12 hours and 4 GiB per circuit;
     - the identity in a key file (`relay.key`, mode 0600, never replaced);
     - DHT records kept in memory only;
     - it refuses to start without a public address.
   - **TUI** ([#58](https://github.com/achal-paytm/cardgames/pull/58)):
     - "Play over" starts on this network only unless `--internet`;
     - the LAN lookup lasts 5 s before going online;
     - the room code first in the lobby and the invite under it;
     - `c` copies the room code and `i` the invite, at the table too, so the footers say "c: copy code";
     - seat routes are shown only in internet rooms;
     - the room code is typed into the same box as the invite;
     - the flags cannot be changed inside the app.
3. **A wire change without a protocol version bump.** `Request::Addrs` was added under `/cipher-cards/room/1`, and `PROTOCOL_VERSION` stays 1 because nothing is released, as in M5 (M5 finding 4). Bump both once released peers have to interoperate (M7).
4. **A hole-punched connection shows as "direct".** `Route` has only `Direct` and `Relayed`, and after DCUtR the connection really is direct. A "punched" label would help the manual test tell which network pairs punch. It would be one small PR: handle DCUtR's success event in `net`'s driver, add a `Route` variant (`Route` is not `#[non_exhaustive]`, so this changes `net`'s API) and add a TUI tag. The user chose not to add it in #58.
5. **The multi-process tests do not cover internet play.** `cipher-cards-bot` plays over loopback without internet play. Internet play is covered in-process: `net`'s relay and DHT tests, `apps/relay`'s tests with real `net` nodes, and two TUI app instances meeting by room code through an in-process `apps/relay`. A follow-up could give `cipher-cards-bot` `--relay` and `--bootstrap` and add a process test through an `apps/relay`.
6. **Two security checks are covered only indirectly.** The DHT squatter is refused by the same genesis check that the `WrongRoom` test covers, and the stale provider is skipped in the failover test (the old host's record). Neither has a test of its own (recorded in "As built in PR 3").
7. **Public relays cannot carry a game.** They cut each relayed connection after about 2 minutes and 128 KiB, and one 52-card shuffle message is about 1 MiB. Players whose NATs cannot be punched (often carrier NAT on both sides) therefore need a relay without those limits: `apps/relay`, run by one of them or a friend (decision 1). This keeps NFR-6 for the defaults, at the cost that some pairs of networks cannot play with the defaults alone. The manual test should show how common that is.
8. **A race in the lookup's status line, fixed in this PR.** A lookup's progress notice that was already on its way when the user pressed Esc could replace "You left the room" in the status line once (the lookup itself was aborted and never joined). Progress is now its own update, shown only while the room screen connects ("Fixed in this PR").
9. **Windows and macOS have not run M6 code.** CI is skipped, and the last Windows and macOS run was CI run 73, before M6 (M5 finding 5). UPnP, reading the system DNS config (`hickory-resolver` on Windows), QUIC through home routers and `apps/relay` on those systems are untested there. A CI run (or the manual test on those systems) should come before M7's packaging.
10. **Internet failover depends on relay capacity.** Every voter keeps a reservation (decision 6). Public relays cap reservations, so on the defaults a successor behind NAT may be unreachable when those relays are full. The `net` failover limits from M3 still apply, and are more likely over slow links. Manual check 7.
11. **Later work, unchanged:**
    - for `apps/relay`: a Docker image, a shared password or token, and a one-click free-tier deploy guide (architecture §13 "Future (relay)");
    - the server modes (§13 "Future (server)");
    - Wi-Fi hotspot play on mobile;
    - the browser transports (M8);
    - cheat-detection UX and packaging (M7).

## Decisions

**Approved by the user during M6:**
- the plan and its decisions 1–7 (after [#54](https://github.com/achal-paytm/cardgames/pull/54)), with decision 3 as option A (one short room code everywhere);
- the future relay items (Docker image, shared password or token, deploy guide) on the roadmap;
- the server modes moved to one future roadmap entry ([#58](https://github.com/achal-paytm/cardgames/pull/58));
- cancelling a room code lookup at once, and no hole-punched label or spinner for now ([#58](https://github.com/achal-paytm/cardgames/pull/58)).

**Approved by the user at the close-out:**
- the choices in finding 2, from PRs 2–5, as built;
- fixing the status-line race (finding 8) in this PR;
- **M6 counts as done now**, before the manual test, which is carried as a follow-up.

**Open, for the user — follow-ups to schedule, if any:**
- the manual test on real networks (`docs/m6-manual-test.md`; finding 1), its results into the table above;
- the hole-punched label (finding 4);
- internet play in `cipher-cards-bot` with a process test through `apps/relay` (finding 5);
- dedicated squatter and stale-provider tests (finding 6);
- a Windows and macOS CI run (finding 9).

**Roadmap:** M6 is done. The manual test and the other follow-ups stay open. Next is M7 (hardening), which is not started.
