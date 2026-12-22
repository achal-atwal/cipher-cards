# crates/dealer-server

**Status:** future option, not scheduled (architecture §13 "Future (server)": the server dealer only, about 2 PRs; nothing is built)

## Purpose
Client-side `Dealer` that talks to the neutral dealer binary (`apps/dealer-server`). Selected per room at creation.

## Planned public API
- `ServerDealer` implementing `Dealer`; connection config

## Invariants
- No game or core changes needed to use it.
- Server only deals; rules are still validated by every peer.

## Dependencies
`dealer`, `protocol`, `core`, `tokio`, `thiserror`.
