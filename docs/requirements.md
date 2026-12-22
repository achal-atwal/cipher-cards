# Requirements — CipherCards

Source: `docs/project-context.md` (decisions confirmed 2026-10-20). All games use standard, most common rules; house-rule variations are host-adjustable room settings.

## 1. Scope

Milestones (architecture §13): M1–M7 done (core, mental-poker dealing, LAN, terminal UI, games, internet, hardening; plans in `docs/m6-plan.md` and `docs/m7-plan.md`, close-out reviews in `docs/m2-close-out.md` to `docs/m7-close-out.md`; M6's real-network manual test not yet run, now in M9); M8 WASM core and web UI; M9 release (packaging for Windows, macOS and Linux). "Future" items are not scheduled.

| Area | Roadmap (M1–M9) | Future |
|---|---|---|
| Games | Seep/Sweep, Bluff, Bhabhi and 3-2-5 (Teen-Do-Paanch, the Indian trick-taking game for 3 players; done, M5) | Poker (Texas Hold'em) and Teen Patti, with the coin and pot support they need (§2 Coins); more games via plugins |
| UI | Ratatui TUI with sound on Windows, macOS, Linux (done, M4); web UI over the WASM core (M8; stack open until M8 starts: `docs/web-mobile-options.md`) | Mobile (low-end graphics); a full move-history panel (FR-13) |
| Dealing | Trustless (mental poker + replicated, signed rule checks), on LAN (done) and the internet (done, M6; real-network manual test not yet run) | Neutral low-overhead dealer server (second `Dealer` impl) |
| Connectivity | LAN (mDNS + manual IP:port; done, M3); internet P2P (room code, hole-punching, relay fallback via public libp2p servers; done, M6; real-network manual test not yet run) | Online server mode; Wi-Fi hotspot play on mobile (the host's phone makes the network, others join it; LAN discovery or the invite code; `docs/web-mobile-options.md`); for the self-hostable relay (M6 `apps/relay`): a Docker image, a shared password or token so only your friends can use it, and a one-click deploy guide for a free cloud tier |
| Social | Spectating (done) | Serverless voice chat |
| Out of scope | Offline play, pass-and-play, bots, real money, accounts, text chat | — |

## 2. Functional requirements

### Rooms and players
- **FR-1** Host creates an anonymous room; the app shows a room code.
- **FR-2** Players join by room code (one code for every room: found on the LAN by mDNS and over the internet on the DHT; built in M6 PR 3 in `net`), LAN discovery, manual `IP:port`, or a short copy-paste invite code (fallback; about 35 characters for a host on one IPv4 address, naming the room by a prefix of its id and the host's address, with a checksum).
- **FR-3** Players pick a display name per session; no accounts or persistent identity.
- **FR-4** Room size is set per game within that game's limits (global cap 10). A room with 1 player is a lobby/waiting state only.
- **FR-5** Host selects the game and room settings: starting coins, rejoin timeout, and house-rule options (see §4).
- **FR-6** Host starts the game once the player count is within the game's limits. Before the start, the host can swap two seated players' seats (seat order is the order of play and, in partnership games, the teams); the swap is a signed, logged room input like any other.
- **FR-7** Late joiners may spectate (public state only) and take an empty seat at the start of the next hand.
- **FR-8** If the host leaves, another player takes over as host automatically; the game continues.

### Gameplay
- **FR-9** Each game is a plugin implementing a common game interface; adding a game needs no core changes.
- **FR-10** The UI offers only legal moves.
- **FR-11** Every player's client validates every action against the game rules; invalid actions are rejected by all honest peers.
- **FR-12** Each player sees only their own hidden cards plus public state.
- **FR-13** Turn indicators and an action log are shown. The log shows the recent moves (each table's current round, last move or last capture); a full move-history panel is a future item.

### Coins
- **FR-14** Virtual coins exist only in coin-based games (Poker, Teen Patti; both future, so FR-14–FR-16 wait for them, with the pots they need).
- **FR-15** Host sets starting coins; all players start equal.
- **FR-16** Coins reset when the game ends; nothing persists between games.

### Fair dealing and cheating
- **FR-17** The host cannot see, choose, or alter any card it is not entitled to see.
- **FR-18** Shuffle and deal are done jointly by all seated players (mental poker); no single peer controls the deck.
- **FR-19** All actions are signed. Seated players verify every action as it is logged. A peer that joins or resyncs after the log was trimmed (M7) verifies every action from the last trimmed-to checkpoint on, and trusts that checkpoint's signatures (every seated, connected player at that hand end) for the history before it.
- **FR-20** Dealing goes through a single `Dealer` interface so a server dealer can be added later without game changes.
- **FR-21** Penalties apply only where game rules define them (e.g. Bluff challenge). Detected cheating (illegal move, bad signature or proof) is rejected by every peer. A signed illegal move or bad proof gets its signer kicked and the hand aborted, returning the room to its state at hand start (coins restored to pre-hand values in games with coins). A bad signature is only rejected: it proves nothing about who sent it, so there is no evidence to kick on (amended at the M7 close-out, `docs/m7-close-out.md` finding 3).

### Disconnects
- **FR-22** If a player drops, the game pauses and waits for rejoin up to the host-set timeout.
- **FR-23** A rejoining player resumes with the same seat and hand.
- **FR-24** On timeout, the hand is aborted (back to the hand-start state; coins restored to pre-hand values in games with coins), and the player is out for good for that game. No key backups.

### UI and sound
- **FR-25** TUI is interactive (keyboard navigation, menus, card rendering), not command-line driven. It shows each game's rules sources (title and link, from the game's metadata) when creating a room and in a rules panel during the game; links are clickable where the terminal supports it, and the URL is always shown as text. Cards are drawn as cards (rank and suit in the corners, red suits coloured), with the players around the table in seat order; narrow, colourless and ASCII-only terminals get a fallback.
- **FR-26** Sound effects for key events (deal, play, turn, win); on by default, mute toggle.

## 3. Non-functional requirements

- **NFR-1 Portability:** single shared Rust core across TUI, web (WASM, M8) and future mobile.
- **NFR-2 Extensibility:** new game = new crate implementing the game trait; new platform = new frontend over the same core.
- **NFR-3 Trustlessness:** no peer, including the host, is trusted; cheating is detected and rejected.
- **NFR-4 Privacy:** hidden cards never leave the owner's device in plaintext before a legitimate reveal.
- **NFR-5 Latency:** shuffle + deal for 10 players finishes within a few seconds on typical laptops (target to be measured).
  - *Current record (M7 PR 6, not part of the requirement):* 10 seats, two decks (104 cards), 80 rounds, 4 threads: 1.60 s with `deal_bench`'s replay model, against M7's target of 3.0 s +20% (architecture §6 Performance).
- **NFR-6 Low infra:** v1 uses only public libp2p servers for rendezvous/relay; no project-run servers. Future dealer server must be lightweight.
- **NFR-7 Testability:** multiple instances run on one device on different ports.
- **NFR-8 Determinism:** game state transitions are deterministic so all peers compute identical state hashes.
- **NFR-9 Low-end graphics:** frontends must not require GPU-heavy rendering.

## 4. Games

All games need at least 2 players. Seep, Bluff, Bhabhi and 3-2-5 are built; Poker and Teen Patti are future.

| Game | Players | Deck | Coins | Hidden info | Host-adjustable settings |
|---|---|---|---|---|---|
| Seep/Sweep | 2 or 4 (4 = two teams) | 52 | No | Hands | Target score (bidding is always on: approved after PR #29, see `docs/games/seep.md`) |
| Bluff | 2–10 | 52, or 104 (host setting) | No | Hands, face-down plays | Deck count |
| Bhabhi | 3–10 | 52 | No | Hands | What the last card that wins a clean trick does (draw from the waste pile, draw from the next player, or get away); whether the leader may take the next player's hand |
| 3-2-5 (Teen-Do-Paanch) | 3 | 30 (A–8 of each suit plus 7♥ and 7♠) | No | Hands | Deals in a match (6, 3 or 9); what falling short of a quota costs (cards pulled next deal, or nothing) |
| Poker (Texas Hold'em) | 2–10 | 52 | Yes | Hole cards, undealt board | Blinds |
| Teen Patti | 2–10 (common 3–6) | 52 | Yes | Hands (blind/seen) | Boot, pot/chaal limits |

### Rule notes (standard rules)
- **Seep/Sweep:** players capture floor cards by matching value or sum; build and break houses (values 9–13); bid on the first hand; points from spades, aces, 10♦; sweeping the floor scores a bonus. Game ends at the target point lead.
- **Bluff:** players play cards face down claiming a rank; the next player may challenge; a challenge reveals the challenged cards and the loser takes the pile. First to empty their hand wins.
- **Bhabhi:** follow suit; a player who cannot follow plays any card ("thulla") and the highest card of the led suit picks up the trick. Players who empty their hands leave; the last one holding cards is the Bhabhi (loser). Holder of A♠ starts.
- **3-2-5 (Teen-Do-Paanch):** quotas of 5, 3 and 2 tricks by seat (the seat after the dealer has 5 and the dealer 2), moving one seat each deal. Five cards each, the 5-seat names trump, then three and two more each. Follow suit if able, otherwise any card; highest trump, else highest card of the led suit, wins; the winner leads. One point per trick over a match of a multiple of three deals. Tricks over quota earn an advantage over players under quota in the next deal: a blind card pull from them, with a card given back (`docs/games/three-two-five.md`).
- **Poker (Texas Hold'em):** 2 hole cards each, 5 community cards (flop/turn/river), small/big blinds, betting rounds (check/call/raise/fold/all-in), side pots, showdown. Game ends when one player holds all coins or the host ends it.
- **Teen Patti:** boot into pot, 3 cards each; bet blind or seen (seen pays double); show and side-show; ranks trail > pure sequence > sequence > color > pair > high card.

## 5. Room lifecycle

```mermaid
stateDiagram-v2
    [*] --> Lobby: host creates room (code shown)
    Lobby --> Lobby: join / leave / spectate
    Lobby --> Dealing: host starts (count within limits)
    Dealing --> Playing: shuffle + deal complete
    Playing --> Dealing: next hand (spectators may take empty seats)
    Playing --> Paused: player drops
    Dealing --> Paused: player drops
    Paused --> Playing: rejoin before timeout
    Paused --> Dealing: rejoin while dealing
    Paused --> HandAborted: timeout, kick or leave (player out for game)
    Playing --> HandAborted: cheating detected (kick) or player leaves
    Dealing --> HandAborted: kick or leave
    HandAborted --> Dealing: next hand (enough players remain)
    HandAborted --> Ended: too few players
    Playing --> Ended: game over, next hand cannot start, or host ends
    Dealing --> Ended: host ends
    Paused --> Ended: host ends
    HandAborted --> Ended: host ends
    Ended --> [*]: coins discarded
```

- **Create:** host picks game and room settings; gets room code (and LAN address / invite code).
- **Join:** by code, LAN discovery, manual `IP:port`, or invite code; mid-game joiners spectate until the next hand.
- **Start:** host starts; all peers sign seat order and settings.
- **Seats:** in the lobby a leaver frees their seat and the next joiner takes the lowest free one, so seats can be sparse. The seat order is fixed at start; seats of removed players are not reused in that game.
- **Late joiners:** take a pending seat during a game and are seated, with the starting coins, at the next hand boundary.
- **Drop/rejoin/timeout:** pause; rejoiner reclaims its seat and replays history; on timeout the hand is aborted (pre-hand state, coins included in games with coins) and the player removed for the game.
- **Removal:** a kick (any in-game phase, including dealing or pause) or leaving mid-game removes the player like a timeout, without waiting for one. Coins are snapshotted at every hand start; an abort restores the snapshot and drops the removed seat's balance. Coin-less games keep zero balances.
- **After an abort:** the room rests in HandAborted until the next hand is started, unless the removal leaves fewer than the game's minimum players (pending seats count), which ends the game at once.
- **Host leaves:** host role passes to the next connected seat in seat order; play continues. If no other seat is connected the old host keeps the role until removed; a former host rejoins as a normal player. An empty lobby has no host; the next joiner becomes host (see architecture §7).
- **End:** the host may end the game from any in-game phase; a next hand the rules refuse to start (e.g. a seat cannot cover the stake) also ends it. Results shown; coins and room state discarded.

## 6. Open questions

None at requirements level (technical open items are in `architecture.md` §14).
