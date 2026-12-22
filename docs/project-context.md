# CipherCards — context

## Requirements
- Multiplayer-only card games with friends; no offline, pass-and-play, or bots for now
- Games: Seep/Sweep, Bluff, Bhabhi, Poker, Teen Patti (extensible plugin model)
- Virtual coins only, no real money
- Anonymous rooms; host creates a room, others join with a room ID/key
- Room size dynamic per game (assume 1–10 for now)
- Initial UI: TUI (not command based) with sounds, on Windows, macOS and Linux
- Later: web, maybe mobile (low-end graphics); voice chat that needs no server (roadmap since: the web UI is M8, mobile later, serverless voice chat a future item; architecture §13)
- Shared core logic across platforms; new games and platforms easy to add
- Host must not be trusted (fair dealing required)
- Testing: multiple instances on the same device, different ports

- Coins are temporary: exist only in coin-based games, reset when the game ends; host sets starting coins
- Neutral dealer server may be added later; must be low overhead

## Decisions
- Rust core, games, networking (libp2p) and crypto; Ratatui TUI; TypeScript web UI (React + PixiJS) over a WASM core later. **Reopened by the user after M4:** the web/mobile stack is open until M8 starts (`docs/web-mobile-options.md`)
- Pluggable dealer module; v1 trustless only (mental poker plus replicated, signed rule checks), on LAN as well
- v1 connection modes: LAN (mDNS discovery plus manual IP:port, covers same-device testing) and internet P2P (room code, hole-punching, relay fallback); online server later

- Dealing behind one `Dealer` interface: trustless dealer in v1, server dealer added later as a second implementation

- Player drop: pause for rejoin with host-set timeout, then abort hand and restore coins; no key backups
- Timed-out player is out for good for that game
- Rules: standard, most common rules (Texas Hold'em with standard blinds; common Seep, Bluff, Bhabhi, Teen Patti); house-rule options (Seep target/bidding, Bluff decks, Teen Patti limits, blinds, etc.) are host-adjustable room settings
- 1-player room = lobby/waiting state only
- Host leaves: another player takes over as host (handover defined in architecture.md)
- Late joiners may spectate and take an empty seat at the next hand
- Internet rendezvous and relay: public libp2p servers for now
- No text chat in v1; sound on by default
- Room codes: short code for internet; mDNS on LAN plus a long invite code as copy-paste fallback
- Cheating/fouls: UI allows only legal moves; game-defined penalties only where rules define them; detected cheating (illegal move, bad signature or proof) is rejected by every peer, cheater kicked, hand aborted, coins restored (amended at the M7 close-out: only the signer of an illegal move or bad proof is kicked; a bad signature is just rejected, since it proves no sender — requirements FR-21)

## Status
- Decisions confirmed by user (2026-10-20); requirements.md and architecture.md written and updated with answers
- Roadmap reshaped by the user after M4: M5 Bhabhi and 3-2-5 (Seep done); Poker, Teen Patti and their coins/pots future; M6 internet, M7 hardening, M8 WASM core and web UI; mobile later; serverless voice chat and a full move-history panel future
