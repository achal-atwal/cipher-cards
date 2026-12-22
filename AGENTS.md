# AGENTS.md — rules for LLM coding agents

## Where things live
- `docs/requirements.md` — what to build (FR-/NFR- IDs). Source of truth for behavior.
- `docs/architecture.md` — how to build it (layout, traits, protocols, roadmap).
- `docs/project-context.md` — original brief and confirmed decisions.
- `README.md` — overview, structure, status, roadmap.
- `<crate>/CONTEXT.md` — per-crate purpose, public API, invariants, dependencies, status.

Read the relevant docs and `CONTEXT.md` before changing a crate. If a change conflicts with the docs, stop and ask.

## Conventions
- Rust stable (pinned via `rust-toolchain.toml`), edition 2021, Cargo workspace at the repo root.
- New crates: add to `[workspace] members`, inherit `version`/`edition`/`publish`/`license` from `[workspace.package]`, set `[lints] workspace = true`, and declare shared deps in `[workspace.dependencies]`. Library packages are named `cipher-cards-<dir>` (`core` would clash with Rust's built-in crate).
- Lints live in the root `Cargo.toml` (`[workspace.lints]`); `clippy.toml` allows `unwrap`/`expect`/`panic` in tests only.
- `cargo fmt --all` clean and `cargo clippy --workspace --all-targets -- -D warnings` clean; `cargo test --workspace` passes; `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` clean.
- **Deterministic core:** no floats, no wall-clock, no unseeded randomness in rules; ordered maps (`BTreeMap`); randomness only from the dealer.
- **No I/O in core:** `core`, `protocol`, `dealer`, `games/*` do no networking, filesystem, threads, or async runtime; I/O lives in `net`, `session`, apps.
- Games depend only on `core`; adding a game must not change `core`, `dealer`, or `net`.
- `thiserror` in libraries, `anyhow` only in apps/tools; no `unwrap`/`expect` outside tests.
- Hidden cards never leave the owner in plaintext; never log secrets or private cards.
- Public items get doc comments; tests next to code plus `tools/sim` scenarios.
- No new dependency without stating why; prefer those in architecture §12.

## Workflow (step by step)
1. Pick the next item from the roadmap / user request; confirm scope if unclear.
2. Work in **small modules** — one module or concern per step.
3. After each module: run fmt, clippy, tests, doc.
4. Report: files changed, what was done, issues/open questions, test results.
5. **Wait for user permission** before starting the next module.

**Update `README.md` and the relevant `CONTEXT.md` with every change** (API, invariants, dependencies, status). Update `docs/` when a design decision changes, only with user approval.

## PR conventions
- Branch: `<type>/<short-kebab-name>` (e.g. `feat/core-action-log`).
- Commits: Conventional Commits (`feat(core): …`, `fix(net): …`, `docs: …`, `test: …`).
- One logical change per PR; title in Conventional Commit form.
- Description: summary, linked FR/NFR IDs and milestone, test evidence, docs/CONTEXT updates, known issues.
- CI must be green (fmt, clippy, build, tests and `cargo doc` with `-D warnings` on Ubuntu, Windows, macOS — `.github/workflows/ci.yml`) before review.
