# crates/wasm

**Status:** planned (M8: the WASM core, with the web UI in `apps/web`)

## Purpose
`wasm-bindgen` bindings exposing the `session` API to the web UI, with generated TypeScript types (if the UI is TypeScript; the stack is open until M8 starts, `docs/web-mobile-options.md`).

## Planned public API
- JS-facing `Session` wrapper, event callbacks, `tsify` types

## Invariants
- No game logic; thin adapter over `session`.
- Browser libp2p via WebRTC/WebTransport (no raw TCP/QUIC or mDNS in browsers, so signalling or relays from M6).
- Hidden cards and keys stay in memory; nothing secret in browser storage.

## Dependencies
`session`, `wasm-bindgen`, `tsify`, `serde`.
