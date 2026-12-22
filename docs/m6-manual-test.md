# M6 manual test — internet play on real networks

The automated tests run on loopback with an in-process relay and DHT (this build environment has no internet route), so real NATs, the public DHT, public relays, UPnP and hole punching need a test by hand (`docs/m6-plan.md`, decision 7). Write the result of each check (pass, fail, and what the screen said) into the results table of `docs/m6-close-out.md` (manual test not yet run). M6 was declared done before this test; it is a follow-up.

## Setup

- **Machines:** A and B on **different networks**, B preferably on **mobile data** (a phone hotspot or USB tethering puts B behind carrier NAT). A third machine C on A's network for the LAN checks. Optional: a VPS (or a home machine with a forwarded port) for `apps/relay`.
- **Build** on each: `cargo build --release -p tui` (add `--features sound,clipboard` if wanted); run `target/release/cipher-cards --profile <name>`. For the relay: `cargo build --release -p relay`.
- **Terminal:** about 100×30 or larger, so the lobby's invite panel shows the room code and the routes.
- Note each machine's network (home Wi-Fi with UPnP on or off, office, mobile data) and OS.

## 1. LAN stays LAN

1. On A: `cipher-cards --profile alice`, Create, leave "Play over" on **This network only**, create a Bluff room. The lobby shows "Room code  XXXXX-XXXXX" and "On this network: friends here join with it".
2. On C (same network): Join, type the room code (try lower case without the dash). It joins within a few seconds ("Looking for room ... on this network...").
3. Check that A's lobby shows no "direct"/"via relay" tags and C's node makes no internet traffic (optional: watch with `tcpdump`/Wireshark for DHT or relay connections).
4. On C: Join with the `CC1-` invite instead (`i` copies it on A). It joins too.

## 2. Internet room on the public servers

1. On A: `cipher-cards --profile alice`, Create, set "Play over" to **This network and the internet** (or start with `--internet`). The reach line goes from "Online: finding a relay..." to "Online: friends anywhere join with it (through a relay)", or stays without "through a relay" when A is directly reachable (UPnP or a public IP). Note how long it took.
2. Copy the room code with `c` and send it to B.
3. On B (mobile data): Join, paste the room code. Expect "Looking for room ... on this network..." for 5 s, then "... looking on the internet...", then the lobby. Note how long the online lookup took.
4. Check the seat tags in both lobbies: "direct" (hole punched or UPnP) or "via relay".
5. Start a Bluff game and play several rounds. Through a public relay a connection that stays "via relay" is cut within a few minutes (about 2 minutes and 128 KiB per circuit), so note whether hole punching upgraded it to "direct" and whether the shuffle completed.

## 3. Your own relay (`apps/relay`)

1. On the VPS: `cipher-cards-relay --public-ip <its public IP>` (open TCP and UDP 4001). Note the printed address ending in `/p2p/<peer id>`.
2. On A and B: start with `--relay <addr> --bootstrap <addr>` (the same address for both), so room codes are found on the relay's DHT and not the public one.
3. Repeat check 2. The reach line should say "through a relay" quickly; the joiner's online lookup should take a second or two.
4. Play a whole Bluff game with the connection "via relay" (force it if punching succeeds: put B on mobile data and A behind a router with UPnP off and `--no-upnp`). The game must finish; note the shuffle time.
5. Stop the relay mid-lobby and start it again: the host re-reserves and re-announces (a new joiner finds the code again after a minute or so).

## 4. UPnP

1. On A, behind a home router with UPnP on: create an internet room without `--relay`. Check whether B's seat shows "direct" with no hole punch needed (A's router forwarded the port).
2. Repeat with `--no-upnp` on A: the connection should be relayed first, then direct only if hole punching works.

## 5. Hole punching and relay fallback

1. With A and B both behind NAT (home router with UPnP off, and mobile data), create on A with `--relay <your relay>`; B joins by room code. Watch B's tag: "via relay" first, then "direct" if DCUtR succeeds. Note which network pairs punch and which do not (carrier NAT often does not).
2. When it stays "via relay", play to the end through your relay (check 3.4).
3. Without your relay (public servers only) on a pair that cannot punch: the game should fail with a clear status rather than hang; note the exact message.

## 6. Errors

1. Join with a mistyped code (`ABCDE-1234`, a letter missing): "Not a room code: ..." with the room code and invite format hint, before anything is sent.
2. Join with a well-formed code no room has: after the LAN and online lookups, "No room ... on this network or on the internet: check the code, or ask the host for the invite code".
3. With no internet at all (Wi-Fi off, a LAN still up or loopback only), create an internet room and join by code: note what the reach line and the status say (the bootstrap failure should be named).
4. Join a room code after its host left: the lookup finds no live host (stale DHT records are skipped).

## 7. Failover across the internet

1. Three players: A hosts an internet room, B (mobile data) and C (another network) join by code. Start a game.
2. Quit A (Ctrl+C) mid-hand. B or C takes over as host after about 8 ticks; the hand aborts or continues as on the LAN. Note whether the successor was reachable (relayed reservations on every voter, decision 6).
3. A new player joins by the same room code after the failover: the new host has announced it.

## Results

| Check | Networks (A / B / C) | Result | Notes (times, messages) |
|---|---|---|---|
| 1 LAN | | | |
| 2 Public servers | | | |
| 3 Own relay | | | |
| 4 UPnP | | | |
| 5 Hole punching / fallback | | | |
| 6 Errors | | | |
| 7 Failover | | | |
