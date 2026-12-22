# apps/relay

**Status:** renamed to CipherCards: the binary is `cipher-cards-relay` (package still `relay`) and identify announces `/cipher-cards/id/1`. M7 PR 9 done: `--log <file>` appends diagnostics (off by default). M6 PR 4 done (`docs/m6-plan.md`, decision 1): a self-hostable relay and DHT server for internet play. Future items (after M6; architecture §13 "Future (relay)"): a Docker image, a shared password or token, a one-click deploy guide for a free cloud tier.

## Purpose
A small binary anyone can run on a cheap VPS (or a home machine with a forwarded port) so friends' rooms do not depend on public relays, whose limits (about 2 minutes and 128 KiB per relayed connection) cut a room off mid-game. It serves:
- **Circuit relay v2** (server) with limits sized for card games, so players behind NAT get a relayed address and can be reached through it until DCUtR hole punching (in `net`) upgrades the connection, or for the whole game when punching fails.
- **A Kademlia DHT server** (`/ipfs/kad/1.0.0`, server mode, in-memory records), so room codes resolve without the public IPFS DHT: nodes use the relay as their DHT bootstrap node and hosts announce their room codes on it.
- **Identify** (`/cipher-cards/id/1`), **AutoNAT** (v1 server) and **ping**, so nodes learn their observed addresses and whether they are reachable.

## CLI
`cipher-cards-relay --public-ip <IP> [--public-ip <IP>] [--external <MULTIADDR>] [--port <n>] [--key <file>] [--max-circuits <n>] [--max-circuit-minutes <n>] [--max-circuit-mib <n>] [--max-reservations <n>] [--log <file>]` (package `relay`, binary `cipher-cards-relay`; `cargo run -p relay -- --public-ip 203.0.113.7`).
- `--public-ip` (repeatable, IPv4 and IPv6) or `--external` (any multiaddr, for example `/dns4/relay.example.com/tcp/4001`): the relay's public addresses, named in every reservation it grants; at least one is required (it refuses to start without). An IPv6 public IP also listens on `::`.
- `--port` (default 4001): listens on every interface on this port over TCP and QUIC (UDP); the firewall or router must let both in.
- `--key` (default `relay.key` in the working directory): the relay's identity (protobuf-encoded Ed25519 keypair), made on first start (mode 0600 on Unix, never replaced) and read on later starts, so its peer id stays the same; players name the relay by it.
- `--log <file>` (M7 PR 9): appends `tracing` events to the file as plain text, filtered by `RUST_LOG` (default `info`): every `RelayEvent` (`info`; refusals at `warn`, events dropped from the full queue included), DHT requests by kind and connections (`debug`), and libp2p's own events. Off unless given; a bad filter or an unopenable file stops the relay at start.
- Limits (defaults `Limits::GAME`): 64 circuits at once, 720 minutes and 4096 MiB per circuit, 128 reservations.
- Prints its peer id and its public addresses with `/p2p/<peer id>` (what players give as relay and bootstrap node: today `net::InternetConfig::new(vec![addr]).with_bootstrap(vec![addr])`, in the TUI with M6 PR 5's `--relay` and `--bootstrap`), then one line per listen address, new reservation, refused reservation, ended reservation and opened, refused or closed circuit. Ctrl-C stops it.

## Public API (library, for the binary and tests)
- `Relay::start(Keypair, Settings).await -> anyhow::Result<Relay>` (on the current tokio runtime): refuses settings with no public address, and fails if no listen address could be bound (it binds as many as it can). `peer_id()`, `addrs()` (public addresses with `/p2p/<id>`), `next_event().await -> Option<RelayEvent>`, `shutdown().await`.
- `Settings { listen, external, limits }`: `new(port, &public_ips)` (TCP and QUIC on `0.0.0.0`, plus `::` for an IPv6 public IP; external addresses for each public IP), `with_external(addrs)`, `with_limits(Limits)`. `addrs_at(ip, port) -> [Multiaddr; 2]` (TCP, then QUIC).
- `Limits { max_reservations, max_circuits, max_circuits_per_peer, max_circuit_duration, max_circuit_bytes }`, `Limits::GAME` (the default): 128 reservations, 64 circuits, 8 per peer (counted for the peer that opens them; a host reached by many players is not limited by it), 12 hours, 4 GiB. libp2p's defaults otherwise: reservations last an hour and are renewed, at most 4 per peer, and per-peer and per-IP rate limits on new reservations and circuits.
- `RelayEvent` (`#[non_exhaustive]`): `Listening`, `Reserved { peer, renewed }`, `ReservationDenied`, `ReservationEnded`, `CircuitOpened { src, dst }`, `CircuitDenied`, `CircuitClosed`. Up to 256 wait for the reader; later ones are dropped, never the relay's work.
- `log_to_file(&Path, rust_log: Option<&str>) -> anyhow::Result<()>` (M7 PR 9): installs the global subscriber writing to the file (appending; `info` when `rust_log` is unset or empty). `net::diagnostics::log_to_file` does the same for the TUI; the relay does not depend on `net`, so it has its own.
- `load_or_create_key(&Path) -> anyhow::Result<(Keypair, bool)>` (whether it was made now). `IDENTIFY_PROTOCOL`, `DEFAULT_PORT`.

## Invariants
- The relay sees no game: relayed streams are Noise-encrypted end to end between the players, and the DHT holds only room code keys (a BLAKE3 hash of the code) with the host's peer id and addresses. It logs only peer ids, addresses and DHT request kinds (never record keys or values), which are public.
- The key file is never printed or replaced; it is created owner-only on Unix.
- No game, session or `net` code: the relay depends on `libp2p` alone, so adding a game never touches it.

## Known issues
- **Open to anyone:** any node can reserve and open circuits within the limits and rate limits; a shared password or token is a future item (architecture §13).
- **No connection cap** beyond the reservation and circuit limits (libp2p's `connection-limits` is not used); the idle timeout (60 s) closes connections that hold nothing.
- **DHT records live in memory:** a restart forgets every room code announcement; hosts announce again when their relayed address comes back (`net` re-announces on address changes).
- **The public address is not checked:** a wrong `--public-ip` gives reservations that name an unreachable address; the relay cannot tell from inside.
- **Tested on loopback only** (this build environment has no internet route); a real VPS is part of the user's manual test (`docs/m6-manual-test.md`, check 3; manual test not yet run, results go in `docs/m6-close-out.md`).

## Dependencies
`libp2p` (the workspace's features: `relay`, `kad`, `identify`, `autonat`, `ping`, `tcp`, `quic`, `noise`, `yamux`, `tokio`, `macros`), `tokio` (`rt-multi-thread`, and `signal` for Ctrl-C: a feature of the existing dependency), `futures`, `clap`, `anyhow`; `tracing` and `tracing-subscriber` (M7 PR 9, `--log`; architecture §12). Dev: `cipher-cards-net`, `cipher-cards-core` and `cipher-cards-protocol` (`test-support`) for the tests with real nodes.

## Tests
`tests/relay.rs` (loopback TCP, real `cipher-cards-net` nodes that do not listen, as if behind NAT):
- a host reserves on the relay (`Reserved`), a joiner finds the room by its code on the relay's DHT, joins through a relay circuit (`CircuitOpened` from the joiner to the host; the joiner's route is `Relayed`) and the hand is dealt;
- a code nobody hosts is `RoomNotFound`;
- a relay without a public address does not start;
- the key file keeps the peer id across restarts and is mode 0600 on Unix; a file that is not a key is refused;
- `Settings::new` listens on every interface (IPv6 too for an IPv6 public IP) and names each public address, plus `--external` ones;
- the game limits outlast public relays'.

`main.rs` (M7 PR 9): logging is off without `--log` and `--log` takes a file; a bad `RUST_LOG` is refused before the file is made; the file gets `info` events with their fields and not `debug` ones.
