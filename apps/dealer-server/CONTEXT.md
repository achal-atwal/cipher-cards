# apps/dealer-server

**Status:** future option, not scheduled (architecture §13 "Future (server)": the server dealer only, about 2 PRs; nothing is built)

## Purpose
Neutral, low-overhead dealer binary used by `crates/dealer-server`.

## Planned public API (CLI)
- `dealer-server [--listen <addr>]`

## Invariants
- Lightweight; stateless beyond active hands (NFR-6).
- Deals only; never validates or decides game outcomes.

## Dependencies
`protocol`, `dealer`, `tokio`, `clap`, `tracing`, `anyhow`.
