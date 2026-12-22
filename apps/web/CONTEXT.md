# apps/web

**Status:** planned (M8: the web UI over the WASM core in `crates/wasm`)

## Purpose
Web UI over `crates/wasm`. The brief's choice was TypeScript (React + PixiJS); the stack is open until M8 starts (`docs/web-mobile-options.md`).

## Planned public API
- Browser app over the WASM `Session` (with `tsify`-generated types if the UI is TypeScript)

## Invariants
- No game logic in TypeScript; all rules run in the WASM core.
- Low-end graphics (NFR-9).

## Dependencies
`crates/wasm`; the UI stack's own dependencies once chosen.
