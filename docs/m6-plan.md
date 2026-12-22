# M6 plan — internet play

**Status: approved (user, after PR #54); done.** PR 2 (internet transports), PR 3 (room codes), PR 4 (`apps/relay`), PR 5 (the TUI's internet play) and the close-out ([`docs/m6-close-out.md`](m6-close-out.md)) are done; the user declared M6 done at the close-out. The manual test on real networks ([`docs/m6-manual-test.md`](m6-manual-test.md)) has not been run yet and is a follow-up. Requirements: FR-1 (room code), FR-2 (join by room code), NFR-6 (public libp2p servers only), the Connectivity row of requirements §1; architecture §8 (Internet row) and §13.

## Scope

Players on different networks play a room the same way as on a LAN:

1. **Room codes:** every room, LAN or internet, gets one short code; a joiner types it and reaches the host, with no `IP:port`.
2. **NAT traversal:** a host behind a home router or carrier NAT is reached through a relay, and the connection is upgraded to a direct one by hole punching (DCUtR).
3. **Relay fallback:** when hole punching fails, the room plays through a relay.
4. **Failover across the internet:** the successor must be reachable too, so every voter advertises a reachable address (its relay address included) in the existing address book.
5. **TUI:** Create shows the room code; Join accepts it; the lobby shows how each connection is made (direct, hole-punched, relayed).

Out of scope: the browser transports (WebRTC/WebTransport; M8), an online server mode (future; architecture §13 "Future (server)"), log trimming and delta catch-up (tracked).

## How it fits today's `net`

The star around the host stays: only peer-to-host connections carry play, so the internet work is about each peer reaching the host (and the successor, on failover). The sequencer, joins, rejoins, checkpoints and failover are unchanged. **No change to `core`, `protocol`, `dealer`, `session` or the games.** The only `wire` addition so far is `Request::Addrs` (PR 2): a peer whose addresses change after its `Hello` (a relay reservation comes through) tells the host, which shares the address book again.

New in `net` (libp2p behaviours, all from the existing `libp2p` 0.56):

| Piece | libp2p | Use | PR |
|---|---|---|---|
| Identify | `identify` | Observed addresses and the peers' protocols (needed by the others) | 2 (built) |
| Reachability | `autonat` | Whether this node is publicly reachable; confirms external addresses | 2 (built) |
| Relay client | `relay` (client) | A node behind NAT reserves a slot on a relay and listens on its `/p2p-circuit` address | 2 (built) |
| Hole punching | `dcutr` | Upgrade a relayed connection to a direct one | 2 (built) |
| Port mapping | `upnp` | Ask a home router to forward the listen port, so a host is directly reachable with no relay at all | 2 (built) |
| Room codes on the internet | `kad` (client mode) | The host announces a provider record under a key derived from the room code; a joiner looks it up and gets the host's peer id and addresses | 3 (built) |
| Bootstrap names | `dns` | Resolve `/dnsaddr/bootstrap.libp2p.io` (the public bootstrap list) and `/dns` relay addresses; falls back to a fixed resolver config (Cloudflare's public resolvers) when the system's cannot be read, so LAN play never fails on DNS | 3 (built) |

Internet mode is opt-in (`NetConfig::with_internet`); a LAN node runs none of identify, AutoNAT, DCUtR or UPnP, reserves on no relay and advertises no relayed or external address.

### Room code (one code everywhere)

- **Format:** 10 Crockford base32 characters (50 bits), shown as `XXXXX-XXXXX`, taken from the start of the room id, the way the `CC1` invite carries a 10-byte prefix. Every room has one, LAN and internet alike.
- **LAN rooms** resolve it locally: the joiner asks the hosts that mDNS finds to describe their room (`Browser`, `RoomInfo::room_id`) and joins the one whose id starts with the code.
- **Internet rooms** resolve it on the DHT: the key is a domain-separated BLAKE3 hash of the code; the host announces a provider record under it (and refreshes it), and a new host announces it after a failover. Stale providers (an old host) are skipped: the joiner asks each with `Describe` and follows the one that holds the host seat. An internet joiner tries mDNS first, so friends on one network join directly.
- **Checked against the genesis:** a joiner refuses a host whose genesis id does not start with the code (`WrongRoom`, as for invites), so a squatter on the key has to grind about 2^50 genesis hashes to show a joiner the wrong room.
- **Fallback:** the longer `CC1-` invite (the host's `IP:port`s, no discovery) stays, for networks that block local discovery (some hotspots, some office Wi-Fi).
- **Join box:** one field takes either form; a `CC1-` prefix means an invite, `XXXXX-XXXXX` (with or without the dash, any case, look-alike letters folded) means a room code, and each reports its own typos.

**Config:** `NetConfig::internet` (`InternetConfig`): relay addresses (default none), DHT bootstrap peers and finding relays through the DHT (PR 3; `InternetConfig::public()` uses the public IPFS bootstrap nodes and reserves on up to 2 relays met there), and UPnP on or off. All of it is configurable, so a project-run or friend-run node can replace the public ones (architecture §8).

## PR breakdown (one open at a time)

1. **`docs: M6 plan`** — PR #54 (merged).
2. **`feat(net): internet transports`** — identify, AutoNAT, relay client, DCUtR, UPnP; `NetConfig::with_internet` / `InternetConfig`; reservations on the configured relays (retried every 5 s while down) with the relayed address advertised in `Hello`/`Peers`, kept within the 8-address cap; `Request::Addrs`; `Snapshot::routes` (direct or relayed, per seat); join by a relayed address. Tests: in-process relay; a room plays with every node reachable only through the relay; the next seat takes over through it; a relayed connection is upgraded by DCUtR on loopback; a LAN node advertises no relayed address. Also fixes the `NetworkBehaviour` derive's `unreachable_code` warning on Rust 1.100 (it broke `clippy -D warnings` on `main`).
3. **`feat(net): room codes`** — `RoomCode` (encode, decode, validate, typo errors like `Invite`), `Node::room_code`, `join_code` / `spectate_code`, resolution by mDNS and by the DHT (`kad`, `dns`, bootstrap config), provider announce and refresh at the host (and at a new host after failover), `Browser::lookup_code`. Tests: an in-process DHT; joining by code on the LAN and over the DHT, a wrong-room squatter refused, a stale provider skipped, a code found again after failover.
4. **`feat(relay): self-hostable relay`** — a small `apps/relay` binary: relay v2 server with game-sized limits plus a DHT server, for anyone to run on a cheap VPS (decision 1).
5. **`feat(tui): internet play`** — Create: LAN or Internet; the room code with a copy key, the invite as fallback; one Join box for either form; flags `--internet`, `--bootstrap`, `--relay`, `--no-upnp`; the route per seat in the lobby; clear errors ("no route to the host: hole punching failed and no relay is configured"). Tests through the app state machine and in-process rooms. A manual test checklist for real networks.
6. **`docs: M6 close-out`** — review against the requirements, plus the results of the user's manual test on real networks.

**As built in PR 3:** the room code is read from a node's `Snapshot::room_code()` (not a `Node` method), and the browser's lookup is `Browser::find_code`, which filters mDNS rooms and looked-up addresses by the code and, in internet play, asks the DHT. A stale provider is skipped by the `Describe` check (only a host answers `Info`); a squatter on the key fails the genesis check. Joining by code gives up after `NetConfig::code_lookup_timeout` (60 s) with `NetError::RoomNotFound`. The wrong-room squatter and the stale provider are covered by the existing `WrongRoom` test and the failover test (the old host's record is skipped) rather than tests of their own.

**As built in PR 4:** `apps/relay` is a library plus a thin binary (`cipher-cards-relay --public-ip <IP> [--port 4001] [--key relay.key]`, limit flags). Game-sized limits: 64 circuits, 8 per peer, 12 hours and 4 GiB per circuit, 128 reservations, libp2p's rate limits kept. The DHT server keeps records in memory, so a restart forgets announcements until hosts announce again. Tested with real `net` nodes on loopback TCP; a real VPS is part of the manual test.

**As built in PR 5:** Create's "Play over" row comes after the settings (`--internet` starts it on the internet). The lobby leads with the room code (`c`), its reach and, in internet rooms, "direct" or "via relay" per seat; the invite (`i`) follows as the fallback. The Join box reads `CC1-...` as an invite and anything else as a room code. A code is looked up with the LAN node first (5 s) and, on `RoomNotFound`, again with internet on (decision 5); found nowhere, the status says to check the code or ask for the invite, and an internet failure is shown as "Internet play: ..." with `net`'s step (bootstrap, lookup, dial). `Route` has no hole-punched kind, so a punched connection shows as direct. The lookup runs as its own task, so leaving (Esc or `l` on the room screen) aborts it at once. Tests: two app instances behind NAT meet by room code through an in-process `apps/relay`, plus a code found nowhere; the app state machine tests cover the keys, forms and errors.

## Decisions (approved by the user after PR #54)

1. **Relay fallback and NFR-6:** public servers by default, plus a `--relay` setting and the small self-hostable `apps/relay` (PR 4); no project-run default, so NFR-6 holds for the defaults. Public libp2p/IPFS relays limit each relayed connection to about 2 minutes and 128 KiB: enough to coordinate hole punching, not to play (one 52-card shuffle message is about 1 MiB), so players whose NATs cannot be punched need a relay of their own or a friend's.
2. **Internet room codes on the public IPFS (Amino) DHT**, as a DHT client. Lookups take a few seconds and depend on that network's health; the host's peer id and addresses are published under an opaque key, readable by anyone who has the code.
3. **Room code: one short code everywhere** (the user's option A): every room gets the same `XXXXX-XXXXX` code from its room id, checked against the genesis; LAN rooms resolve it by mDNS, internet rooms by the DHT; the `CC1-` invite stays as the fallback; the Join box detects either form.
4. **New libp2p features:** `identify`, `autonat`, `relay`, `dcutr`, `upnp` (PR 2), `kad`, `dns` (PR 3). UPnP is on by default in internet mode, `--no-upnp` turns it off.
5. **Internet mode is opt-in per room:** the host picks LAN or Internet on Create, and joining by a room code that is not found on the LAN turns it on for the joiner, so LAN-only play never contacts public servers or publishes addresses.
6. **Every voter keeps a relay reservation in internet mode,** so a successor behind NAT can be reached on failover (public relays cap reservations, so failover may fail when they are full).
7. **Testing:** this build environment has no direct internet route, so automated tests use an in-process relay and DHT. Real NATs, the public DHT and public relays need a manual test by the user (two machines on different networks, one on mobile data) before the M6 close-out; the checklist comes with PR 5.


**Approved by the user at the close-out** (`docs/m6-close-out.md`, finding 2): the smaller choices made in PRs 2–5, as built (relay retry and advertised addresses, `Request::Addrs`; no room code checksum, the 60 s lookup, 2 auto relays, the DNS fallback; the relay's limits, key file, in-memory records and required public address; the TUI's Play over default, 5 s LAN lookup, panel order, `c`/`i` keys, routes in internet rooms only, one Join box and flags only on the command line).
## Future (after M6; not in scope)

Requested by the user for `apps/relay` once PR 4 has shipped it (architecture §13, "Future (relay)"):

- **Docker image:** a small image of the relay binary, so it runs anywhere a container runs.
- **Shared password or token:** a simple secret set on the relay and given to friends, so strangers' nodes cannot reserve or open circuits on your relay (today a relay serves anyone, within its limits).
- **One-click deploy guide:** step-by-step deployment on a free cloud tier, including setting the relay's public address.

## Risks

- ~~Request-response streams on a relayed connection.~~ Checked in PR 2: libp2p 0.56's request-response opens streams on relayed connections, so a room plays through a relay that allows it (tested). Through a public relay the circuit is cut at its limits; DCUtR has to succeed first.
- Public relay and DHT availability is outside the project's control; errors must say which step failed (bootstrap, lookup, relay, hole punch).
- Addresses in the address book are capped at 128 bytes; a relayed address with two peer ids is about 95 bytes, so the cap holds. Up to 2 relayed addresses are kept ahead of direct ones within the 8-address cap.
- A relay needs to know its own public address (it names it in every reservation); `apps/relay` takes it as a setting (`--public-ip`, `--external`) and refuses to start without one (PR 4).
