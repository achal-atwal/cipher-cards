# Architecture — CipherCards

Companion to `docs/requirements.md`. Rust core, libp2p networking, Ratatui TUI in v1; WASM + TypeScript web UI later.

## 1. Principles
- Core is pure, deterministic, I/O-free; frontends and transports are adapters.
- No trusted peer: every peer replays and verifies every signed action.
- Games and dealers are traits; adding one never touches the core.

## 2. Workspace layout

```
cipher-cards/               Cargo workspace
├─ crates/
│  ├─ core/                 cards, deck, seats, coins, GameRules trait, room state machine, action log
│  ├─ protocol/             wire messages, versioning, serialization, signing envelopes
│  ├─ dealer/               Dealer trait + shared types
│  ├─ dealer-mental/        trustless mental-poker dealer (v1)
│  ├─ dealer-server/        client side of neutral dealer server (future, not scheduled)
│  ├─ net/                  libp2p swarm: mDNS, manual dial, room codes, DCUtR, relay
│  ├─ session/              glues core + dealer + net; drives a room; sans-I/O driver (M3 step 1), async wrapper with net
│  ├─ games/
│  │  ├─ seep/  bluff/  bhabhi/  three-two-five/  poker/  teen-patti/
│  ├─ registry/             compile-time list of game plugins
│  └─ wasm/                 wasm-bindgen bindings for web UI (M8)
├─ apps/
│  ├─ relay/                self-hostable relay and DHT server for internet play (M6)
│  ├─ tui/                  Ratatui + crossterm app, sound
│  ├─ dealer-server/        neutral dealer binary (future, not scheduled)
│  └─ web/                  web UI over crates/wasm (M8; stack open)
└─ tools/
   └─ sim/                  headless N-peer simulator for tests
```

**Package naming:** library packages are named `cipher-cards-<dir>` (`crates/core` → `cipher-cards-core`, imported as `cipher_cards_core`; `crates/protocol` → `cipher-cards-protocol`) because a crate named `core` clashes with Rust's built-in `core`. Folder names stay as above. Apps and tools keep short names; `tools/sim` (package `sim`) is a library used by tests.

## 3. Component view

```mermaid
flowchart TB
    subgraph Frontends
        TUI[apps/tui<br/>Ratatui + sound]
        WEB[apps/web<br/>web UI — M8]
    end
    WASM[crates/wasm — M8]
    SESSION[session<br/>room driver]
    CORE[core<br/>state machine + log]
    GAMES[games/*<br/>GameRules impls]
    DEALER[dealer trait]
    MENTAL[dealer-mental]
    SRV[dealer-server — later]
    PROTO[protocol]
    NET[net<br/>libp2p]

    TUI --> SESSION
    WEB --> WASM --> SESSION
    SESSION --> CORE
    CORE --> GAMES
    SESSION --> DEALER
    DEALER --> MENTAL
    DEALER --> SRV
    SESSION --> PROTO
    SESSION --> NET
    NET --> PROTO
```

## 4. Key traits (sketch)

```rust
// core
pub trait GameRules: Send + Sync + 'static {
    type State: Clone + Send + Serialize + DeserializeOwned + 'static;   // public state only
    type Action: Clone + Send + Serialize + DeserializeOwned + 'static;
    type View: Serialize;                                                // per-seat projection for UI
    type Options: Clone + Send + Serialize + DeserializeOwned + 'static;  // host-set options

    fn meta(&self) -> GameMeta;                 // id, name, min/max players, uses_coins, default deck, rule sources
    fn new_hand(&self, opts: &Self::Options, seats: &SeatSet, coins: &CoinBalances)
        -> Result<Self::State, RuleError>;     // first hand; rejects unsupported option/seat combinations
    fn next_hand(&self, opts: &Self::Options, prev: &Self::State, seats: &SeatSet, coins: &CoinBalances)
        -> Result<Self::State, RuleError> { self.new_hand(opts, seats, coins) } // later hands: carry from prev
    fn deck(&self, s: &Self::State) -> DeckSpec { self.meta().deck() } // options may pick another
    // DeckSpec: Standard { copies } or Stripped { cards: CardSet } (some cards of one pack, in
    // canonical order; added in M5 for 3-2-5's 30 cards, approved after PR #47)
    fn deal_plan(&self, s: &Self::State) -> Vec<DealStep>;          // slot -> seat or public
    fn legal_actions(&self, s: &Self::State, seat: Seat, own: &PrivateHand) -> Vec<Self::Action>;
    fn apply(&self, s: &mut Self::State, seat: Seat, a: &Self::Action)
        -> Result<Vec<Effect>, RuleError>;     // Effects: Deal, Reveal, MoveCoins, HandOver, Pick, Transfer
    fn on_reveal(&self, s: &mut Self::State, cards: &Revealed)     // cards that just became public
        -> Result<Vec<Effect>, RuleError>;
    fn view(&self, s: &Self::State, seat: Seat, own: &PrivateHand) -> Self::View;
    fn public_view(&self, s: &Self::State) -> Option<Self::View> { None } // spectators: no hand, public only
}

// object-safe wrappers used by the registry/session; options, actions, views, state as postcard bytes
pub trait GamePlugin: Send + Sync {
    fn meta(&self) -> GameMeta;
    fn create(&self, opts: &[u8]) -> Result<Box<dyn GameInstance>, RuleError>;
}
pub trait GameInstance: Send {        // one game (fixed options) + current hand; failed steps change nothing
    fn new_hand(&mut self, seats: &SeatSet, coins: &CoinBalances) -> Result<(), RuleError>; // next_hand if a hand ran
    fn apply(&mut self, seat: Seat, action: &[u8]) -> Result<Vec<Effect>, RuleError>;
    fn on_reveal(&mut self, cards: &Revealed) -> Result<Vec<Effect>, RuleError>;
    // + meta, deck, deal_plan, legal_actions, view, public_view, state, restore_state
}
// RulesPlugin<G: GameRules> adapts any GameRules into a GamePlugin.
// State across hands (approved after PR #29, built in M5 step 2): a game keeps what outlives a
// hand (Seep's running match and dealer rotation, Poker's button) inside its own State, and
// next_hand receives the previous hand's state, finished or aborted, to carry it on. It is part
// of the hashed, checkpointed hand state, so the room and protocol need no change.

// dealer — synchronous and message-driven; any async wrapper lives in `session`
pub trait Dealer: Send {
    fn handle(&mut self, input: DealerInput) -> Result<Vec<DealerOutput>, DealError>; // atomic
    fn verify(&self, from: Seat, msg: &DealerMsg) -> Result<(), DealError>; // peer message / proof check
    fn check_done(&self, hand: u32, task: &DealerTask, cards: &Revealed)   // a DealerDone report vs the log;
        -> Result<(), DealError> { Ok(()) }                                  // default accepts
}
pub enum DealerInput {
    Shuffle(HandSetup),                       // new hand: hand number, deck, seats, shuffle rounds
    Task(DealerTask),                         // room's front task: Deal steps / Reveal slots / Pick / Transfer
    Message { from: Seat, msg: DealerMsg },   // from another peer's dealer (mental poker)
}
pub enum DealerOutput {
    Send(DealerMsg),                          // to the other peers' dealers
    Private { seat: Seat, slot: SlotId, card: Card }, // only to `seat`'s own hand
    Done(Revealed),                           // task's public cards -> RoomInput::DealerDone
    Released { seat: Seat, slot: SlotId },    // `seat` handed the card on: drop it from its hand
}
// A task decomposes into DealOps: DealPrivate (deal to a seat), RevealPublic (face-up deal),
// OpenOwned (owner's face-down card: Bluff challenge, showdown), Candidate (a public slot a
// Pick chooses among; approved in M5 for Bhabhi's waste-pile draw), Transfer (a face-down card
// moved from one seat's hand to another's; approved core and dealer change, §6 step 8). InsecureTestDealer (seeded
// ChaCha, feature `insecure-test-dealer`) is the M1 implementation; MentalDealer (dealer-mental, M2)
// implements the same trait. Each Send travels as a signed, logged RoomInput::Dealer { hand, body };
// peers run Dealer::verify before accepting one, and Dealer::check_done before a DealerDone (§5).

// net
pub trait Transport: Send {
    async fn send(&mut self, to: Target, msg: SignedEnvelope) -> Result<(), NetError>;
    async fn recv(&mut self) -> Option<NetEvent>; // Msg, PeerJoined, PeerDropped
}
```

## 5. Replicated signed state machine
- Each peer has a per-session Ed25519 key (= libp2p `PeerId`); no long-term identity.
- **Envelope:** `{ version, room_id, seq, prev_hash, seat, payload, sig }`; the signature covers every other field. `prev_hash` chains the log; the hash of the log head is the state commitment. Each log entry stores the whole signed envelope, so the history stays verifiable.
- **Room id:** BLAKE3 of the room genesis (initial settings, creator key, creator display name, creator nonce); a replaying peer needs only the genesis and the log.
- **Display names (FR-3; M4 step 1):** a `core::DisplayName` is 1–20 characters after trimming (runs of spaces collapsed): ASCII letters and digits, single spaces and `. , ' - _ ! ? &`; no emoji, control characters or parentheses. ASCII only keeps the check identical on every build (no Unicode tables that could differ between peers' versions), rules out look-alike letters from other scripts, and keeps one character one terminal cell. Decoding accepts only the normal form. The creator's name is in the genesis; every other player's is in its signed `RoomInput::Join`. There is no rename input, so a name is fixed for as long as the player keeps the seat (in the lobby, leaving and joining again picks a new one). The room stores each seat's **shown** name (`SeatName`): when a joiner's name equals (ignoring ASCII case) one another named seat holds, it gets the lowest number not taken for that name and is shown as "Achal (2)". The number is decided at join from the log and stored in the room state (hashed and checkpointed), so it never changes under a player and every peer agrees on it; names of removed seats are kept for the rest of the game, names of freed seats (lobby leave, cancelled pending seat) are dropped.
- **Ordering:** host acts as sequencer only (assigns `seq`, rebroadcasts). It cannot forge, since payloads are signed by the actor, and every peer checks turn order, so reordering is detectable.
- **Validation:** every peer runs `GameRules::apply` on each action and `GameRules::on_reveal` on each dealer reveal (public deal step or `Effect::Reveal`); both are replayed in log order. The UI only builds actions from `legal_actions`, and since M7 PR 5 a session dry-runs every action against its replica before signing it (`Session::sign`, `Room::check_act`), so honest clients never sign an illegal move: one that the log overtakes goes stale instead.
- **Cheating:** an illegal action, bad signature, or bad proof is rejected by every peer. A bad signature is only rejected: it proves nothing about who sent it, so there is no evidence to co-sign (FR-21 as amended at the M7 close-out). For a signed illegal action or bad proof, peers co-sign `Kick{seat, evidence}` and the hand is aborted: the room returns to its state at the last checkpoint (and, in games with coins, the balances too). Game-defined penalties (e.g. Bluff challenge) are ordinary rule outcomes. Built in M3 step 2 as `RoomInput::Kick(KickMotion { seat, hand, reason, sigs })`: the reason is `BadDealerMessage(envelope)` (the target's own signed dealer message that the dealers reject; each peer's session keeps one when its check rejects it, and every peer's dealer re-checks it before accepting the kick) or `Stall` (below). A kick needs signatures from a majority of the **voters** — seated, connected seats other than the target. Since M3 step 3 the same rule covers every co-signed motion (`CoSigned<B>`: `Kick`, `Timeout`, `HostHandover`) and checkpoints: a voter's signature counts; a **removed** seat's (kicked, timed out or departed) is ignored — neither counted nor failing the record — and anyone else's (a spectator, a pending seat, the target) is refused. A removed seat is out for good: the protocol rejects every later envelope it signs (`RoomError::Removed`), its rejoin included, and its peer is disconnected (§8 `net` duty). Since M7 PR 5 a kick may also give `IllegalAction(envelope)`: the target's signed `Act` that is valid at its own log position (signer, `seq`, `prev_hash`) and that the rules reject there. Every voter and every peer replays its log up to that position to check it (`Replica::check_illegal_action`); a resend, a stale input (`Stale`, a race) or a removed seat's input is never evidence. The host proposes the kick of a peer whose move its session rejected. A peer whose host sequences an envelope its session rejects fails over to the next host candidate; if it kept the envelope as evidence, the new host kicks its signer (the old host, if it signed it) before the handover.
- **Dealer stalls (M3 step 2):** a seat that withholds its key share, shuffle, shares or hand-overs is timed by every session (`Session::dealer_wait(now)`, the caller's clock; `HandVerifier::waiting_on` names who is due). Once the wait reaches the room's `stall_timeout` (a lobby-only host setting, 30..=180 s, default 60 s, separate from `rejoin_timeout_secs` since M3 step 3; paused time excluded), a `Kick` with reason `Stall` may be proposed; each co-signer checks the stall against its own clock before signing.
- **Dealer messages:** each dealer-to-dealers message (key shares, shuffles, decryption shares) is a signed `RoomInput::Dealer { hand, body }` ordered by the sequencer and stored in the log, so replay, rejoin and checkpoints cover the dealer transcript. The protocol accepts it only from a seated, connected seat for the current hand; the room state does not change. Each session's dealer verifies the body (proofs) inside the same atomic receive, so a bad message is rejected by every honest peer and is cheating evidence against its signer. A replaying peer or spectator checks the transcript publicly (e.g. the joint key from the logged shares).
- **Dealer reports:** `Replica::receive_checked` takes a `DealerCheck` hook (`message` for dealer messages, `report` for `DealerDone`). The protocol decides *when* a report is checked: only one the room would otherwise accept (a seated, connected reporter; dealing or playing; the front task; exactly its public slots, or for a pick one of its candidates: `DealerTask::fits`), so the room's own error wins otherwise. The session's dealer decides *what* is valid (`Dealer::check_done`: the mental dealer requires every needed share to be logged and the cards to be what they open to). Every app gets the check through the protocol; `NoDealerCheck` accepts everything (the insecure test dealer, replay).
- **Session (M3 step 1):** `crates/session` implements this per peer, transport-agnostic and synchronous: `Session` owns the key, replica, dealer and private hand, runs every envelope through `receive_checked` with its dealer as the hook, feeds the dealer its own logged messages and the front task, and draws the mental dealer's seed from the OS CSPRNG (`DealerSeed::from_os`, never logged). For a hand its dealer is not in (a pending seat, or a removed seat still following the room) it checks dealer messages and reports with a public `HandVerifier` rebuilt from the log. Since step 2 it also times dealer stalls and proposes and co-signs kicks; since step 3 also timeouts and host handovers (it signs a checkpoint or motion only as a voter). Networking, sequencing and timers wrap it later with `net`.
- **Checkpoints:** at hand end all voters (seated, connected seats) sign `(room_id, seq, state_hash, head hash at seq, seats_hash)` (`seats_hash`, since M7 PR 8: the hash of the replica's seat keys and removal records); this becomes the restore point for the next hand: the game and room state at hand end, which an aborted hand returns to. Not every game uses coins; in games that do, the balances are part of that state and are restored too. Removed seats' signatures are ignored, others refused. Since M3 step 4b-1 `net` collects the signatures at every hand end (§8).
- **Log trimming (M7 PR 8, built):** at every hand-end checkpoint a replica keeps a `RoomSnapshot` of itself: the checkpoint, the room's canonical bytes (`Room::from_canonical_bytes` decodes them, an approved `core` change), the seat keys and the removal records, all covered by the checkpoint's signatures (`state_hash`, `seats_hash`, `head`). Once every voter co-signed a checkpoint, each peer trims its log to the co-signed checkpoint before it, keeping one hand of slack (the hand just closed and the current one), so a peer one hand behind still catches up from entries and kick evidence for the current hand is always held. `ActionLog` (in `core`) then starts at a base `seq` with the chain anchored at the checkpoint's head; `seq`s never restart. A peer that joins or resyncs starts from the snapshot (`Replica::from_snapshot`): it checks the room bytes against `state_hash`, keys and removals against `seats_hash`, and that every voter of the snapshot's room signed (`Quorum::All`), then verifies every later entry as usual. It trusts the signers for the history before the snapshot, which relaxes FR-19 for it (accepted by the user); seated players still check everything live. Since the snapshot brings its own keys, a snapshot forged by someone who controls every signing key would pass. A room that ended because a hand could not start (`EndReason::HandStartFailed`) cannot be restored from bytes, so it is not trimmed to. `net` serves the snapshot in chunks (§8).
- **Determinism:** no floats, no wall-clock in rules; ordered maps; any randomness comes only from the dealer.
- **Timeouts:** rejoin timeouts are co-signed `RoomInput::Timeout(TimeoutMotion { seat, hand, sigs })` motions accepted only with a majority of the voters other than the target (prevents a host faking a drop). Built in M3 step 3: each session times a disconnected seat from when it first observes the disconnect (`Session::observe(now)`, `rejoin_waits`) and proposes or co-signs only once its own clock reaches `rejoin_timeout_secs`. Turn timers are not built. The `Disconnect` report itself stays single-signer (a false one only pauses the room; the seat's `Reconnect` resumes it).
- **Size caps (M3 step 3):** an encoded envelope over `MAX_ENVELOPE_BYTES` (1 MiB + 64 KiB) and a `RoomInput` over the same cap are rejected before decoding; a dealer message body over `MAX_DEALER_BODY` (1 MiB) is rejected before the dealer sees it (`ProtocolError::TooLarge`). A worst-case 104-card, 256-round shuffle body is about 0.9 MB, so two decks fit at every round count; three or more decks at high round counts would not, and need Bayer–Groth or a larger cap. `net` should enforce the same cap on the wire before buffering a frame.

## 6. Mental-poker dealing (`dealer-mental`)
Scheme: ElGamal on Ristretto255 with a joint public key (Barnett–Smart style), ZK shuffle and decryption proofs.

1. **Key setup** (implemented, M2 step 1; carried as logged `RoomInput::Dealer` since step 2): on each hand's `Shuffle`, each seat draws a fresh per-hand key and publishes `pk_i` + a Schnorr proof of knowledge (Fiat–Shamir over a `merlin` transcript bound to room id, hand, seat and the hand's seats; stops rogue-key attacks and replay across seats, hands and rooms); every peer verifies every share and aggregates `PK = Σ pk_i`. The dealer is pure: randomness comes from a per-room secret seed supplied by the session. Wire and transcript formats: `crates/dealer-mental/CONTEXT.md`.
2. **Encode** (implemented, M2 step 2): each of the 52 cards maps to a fixed Ristretto255 point (hash to group over a `merlin` transcript; copies in multi-deck games share a point; decoding is a table lookup). The initial deck is the canonical deck in slot order, encrypted under `PK` with public randomness derived from room, hand, `PK` and slot. Every peer computes it, nothing is sent, and anyone with the logged shares can recompute and check it. Formats: `crates/dealer-mental/CONTEXT.md`.
3. **Shuffle** (implemented, M2 step 3): once the joint key is known, seats in ascending seat order each re-randomize and permute the latest deck and publish `MentalMsg::Shuffle { input, output, proof }` as a logged `RoomInput::Dealer`. `input` names the shuffled deck by commitment (the initial deck, then the previous output), so the chain is checkable from the log. Only the due seat may shuffle, once. One honest shuffler ⇒ unknown order. The proof sits behind a swappable interface (`ShuffleProofSystem` trait; the room's `ShuffleProofConfig`; the wire `ShuffleProof`, tagged by system):
   - **Now: cut-and-choose**, non-interactive via Fiat–Shamir over `merlin`, `k` rounds, soundness `2^-k`, compressed (the verifier recomputes the round commitments; challenge-0 rounds open with a 32-byte seed). The transcript binds room, hand, seat, seats, `PK`, input and output commitments and `k`.
   - **Rounds.** Configurable so low-stakes games (Bluff) can trade security for speed. Hard floor 40, default 80, cap 256. Every peer verifies against the room's `k`, so all peers must agree on it. Low `k` is weak, because a cheater can grind Fiat–Shamir challenges in about `2^k` attempts during the hand (the input deck is not known earlier).
   - **Where `k` is set** (built in M2 step 5): `core::ShuffleRounds` (validated to 40..=256 on construction and on decode). A per-game default `GameMeta::shuffle_rounds` (80 unless the game declares otherwise; Bluff, Seep, Bhabhi and 3-2-5: 40) plus a host override `RoomSettings::shuffle_rounds: Option<ShuffleRounds>` (lobby-only, so it is logged, in the state hash and agreed by all peers). The effective value is the override, else the game default (`Room::shuffle_rounds`), and `HandSetup::shuffle_rounds` carries it to every dealer and every `HandVerifier`.
   - **Later: Bayer–Groth** (logarithmic proof size, `2^-128` soundness) as a second proof system, added only if the cheaper speed-ups (Performance, below) are not enough. Measured at step 3 on one core: 52 cards at 80 rounds take about 108 ms to prove and 104 ms to verify (65 KB). The step-4 end-to-end benchmark (below) meets NFR-5 for one deck, so it is not needed for M2.

   A public `HandVerifier` checks a hand's key setup, shuffle chain and every public card from the logged messages alone.
4. **Private deal** (implemented, M2 step 4; 5 and 6 too): seat *i*'s decryption share of a slot `(c1, c2)` is `D_i = sk_i·c1` with a Chaum–Pedersen proof that `log_G pk_i = log_{c1} D_i`, bound to room, hand, seat, slot and the shuffled deck's commitment. For slot → seat *k*, every other seat publishes its share; only *k* adds its own (`M = c2 − Σ D_i`) and learns the card (`DealerOutput::Private`, only ever for the dealer's own seat).
5. **Public reveal:** all seats publish shares; everyone learns the card, and the task's `DealerOutput::Done` lists it.
6. **Open owned card:** the others' shares were published at the deal, so only the owner publishes its share + proof (Bluff challenge, showdown).
7. **Random picks** (approved core and dealer change, M5, for Bhabhi's random draw from the waste pile): `Effect::Pick(candidates)` asks the dealers to choose one slot uniformly among cards that are **already public**, and `on_reveal` gets back exactly that slot with its card. The room numbers the hand's picks (`DealerTask::Pick { pick, slots }`, a counter in the room state reset each hand), so each pick has fresh randomness and every report is unambiguous.
   - **Scheme:** nothing is hidden, so there is no shuffle. Each seat publishes one `MentalMsg::Pick` with `P_i = sk_i·H`, where `H` is a point hashed from room, hand, pick number and candidates and `sk_i` is the hand key the seat committed to at key setup, plus a Chaum–Pedersen proof that `log_G pk_i = log_H P_i` (the decryption-share proof with another base). `P_i` is fixed by the committed key, so a seat cannot choose it; `Σ P_i = sk·H` is unknown until every share is in. The index is a 16-byte hash of the sum reduced modulo the candidate count (bias below `n / 2^128`). Uniform while at least one seat is honest. The last seat to publish can compute the result first and withhold its share, but that only stalls the hand, like withholding a decryption share (§5 dealer stalls: a co-signed `Stall` kick); it cannot change the card.
   - **Cost:** one ~140-byte message per seat; about 90 µs to make a share and 80 µs to verify one (one core, release, 40 candidates), so under 1 ms per peer at 10 seats, and all seats publish at once. A reshuffle of the waste cards with a reduced-round cut-and-choose proof would cost about `cards × rounds × seats × 52 µs` (about 0.8 s for 40 cards, 40 rounds and 10 seats) and take every seat's turn in sequence.
   - The insecure test dealer picks from its seeded ChaCha20 stream (`(pick + 1)·2^32 + hand`).
8. **Card hand-over** (approved core and dealer change, M5, for pulling a card from another player in 3-2-5 and taking a whole hand in Bhabhi): `Effect::Transfer(vec![Transfer { slot, from, to }])` moves face-down cards from `from`'s hand to `to`'s, and the card stays hidden from every other seat and from spectators. The rules record the new holder when they return the effect. The room queues `DealerTask::Transfer`, whose report has no cards, and accepts no action until the dealers have finished. `from` must hold the slot face down. The giver's dealer emits `DealerOutput::Released` (its session drops the card) and the receiver's dealer emits `DealerOutput::Private`.
   - **Scheme:** for a card O holds, every other seat's decryption share is already public, so `H = (c1, c2 − Σ_{j≠O} D_j)` is an ElGamal encryption under `pk_O` alone, and anyone can compute it from the log. O re-encrypts it to the receiver N: `T = (k·G, H2 − sk_O·H1 + k·pk_N)` with a fresh `k`, and publishes `MentalMsg::Transfer` with `T` and a Schnorr-style proof of the three relations `pk_O = x·G`, `T1 = k·G` and `T2 − H2 = k·pk_N − x·H1`. The proof is bound to room, hand, both seats, slot, deck commitment, both keys, `H` and `T`, and `k` and the nonces are hedged like the decryption shares. Every peer checks the proof, so a bad hand-over is rejected and is the sender's own signed evidence for a `BadDealerMessage` kick; a withheld one stalls the hand and leads to a `Stall` kick (§5). N alone decrypts `M = T2 − sk_N·T1`. `T` becomes the card's held ciphertext, so the card can be handed on again; to open it (a reveal) its last holder publishes `MentalMsg::HeldShares`, a decryption share of `T` with the usual Chaum–Pedersen proof, and the original owner's deck share is never published.
   - **What each seat learns:** only the receiver learns the card. `T` is under `pk_N`, and a third seat or a spectator sees only ciphertexts and proofs (the sim checks that the log cannot open it). The giver knows the card it gave away, which cannot be avoided. A hand-over the rules did not ask for can only leak what its sender already knows, and stalls that seat's later tasks.
   - **Cost:** one message per giving seat per task, 164 bytes for one card. Making a hand-over takes about 183 µs and verifying one about 116 µs (one core, release); computing `H` takes about 0.5 µs.
   - The insecure test dealer moves the card itself: it emits `Released` to the giver and `Private` to the receiver, which the session or sim delivers to those seats only.

   Each seat publishes one `MentalMsg::Shares` per task with every share the task needs from it (shares batched per deal round; a 52-card private deal at 10 seats logs about 45 KB of shares). Shares are checked one by one, independent of the task, so they may arrive in any order; a conflicting share from the same seat is cheating evidence. Every peer checks a `DealerDone` against the logged shares (`HandVerifier::reveal`) before accepting it, through the protocol's `DealerCheck` hook and `Dealer::check_done` (§5, since M2 step 5).

   **Performance** (NFR-5; `examples/deal_bench.rs`). Ten dealers run key setup, shuffles and Bluff's whole private deal; per-call wall times are replayed with an instant network. Re-measured in M7 PR 6 on the 8-core development VM: one worker thread per peer (the M2 model; median of 3) and 4 (the M7 target model, a 4-core laptop; median of 5 release runs).

   | Cards | Rounds | Shuffle + deal, 1 thread | Shuffle + deal, 4 threads | Deal only |
   |---|---|---|---|---|
   | 52 | 40 | 1.45 s | 0.49 s | 43 ms |
   | 52 | 80 | 2.74 s | 0.82 s | 44 ms |
   | 104 | 40 | 2.85 s | 0.93 s | 86 ms |
   | 104 | 80 | 5.44 s | 1.60 s | 88 ms |

   The shuffle chain is about 95% of the time (`seats × (prove + verify)`, each seat in turn). M7's target (10 seats, two decks, 80 rounds, 4 threads: 3.0 s +20%, pass ≤ 3.6 s) is met with 1.60 s, so pipelining is not built. Speed-ups, in roadmap order:
   1. **Proof rounds across CPU cores (built, M7 PR 6):** rounds are independent, so prove and verify map them through `dealer-mental`'s `Executor` hook and absorb the results in round order (byte-identical proofs). About 3.4× with 4 threads. The dealer stays pure and sequential by default; `net` runs them on `std::thread::scope` threads, one per available core, through the session; on by default, `NetConfig::parallel_proofs` (the TUI's `--no-parallel-proofs`) turns it off for sequential proofs.
   2. **Checking earlier proofs while waiting for your turn (pipelining):** the due seat proves on its predecessor's output while verifying that shuffle on another core, and seats that are not due verify in the background. The chain approaches `seats × prove + verify`, about half.
   3. **Bayer–Groth**, only if 1 and 2 are not enough (phones, two decks at ≥ 80 rounds).

   Details and the full table: `crates/dealer-mental/CONTEXT.md` ("Performance").

```mermaid
sequenceDiagram
    participant H as Host (sequencer)
    participant A as Seat A
    participant B as Seat B
    participant C as Seat C
    A->>H: pk_A + PoK
    B->>H: pk_B + PoK
    C->>H: pk_C + PoK
    H-->>A: broadcast keys (all verify, PK = Σpk)
    A->>H: shuffled deck + shuffle proof
    H-->>B: forward
    B->>H: reshuffled deck + proof
    H-->>C: forward
    C->>H: final deck + proof
    H-->>A: final deck (all verify proofs)
    Note over A,C: Deal slot s to A
    B->>H: share_B(s) + proof
    C->>H: share_C(s) + proof
    H-->>A: shares
    A->>A: apply own share → card (only A learns)
```

- Cost scales with players × cards (× rounds for cut-and-choose); shares are batched per deal round. The measured shuffle + deal meets NFR-5 for one deck (step 4); if a later target misses it, parallel rounds and pipelining come before Bayer–Groth (Performance, above).
- No key backups: a seat's secret key lives only on its device; losing it means the hand cannot complete (→ abort, §7).

### Neutral dealer server (future option)
A second `Dealer` implementation for rooms that prefer one trusted dealer to the mental-poker protocol (requirements §1 "future"; FR-20, NFR-6). Not scheduled (§13 "Future (server)", with the other server modes); nothing below is built.

- **How it plugs in.** Nothing above the `Dealer` trait changes (games, `core`, `protocol`, `net`).
  - `apps/dealer-server`: a small binary that runs a central dealer per room and hand: it shuffles with OS randomness, keeps the deck and serves the room's dealer tasks. Stateless beyond the active hands, so it stays lightweight (NFR-6).
  - `crates/dealer-server`: the client adapter, a `Dealer` that each peer's session runs instead of `MentalDealer`. `handle(Shuffle)` / `handle(Task)` forward the request to the server; replies become `DealerOutput`s.
  - Public traffic travels as `DealerMsg` bodies in logged `RoomInput::Dealer` entries, as today: the server's signed deck commitment at the shuffle and its signed public reveals. The log stays replayable, and spectators check the server's signatures. `Dealer::verify` checks a server signature; `check_done` checks that a `DealerDone` matches a server-signed reveal.
  - Private cards never enter the log. The server sends each one only to its owner, encrypted to that seat's session key; the owner's adapter emits `DealerOutput::Private`.
- **Trust model.** The server sees every card. Players trust it instead of each other: it could leak cards or rig the deck, alone or colluding with a player, and nobody could detect that during the hand. What it *cannot* do: forge or reorder player actions (every action is still signed and checked by every peer, §5) or change a card after committing. It commits to the shuffled deck at the start (salted hash) and opens the commitment at hand end, so the deal can be audited afterwards. FR-17/FR-18 (no single party sees or controls the deck) are relaxed only for rooms that choose this dealer.
- **When to use it.**
  - Low-end devices (phones, browsers) where the shuffle proofs are too slow.
  - Very large tables or several decks, where the sequential shuffle chain grows with seats × cards × rounds (§6 Performance).
  - Groups that already trust an operator (a club or a self-hosted server).
- **How a room chooses it.** A lobby-only room setting, like the shuffle rounds: e.g. `RoomSettings::dealer: DealerChoice { Mental, Server { address, public_key } }` (default `Mental`). It is logged, in the state hash and agreed by every peer, so all sessions build the same dealer. The server's public key pins its identity. The UI shows a clear "trusted server dealer" badge for such rooms. `ShuffleRounds` does not apply to a server dealer. Adding the setting changes `RoomSettings` (and the pinned hashes) and is a decision for when the option is built.

## 7. Disconnect and rejoin
- libp2p connection close or heartbeat loss → `PeerDropped` → room enters **Paused**; turn timers freeze.
- Rejoining peer reconnects with the **same session key** (kept in memory/temp file for the session), proves it via signature, gets the log from any peer, replays and verifies it, then resumes. Its dealer secret is still local, so the hand continues.
- If the timeout (host-set) expires → co-signed `Timeout` → hand aborted (back to the last checkpoint; coins restored in games with coins), player removed for the rest of the game; game continues if `min_players` still met (pending seats count), else ends. The room then rests in **HandAborted** until the next hand is started.
- A co-signed `Kick` (any in-game phase, also while dealing or paused; for a dealer stall past the deadline or a rejected dealer message, §5) or leaving mid-game removes the player the same way, without waiting for a timeout. Since M3 step 3 a removed peer is disconnected and banned from the room: the protocol rejects any further input signed by its seat (its key cannot rejoin either), and its later signatures are ignored. A new key can still ask for a fresh seat like any late joiner; a key-level ban list is not built.
- If the process died and the key is lost, rejoin is impossible for that hand (same as timeout).

### Rejoin after an app restart (future work; not built)
Today a restarted app has lost its session key and dealer secrets, so the fallback applies: the room pauses, the rejoin timeout runs out, a co-signed `Timeout` aborts the hand and the room returns to the last checkpoint (coins included, in games with coins). Options for later (user decision, M3 step 3):
1. **Recommended:** save the per-room dealer seed and session key in the OS keychain or an encrypted file, and rebuild the dealer state by replaying the log (the dealer is deterministic from its seed and the logged messages).
2. Save all hand secrets (per-hand keys, shuffle witnesses, private hand) to an encrypted file after each change.
3. Threshold key backups among the other players — avoided: it lets a coalition of players recover a seat's secrets, which breaks the trust model.
4. Keep the current fallback (pause, timeout, abort the hand, restore the hand-start state).

Option 1 is about 6 PRs (M7 close-out, finding 10): a plan; `session` rebuilding a hand in progress from the seed and the log; `net` resuming with the saved key, seed and address book; the TUI's saved rooms (keychain plus a file, a lock against two instances, a version check); its resume screen with a process test; a close-out. The dealer's randomness already comes from its seed, room, seat and hand number, and the current hand stays in the log after trimming. Risks: a stolen seed or key, two instances with one key, version drift.

### Host handover
The host is only sequencer + settings authority, so any peer can take over.
1. Host drop detected (connection loss / missed heartbeats).
2. New host = next connected seat after the old host in seat order (deterministic; no election).
3. New host broadcasts signed `HostHandover{new_host, last_seq, head_hash}`; peers co-sign once their log head matches, then route messages to it. Built in M3 step 3 as a co-signed motion (`HandoverMotion`): the new host's session proposes it (`Session::propose_handover`), each peer co-signs only if the body matches its own log and room host (`endorse_handover`), and every peer accepts it only with a majority of the voters (the dropped host is not one).
4. New host announces the room code on the DHT (internet rooms; built in M6 PR 3) and keeps the same room ID, so the code still leads to the room.
5. The old host is treated like any dropped player (pause, rejoin as a normal player, or time out).

If no other seat is connected, the old host keeps the role until it is removed. An empty lobby has no host; the next joiner becomes host.

Built over the network in M3 step 4b-2 (§8): the successor is the next voter after the host in seat order that a peer can reach (peers share their addresses through the host), it catches up from the longest valid log among the voters before it disconnects the old host (or kicks it for stalling the deal) and collects the handover's majority, and a returning old host steps down. Step 4 (room codes) comes with internet play (M6).

### Spectators and late joiners
- Spectators connect, receive the public log only, and hold no dealer keys, so they see only public cards. Their table is the game's public view (`GameRules::public_view`, approved after the M4 close-out): built from the replicated state alone, with no private hand, so it holds no card that is not already public. `net` computes it locally for a node without a seat (`Snapshot::public_view`); nothing new is sent. Bluff, Seep, Bhabhi and 3-2-5 offer one; the TUI draws each with every hand face down.
- Taking an empty seat: requested in-hand as a pending seat (counted against `max_players`), applied at the hand boundary with the starting coins; the new seat joins key setup for the next shuffle. Until then its session checks the current hand's dealer messages and reports with a public `HandVerifier` built from the log, (tested end to end in `tools/sim`). Timed-out, kicked or departed players cannot reclaim a seat in that game: since M3 step 3 their rejoin and every later input is rejected. Spectators hold no seat, so `core` does not model them.

## 8. Networking (`net`)
| Mode | Mechanism |
|---|---|
| LAN discovery | libp2p `mdns`; rooms advertised with name + game |
| LAN manual | dial `IP:port` multiaddr (also used for same-device tests) |
| Internet | room code (`XXXXX-XXXXX`, the start of the room id) → host's PeerId + addresses on the Kademlia DHT (client mode; the public IPFS bootstrap nodes by default); `autonat` + `dcutr` hole-punching; `relay` (circuit v2) fallback on a configured relay or ones found through the DHT, `upnp` port mapping (M6: `docs/m6-plan.md`) |
| Invite code | short self-contained copy-paste code: flags + room id prefix (10 bytes) + one or two host `IP:port`s + checksum (`CC1-` + Crockford base32, 35 characters for one IPv4 address; built in M4 step 1, shortened after M4 step 2a); works without discovery |

- Transports: QUIC primary, TCP + Noise + Yamux fallback.
- Messaging: `request-response` for directed messages, `gossipsub` (or host fan-out) for room broadcast.
- Room codes: one short code for every room (M6 decision 3): mDNS finds it on the LAN, the DHT on the internet; the `CC1-` invite code is the copy-paste fallback where local discovery is blocked.
- Public servers are configurable so a project-run node can replace them later.
- **Duties from M3 step 3:** close the connection to a removed (kicked or timed-out) peer and refuse it on reconnect; the protocol already rejects its input, but only `net` can stop the traffic. Enforce `MAX_ENVELOPE_BYTES` per frame before buffering or decoding. Feed heartbeat loss into `Disconnect` and the clock into `Session::observe`. All built in step 4a.

### Built in M3 step 4a
- `Node` runs one peer's `Session` on a tokio task; the libp2p identity is the room session key. Transports: QUIC, TCP + Noise + Yamux and the in-process memory transport (tests, simulators); mDNS is optional (`NetConfig::lan` turns it on). A manual `IP:port` becomes `[QUIC, TCP]` addresses, dialed in order.
- Messaging is `request-response` only, in a star around the host (no gossipsub): `Hello` (subscribe; answered with the genesis), `FetchLog { from }` (frame-sized chunks), `Submit` (a signed envelope to sequence), `Sequenced` (host fan-out, applied by `seq`), `Endorse` (a kick or timeout to co-sign). Each frame is a little-endian `u32` length plus postcard bytes; a length over `MAX_FRAME_BYTES` (`MAX_ENVELOPE_BYTES` + 64 KiB) is refused before allocation.
- The host's session is the sequencer: it verifies and applies each submission, rebroadcasts it and answers `Accepted`, or `Stale` when it was signed for another log position (the peer re-signs). A joiner checks the genesis (and the room id it asked for), replays the log, then signs its `Join` for `Room::join_seat`.
- Ping heartbeats (2 s, dead after 10 s) close a silent connection; when a seat's last connection closes, the host sequences `Disconnect`. A peer redials the host every tick (250 ms), resyncs and sends `Reconnect`. Every tick passes the clock to `Session::observe`; the host proposes a due timeout, an evidence kick or a stall kick and collects endorsements from the other connected voters.
- Removed seats' peer ids are put on a block list (connections closed, new ones refused). Only mental dealing is allowed over the network.
### Built in M3 step 4b-1
- Each node is two halves: a swarm task on the tokio runtime that only moves messages (pings and streams are served there), and a logic thread with the session, the sequencer and every policy, linked by channels and request tokens. Proving or verifying a shuffle no longer delays heartbeats or other peers. One thread per node rather than `spawn_blocking` per proof, since the session is single-threaded and ordered anyway.
- **Connection limit:** `RoomSettings::connection_limit` (`core::ConnectionLimit`, lobby-only host setting; decided by the user in the PR #24 review) counts the peers in the room like seats, each once: the host, seated and pending players (a place is kept for each, away or not), joiners, spectators and browsers. Its floor is the game's `max_players` (a two-player room may set 2, a six-player room needs 6), checked by `Room::set_settings` against the settings' own game and again at start; at most 32; default 17 (a full table plus 7 spectators). A peer over it gets `Full { limit }` to its `Hello` and is disconnected after the answer (8 ticks at most); it stops with `NetError::RoomFull`.
- **Spectators:** `Node::spectate` follows the public log as a `Replica`, never joins, signs nothing and is never a voter.
- **Room browsing:** `Request::Describe` is answered by a host with `RoomInfo` (room id, game, phase, players, hand number, peers, limit), without subscribing. `Browser` asks every peer mDNS reports, or an address given to `lookup`, once.
- **Removal notice:** a removed seat's peer is banned but, for 30 s once per ban, may still fetch the log (no `Submit`, no new entries), so it sees its own removal, emits `Removed` (with the reason, since M7 PR 4) and stops; then it is blocked. Every node's `Snapshot::removals` says who was removed, in which hand and why (left, timed out, stalled, or the kind of dealer message the evidence is), read from `Replica::removals`; the TUI shows it to players, watchers and the removed player.
- **Lobby re-join:** a peer whose seat was freed while it was away (a lobby drop is a leave) replays the log, emits `SeatLost` and joins again (`Session::resync_replica` lets the node replay once and check the seat first).
- **Checkpoints over the network:** at each hand end every voter signs a checkpoint of its log, peers send theirs to the host (`CheckpointSig`), and once all voters signed (`Quorum::All`) the host sends it to everyone (`Checkpoint`); each peer checks it against its own log and its own record of that hand end's electorate.
- **Trimmed logs over the network (M7 PR 8):** every node, players and spectators alike, records each hand-end checkpoint and, once it holds the co-signed one, trims its log keeping one hand (§5). `FetchLog { from }` for a trimmed entry is answered with the first `Response::Snapshot { seq, offset, total, bytes }` chunk; the joiner fetches the rest with `FetchSnapshot { seq, offset }` (a newer snapshot restarts at offset 0), then the entries after it. A snapshot is at most `MAX_SNAPSHOT_BYTES` (a kick's evidence per seat, plus the room) and each chunk fits one frame. A node taking over catches up from entries only; the slack covers it. Removal reasons for trimmed hands come from the snapshot's removal records.
- **Diagnostics (M7 PR 9):** logging is off unless the app is given `--log <file>`; then `tracing` events are appended to that file, filtered by `RUST_LOG` (default `info`), and never written to the terminal. The **redaction rule**: log peer ids, seats, addresses, log positions, input, motion and request kinds, and error reasons (rules and checks see public state only); never cards, keys, seeds, shares, decrypted values, room ids, room codes or invites, and never a `Debug` dump of a message or envelope. A test plays a whole mental-dealt game with every event captured and checks no card, key or seed appears.
### Built in M3 step 4b-2
- **Address book:** `Hello { addrs, len }` carries a peer's listen addresses and log length; the host shares every peer's addresses and its own (`Peers`) with all subscribers. Addresses travel as encoded multiaddr bytes (at most 8 per peer, 128 bytes each).
- **Failover:** a peer that cannot reach its host for 8 ticks (2 s, after the 10 s heartbeat timeout notices a dead connection) moves along the candidate chain it computes from its own log: the room's host seat, then each other voter after it in seat order that it can reach. It dials the next candidate, or takes over if that is itself. A live peer whose own clock finds the deal waiting on the host's seat past the stall deadline abandons that host at once.
- **Takeover:** the successor answers `Busy` while it gathers the other voters' `Hello`s (up to 8 ticks), catches up from the longest log offered (`FetchLog` to that peer; every entry checked by its session, the next-longest tried on a bad one), kicks a stalling host with a co-signed stall kick (falling back to `Disconnect`) or sequences `Disconnect` of each lost host until the room names it host, then proposes `HostHandover` and collects a majority of the voters' endorsements from peers that fetched its log. Peers fetch the whole log from it, check it holds the host seat by that log, and emit `HostChanged`.
- **Stepping down:** a host with no subscribers asks the peers in its book to describe their room; one hosting the same room makes it step down, replace its log with the new host's and reconnect as a player.
- **M3 wrap-up:** M3 is complete; the close-out review (`docs/m3-close-out.md`) maps it against the requirements and lists the open items, each on the roadmap (§13).
### Built in M4 step 1
- **Display names over the network:** `Node::create(setup, name, settings)` puts the creator's name in the genesis; `Node::join(setup, name, addrs, room)` signs it into the `Join` (and re-signs it after a lost lobby seat). `Snapshot::names` gives every seat's shown name (§5), `Snapshot::pending` the late joiners.
- **Invite code (FR-2 fallback):** `net::Invite` holds the first 10 bytes of the room id (`RoomPrefix`), one host `IP:port`, an optional second one and a loopback flag. Text form, version 1: `CC1-` followed by Crockford base32 of `flags (1) | room id prefix (10) | address (IPv4 + port: 6, IPv6 + port: 18) | second address? | checksum (2)`; flag bits: the first address is IPv6, also try `127.0.0.1` at the first address's port (same-device play), a second address follows, the second address is IPv6; the other bits are zero. The checksum is the first 2 bytes of BLAKE3 (context `cipher-cards v1 invite code`) of the bytes before it. QUIC and TCP listen on one port (a node given port 0 picks one port free for both), so one address names both and the joiner dials each over QUIC, then TCP, then the loopback fallback. One IPv4 address: 35 characters; two: 44; two IPv6: 83. Decoding ignores case, whitespace, line breaks and dashes and reads `O`/`I`/`L` as `0`/`1`; a typo fails the checksum (1 in 2^16 slips through) or the structure, and `CC` with another digit (`CC2-`, ...) is reported as an unknown version. The first, longer format (the full room id and up to 8 multiaddrs, 97 characters for a LAN host) is not read any more: no release shipped it, so the shorter layout is version 1. The prefix is 80 bits: the joiner learns the full id from the host's genesis and refuses a genesis whose id does not start with the prefix (`WrongRoom`); forging a different room with the same prefix takes about 2^80 genesis hashes. No peer id is carried (the host may change by failover). `Invite::for_host(room, listening, preferred)` names the host's default-route address first (`net::default_route_ip`, found by connecting a UDP socket, which sends nothing), else private LAN ranges before other addresses and the Docker bridge (`172.17/16`), loopback only if nothing else; `Invite::for_host_with_second` adds the next address on another IP. `Node::invite()` / `invite_with_second()` give the room's invite at any node (at a peer, the host's addresses from the address book, the one it dialed first); a memory-transport host has none (`NoAddress`). The invite names the host at the time it was made; after a failover an old invite still dials only the old host's addresses; the lobby refreshes the code it shows.
- **App use (M4 step 2a):** `apps/tui` runs one `Node` (or a `Browser` while on the Join screen) in a tokio task of its own and reads `Snapshot`s, which carry the room's settings (`Snapshot::settings`) for the lobby (§9).
### Built in M6 PR 2 (internet transports)
- `NetConfig::with_internet(InternetConfig { relays, upnp })` turns on identify, AutoNAT, DCUtR and (with `upnp`) UPnP; without it a node is the LAN node of M3. The relay client is always in the transport stack and idle unless a relayed address is listened on or dialed.
- Reservations: the swarm task listens on `<relay>/p2p-circuit` for each configured relay and retries every 5 s while one is down. Relayed and confirmed external addresses join the node's addresses (`Hello`, the address book; up to 2 relayed ones kept ahead of direct ones within the 8-address cap); a peer whose addresses change after its `Hello` sends `Request::Addrs`, and a host whose own change shares the book again, so failover works through a relay.
- The room protocol runs on relayed connections (request-response does not refuse them in libp2p 0.56); DCUtR upgrades a relayed connection to a direct one when it can. `Snapshot::routes` reports `Direct`, `HolePunched` (since M7 PR 3) or `Relayed` per connected seat, by its best connection.
- No change to `core`, `protocol`, `dealer` or `session`.
### Built in M6 PR 3 (room codes)
- `RoomCode`: the first 50 bits of the room id as 10 Crockford base32 characters, shown `XXXXX-XXXXX` (any case, dashes and spaces ignored, look-alike letters folded); no checksum, since the joiner checks the code against the genesis it fetches. `JoinCode::parse` tells a room code from a `CC1-` invite for one Join box.
- Internet rooms: the DHT runs in client mode (`kad`), bootstrapped from `InternetConfig::bootstrap` (`/dnsaddr` names resolved by the `dns` transport). A live host announces a provider record under a BLAKE3-derived key of the code once it has an external address (relayed or confirmed) and again when that changes; a node that stops hosting withdraws it, and a node that takes over announces it. `InternetConfig::public()` uses the public IPFS bootstrap nodes and reserves on up to 2 relays met through the DHT.
- `Node::join_code` / `spectate_code` find the host with a `Browser` (`find_code`: mDNS peers and addresses looked up, plus the DHT's providers in internet play), keep only a host that answers `Describe` for that room (a stale provider is skipped), then join it with the full room id; `NetError::RoomNotFound` after `NetConfig::code_lookup_timeout` (60 s).
- No change to `core`, `protocol`, `dealer` or `session`.

### Built in M6 PR 4 (self-hostable relay)
- `apps/relay` (decision 1): `cipher-cards-relay --public-ip <IP>` serves circuit relay v2 with game-sized limits (`Limits::GAME`: 64 circuits, 8 per peer, 12 hours and 4 GiB each, 128 reservations; libp2p's rate limits kept), a Kademlia DHT server (in-memory records) that room codes resolve on, and identify, AutoNAT (v1 server) and ping. Players configure its printed address (`/ip4/…/tcp/4001/p2p/<id>`) as both relay and DHT bootstrap node, so a friends' setup needs no public server at all.
- It names its public addresses (`--public-ip`, `--external`) in every reservation and refuses to start without one; its identity is kept in a key file so the peer id in players' settings stays valid across restarts.
- It depends on `libp2p` alone (no game, session or `net` code); tests run real `net` nodes against it on loopback TCP.

## 9. TUI app (`apps/tui`)
- Ratatui + crossterm (Windows/macOS/Linux); screens: Home, Create, Join, Lobby, Table, Results. **M4 is complete** (close-out review in `docs/m4-close-out.md`); at the wrap-up a watcher got `j` to take a seat (the watching node is replaced by a joining one with a fresh key). Since the M4 follow-up a watcher sees the table from the game's public view (§7).
- **Built in M5:** the Bhabhi table (step 3c) and the 3-2-5 table (step 4) after the same pattern, each following its rules doc's UI notes; each game declares its hand order in the registry (`HandOrder`: Bluff by rank, Seep by value with the ace low, Bhabhi and 3-2-5 by suit). Hand-overs show as moves, never as cards: 3-2-5's face-down pull picker and give-back, Bluff's pile going to the loser face down, Bhabhi's take (`t`). `cipher-cards-bot` plays all four games.
- **Built in M4 step 2a:** Home, Create, Join and Lobby (the Table is a placeholder until step 2b). The app is a pure state machine (`app.rs`: keys and network updates in, effects out), a backend task that owns the `Node` and the LAN `Browser` and talks to the UI over tokio channels (`backend.rs`), a settings form (`settings.rs`) and a Ratatui view (`view.rs`); games and their options come from `crates/registry`, so a new game needs no app change. The invite is copied with the OSC 52 terminal escape (the code is also shown in full); the optional `clipboard` feature adds the system clipboard through `arboard` as a fallback, kept alive for the session (X11). Details and keys in `apps/tui/CONTEXT.md`.
- **Internet play (M6 PR 5).** Create has a "Play over" row (this network only, or the internet too; `--internet` starts it there), so internet play stays opt-in per room. The lobby's invite panel leads with the room code (`c` copies it) and the reach (on this network, online through a relay, or finding one), with the `CC1-` invite under it as the fallback (`i`); in internet rooms each seat shows "direct" or "via relay". Join has one box for either form: a room code is looked up on the LAN first (5 s) and then online, which turns internet play on for that joiner; each step's failure is named. `--relay` and `--bootstrap` (repeatable multiaddrs, e.g. an `apps/relay`) and `--no-upnp` set the `InternetConfig`; the defaults are the public servers (§8). The sketch below is the M4 lobby; the panel's first line is now the room code.
- **Names and invites (M4 step 1 built the data; the screens since M4 step 2a).** Create and Join ask for a display name (checked as typed with `DisplayName::new`, its error shown inline). Join accepts a LAN room from mDNS browsing, a manual `IP:port`, or a pasted invite code (`Invite::validate` as typed: "typo", "not an invite code", "not a valid invite" for an unknown version). The Lobby shows the seats under their shown names and the invite code from `Node::invite()`, with a copy key, at every node (not only the host's), refreshed when the host changes:

```text
+- Lobby: Bluff - 3 of 10 players ---------------------------------------+
| Seats                          | Invite friends (c: copy code)         |
|  0  Achal          host        | CC1-09C1X7ZCS6ZZVSWY6EP1W002MGQSVVG   |
|  1  achal (2)                  | LAN: 192.168.1.20:4001                |
|  2  Bea            next hand   |                                       |
| s: settings   enter: start     | Players on this network see the room  |
+------------------------------------------------------------------------+
```
- **Built in M4 step 2b: the Table and Results** (`apps/tui/src/table/`). A `Table` is picked by the room's game id (Bluff since step 2b, Seep since step 3; a game without one shows the seats and phase with a note). The Bluff table decodes the seat's `Snapshot::view` (`BluffView`) and `legal_actions` with postcard and offers only legal moves: the rules list single-card leads and plays, and a multi-card pick is sent only when each card is legal alone and the count is within the deck's cards per rank. A challenge's cards show face up to every player for 4 s, then only a one-line summary stays; picked-up cards look like the rest of their holder's hand and `known_held` is never drawn. The app ticks four times a second for that timer and the wait counters. A banner names what the room waits on (the shuffle and deal, a reveal, a rejoin, with the stall or rejoin limit). Results name the winner, the cards left in each hand and the end reason.

```text
+- Table: Bluff - 2 of 10 players ---------------------------------------+
| Players                           | Pile                               |
| > Achal      12 cards  host, you  | Claim: Kings                       |
|   Bea        14 cards  passed     | Pile: 3 cards face down            |
|                                   |   Bea played 2 Kings               |
|                                   | Your turn: play more Kings ...     |
| Challenge                                                              |
| Last: Achal called bluff on Bea: a lie; Bea picked up the pile.        |
| Your hand: 12 cards                                                    |
| Picked 1 of up to 4, played as Kings                                   |
|  2♦  [7♣]  9♠   K♥  ...                                                |
+------------------------------------------------------------------------+
```
- Renders `GameRules::View`; UI never sees other players' private cards.
- Room settings screen exposes each game's `Options` (house rules) to the host: each registry entry describes its options as fields with fixed choices (`OptionField`) and encodes a choice per field (M4 step 2a). The same form shows the stall timeout (30–180 s), the rejoin timeout and the connection limit (the game's `max_players` to 32).
- **Shuffle security (UI note).** The host does not pick a round count freely from 40–256. The settings screen offers fixed presets for `RoomSettings::shuffle_rounds`: **Low** (40), **Medium** (80), **High** (128) and **Maximum** (256), each with its soundness (`2^-k`) and an expected shuffle time for the table size (§6 Performance). The game's default is preselected and marked as such (Bluff, Seep, Bhabhi and 3-2-5: Low; other games: Medium); choosing it again stores `None`, not an explicit value. A room created by another client with a non-preset value (any valid count is accepted by `core`) is shown as "Custom (k rounds)". The presets are a UI choice: `core::ShuffleRounds` keeps accepting any value in 40..=256, so the protocol and other frontends are unaffected. Every frontend (TUI, web) should show the same presets, so the list belongs in a shared frontend layer (`session` or a UI-model module), not in each app. **Built in M4 step 2a** as `session::presets` (`ShufflePreset`, `ShuffleChoice`, `soundness_bits`, `expected_shuffle_time`, the latter at 52 µs per card, round and seat from the M2 benchmarks).
- **Built in M4 step 3: the Seep table** (`apps/tui/src/table/seep.rs`), following the UI notes in `docs/games/seep.md`. A turn takes the rules' two steps: Enter plays the card under the cursor face up (only cards with a legal move are offered, so the keep-a-card rule holds), then the table lists that card's legal moves (each maximal capture, each build, break or addition to a house, or a throw) and highlights the floor cards the chosen one takes or uses. The bid lists the values held, or the throw-in. Houses show their value, a pukka mark, owners and cards; the last capture stays visible until the next play, then only per-side counts and sweeps. The running lead and baazis show throughout; the previous deal's score (cards, card points, sweeps, totals, the baazi, the lead after it, the next dealer) fills the empty floor until the bid or Esc; Results name the winning side with the final deal's score. Seep's options are in `crates/registry` as fixed choices.
- **Built in M4 step 4a: rules sources.** Create Room lists the chosen game's `GameMeta::sources()` (title and URL), and `?` or F1 opens a rules panel with each source's note too, on Create and in the room. Links use OSC 8: Ratatui counts every character of a cell's symbol as width, so escapes stay out of its buffer; the view draws the plain URL and reports its cells, and after each frame the app prints the same text over them inside OSC 8 (`apps/tui/src/links.rs`). Terminals without OSC 8 show the same text; only `http(s)` printable-ASCII URLs are linked. `--no-links` turns it off (also off for `TERM=dumb`/`linux`). A registry test keeps each game's sources equal to its rules doc's.
- **Built in M4 step 4b: seat swaps in the lobby.** `RoomInput::SwapSeats(a, b)` (tag 14): only the host, only in the lobby, two different seated seats. The room swaps their names (the host mark moves with the host), the replica swaps their keys, and every session follows its own key to its new seat (its mental dealer is re-seated; it has dealt nothing yet). Seats stay identities: turn order is seat order, and partnership games read their teams from it (Seep: positions 0 and 2 against 1 and 3), so a swap is how players choose partners. Free seats are untouched, so a concurrent join is not affected. The host decides alone (players ask it out of band); a request/accept flow would add two more inputs and pending state for little gain. The registry tells frontends how many teams a game forms (`GameEntry::teams`, `team_of`), and the lobby lists the seats in order of play with team marks; `r` opens the host's rearranging (pick a player, then the seat to swap with).
- **Built in M4 step 4c: the tables redrawn.** Cards are small box-drawn cards (5×4 cells, rank and suit in the top-left and bottom-right corners, red suits in red, backs shaded); a hand is a row of them, overlapping down to 3 columns per card and in two rows when space is tight, with the cursor card on top. The other players sit around the table in order of play, clockwise from the viewer's left, each in a badge (turn, card count, team and role marks), with the Bluff pile or the Seep floor (played card, loose cards and houses as cards) in the centre and the viewer's hand at the bottom (`apps/tui/src/table/cards.rs`, `ring.rs`). A terminal too small for this gets the earlier list layout. Colourless and ASCII terminals are handled by one pass over the finished frame (`apps/tui/src/look.rs`: `--no-color`, `NO_COLOR`, `--ascii`, `TERM=dumb`) that maps each cell to one ASCII character, so widths never change.
- Sound via `rodio`; on by default, mute key (`m`, or `--mute`). No text chat in v1. **Built in M4 step 2c; approved by the user after PR #35:** the effects are short tones synthesized in code (deal, play, your turn, challenge, a Seep sweep, win, lose) rather than bundled OGG/WAV files, so there are no audio files or decoders; `rodio` sits behind the optional `sound` feature of `apps/tui`, off by default, because on Linux it links ALSA (`libasound2-dev` to build). A build without it, or a machine without an output device, is silent and otherwise the same.
- Async runtime: tokio; UI loop receives session events over channels.

## 10. Extending
- **New game:** create `crates/games/<name>`, implement `GameRules` (+ options, view), add one `GameEntry` (plugin, option fields, encoder) to `registry` and its dependency line, write rule tests with the simulator. No change to core, dealer, or net. M5 needed four game-neutral core changes, each approved first (`GameRules::next_hand`, `Effect::Pick`, `DeckSpec::Stripped`, `Effect::Transfer`; §4, §6 steps 7–8); a later game uses them as they are. The full step-by-step checklist, from how Seep was added, is `docs/adding-a-game.md`.
- **Rule sources (every game):** record the published rules the implementation follows, so UIs can show them.
  - **Machine-readable:** `GameMeta::with_sources(vec![RuleSource::new(title, url, note)?, …])`. `note` says what was taken from the source or how the implementation differs.
  - **Human-readable:** `docs/games/<id>.md`, containing the rules as implemented, house-rule choices and variants, and the same sources as links. A test in the game crate checks that the doc links every `GameMeta` source.
  - **Only cite what was actually consulted.**
- **New platform:** build a frontend over `session` (native) or `wasm` (web). Web: `wasm-bindgen` exposes session API; libp2p in browser uses WebRTC/WebTransport; TypeScript types generated via `tsify`. Mobile: native Rust via UniFFI or web build in a WebView (open; `docs/web-mobile-options.md`).
- **New dealer:** implement `Dealer` (e.g. `dealer-server` talking to a small neutral binary; see §6 "Neutral dealer server"); selected per room in the lobby settings.

## 11. Same-device multi-instance testing
- `cipher-cards --port 4001 --profile alice`, `--port 4002 --profile bob`, …; the profile is a label and the default display name (every room gets a fresh session key; nothing is written to disk unless `--log <file>` is given, M7 PR 9).
- Join via `127.0.0.1:<port>` or mDNS.
- **Multi-process tests (M4 step 2c):** `apps/tui` has a headless `cipher-cards-bot` binary that runs the same `App` and backend as `tui` and plays by pressing keys from a script; `apps/tui/tests/processes.rs` starts a host and two joiners as separate processes over real QUIC/TCP on `127.0.0.1`, plays Bluff to the end and checks that every process reports the same winner and room state hash. Since M7 PR 2 one test runs the internet path: the bots meet by room code through an `apps/relay` started in the test process.
- **Why the insecure test dealer is kept:** `InsecureTestDealer` is behind the `insecure-test-dealer` feature (and the dealer crate's own tests), enabled only as a dev-dependency or by `tools/sim`, never by a library or app that plays real games; `net` never builds it (every node runs `DealerMode::Mental`, so no plaintext deal can go over the wire). It gives fast, deterministic deals for the rules, room, protocol and M1 simulator tests, which test dealing *outcomes*, not dealing security. The alternative, the mental dealer at low rounds, would make those tests orders of magnitude slower and tie every rules test to the crypto; the mental dealer has its own tests and the opt-in mental mode of `tools/sim`.
- `tools/sim`: N peers in one process. M1 uses a synchronous in-memory transport (sequencer = host, insecure test dealer); since M3 step 1 every simulated peer is a real `session::Session`. `net`'s own tests run real nodes over the libp2p memory transport (M3 step 4a); moving the simulator onto `net` is a later step. It runs seeded and scripted games, checks state-hash and co-signed checkpoint agreement after every step, and injects faults: invalid actions, tampered payloads, forged/corrupt signatures, bad dealer reports, bad dealer messages, drop/rejoin; delay comes later. An opt-in mode deals every hand with the mental dealer through logged dealer messages: key setup (M2 step 2), the shuffle chain (M2 step 3), and the deal, reveals and owned-card opens by decryption shares (M2 step 4), with no plaintext card packets; the round count comes from the room (M2 step 5); a full 10-seat, 104-card table runs through a challenge, false reports and a host handover (M2 close-out). It checks every dealer against a public `HandVerifier` replay of the log and that each card reaches only its owner; every peer checks every `DealerDone` through the protocol's `DealerCheck` hook. It also injects bad shuffles while one is due (tampered ciphertexts, invalid proofs, wrong round count, wrong input commitment, out-of-turn and repeated shufflers), bad shares (forged proof, wrong slot, replayed as another seat's, conflicting) and false or premature dealer reports. Since M3 step 2 it has a simulated clock: a seat withholding its shuffle is kicked after the deadline by a majority of the other voters, a rejected dealer message gets its signer kicked at once, and crafted motions (short, with non-voter signatures, with valid or forged evidence) are rejected by every peer. Since M3 step 3 kicked and timed-out peers are disconnected and their rejoin is rejected, a dropped seat is timed out by a co-signed majority only after the rejoin deadline, a new host takes over by a co-signed handover, and oversized envelopes and dealer bodies are rejected before decoding (the largest two-deck shuffle is checked to fit).
- Property tests (`proptest`, dev-only): random logs keep a valid hash chain and any tampering is detected (`core`); random sessions with faults keep every replica and late joiner on the same state hash, replaying any prefix reproduces the recorded state, and checkpoints reach quorum (`protocol`); random games with random faults and drops stay in agreement, random host overrides of the shuffle rounds reach every dealer, spectator and late joiner, and over 50 hands with trimming on every peer's log stays bounded and ends equal to an untrimmed twin room (`tools/sim`, M7 PR 8). Case counts are small for CI; `PROPTEST_CASES` raises them.

## 12. Recommended crates
| Crate | Why |
|---|---|
| `libp2p` (mdns, quic, tcp, noise, yamux, relay, dcutr, autonat, identify, rendezvous/kad, request-response, gossipsub) | All required P2P modes in one stack, also runs in WASM. In use since M3 step 4a: 0.56 with `ed25519`, `macros`, `mdns`, `noise`, `ping`, `quic`, `request-response`, `tcp`, `tokio`, `yamux` (default features off); M6 PR 2 added `autonat`, `dcutr`, `identify`, `relay`, `upnp`; M6 PR 3 `kad` and `dns` |
| `hickory-resolver` | Reads the system DNS config for libp2p's `dns` transport (`/dnsaddr` bootstrap addresses), falling back to Cloudflare's public resolvers when it is unreadable instead of failing the node; in use since M6 PR 3: 0.25 with `system-config` only, already in the tree through `libp2p-dns` |
| `tokio` | Async runtime for net (in use since M3 step 4a: `macros`, `rt`, `sync`, `time`); `apps/tui` adds `rt-multi-thread` (M4 step 2a); `apps/relay` adds `rt-multi-thread` and `signal` (Ctrl-C; M6 PR 4) |
| `futures` / `async-trait` | Stream and I/O traits for the swarm loop and frame codec; `async-trait` because libp2p's request-response `Codec` trait requires it (M3 step 4a) |
| `ratatui` + `crossterm` | Cross-platform TUI. In use since M4 step 2a (`apps/tui`): ratatui 0.30 with only its `crossterm` feature; crossterm 0.29 comes through `ratatui::crossterm`, so there is no direct crossterm dependency |
| `arboard` | Optional system-clipboard fallback for `apps/tui` (feature `clipboard`): default features off, X11 backend on Linux (no Wayland data-control backend; about 20 crates instead of about 95) |
| `rodio` | Simple cross-platform audio playback; `apps/tui` only, behind its optional `sound` feature, with default features off (`playback` only, no decoders: the tones are made in code). Links ALSA on Linux through cpal |
| `serde` + `postcard` | Compact deterministic binary encoding |
| `curve25519-dalek` | Ristretto255 group for ElGamal mental poker |
| `ed25519-dalek` | Action signatures (matches libp2p identity) |
| `merlin` | Fiat–Shamir transcripts for ZK proofs |
| `blake3` | Fast hashing for log chain and state commitments |
| `rand_chacha` / `rand_core` | Seedable CSPRNG, deterministic tests |
| `getrandom` | OS CSPRNG for the session's per-room dealer seed |
| `thiserror` / `anyhow` | Library / app error types (`anyhow` in `apps/tui` since M4 step 2a) |
| `tracing` + `tracing-subscriber` | Structured logs per peer (M7 PR 9): `net` emits events in a span per node; the TUI (through `net`'s optional `diagnostics` feature) and the relay write them to the `--log <file>`, filtered by `RUST_LOG` (default `info`). `tracing` with `std` only; `tracing-subscriber` with `fmt`, `env-filter` and `std` (no colours, no `log` bridge) |
| `clap` | CLI flags (`--port`, `--profile`; `apps/relay`'s since M6 PR 4); in use since M4 step 2a: clap 4 with `derive`, `std`, `help`, `usage`, `error-context` (default features off) |
| `proptest` | Property tests for rules and replication |
| `wasm-bindgen` + `tsify` | Web bindings and TS types (M8) |

## 13. Roadmap
| Milestone | Deliverable |
|---|---|
| M1 Core (done) | `core`, `protocol`, signed log, one game (Bluff) with an insecure test dealer, simulator |
| M2 Mental poker (done) | `dealer-mental` with proofs (cut-and-choose shuffle proofs), room-configured rounds, benchmarks vs NFR-5 |
| Perf (M7) | Parallel proof rounds across cores (M7 PR 6, done: 1.60 s against the 3.6 s pass line), so pipelined verification (PR 7) is not needed (§6 Performance); Bayer–Groth only if a later target needs it |
| M3 LAN (done) | `net` with mDNS + manual dial, lobby/room lifecycle, drop/rejoin/timeout, host handover, spectators. Step 1 done: the sans-I/O `session` room driver with the dealer contract, the public check for peers outside the hand and the OS dealer seed; the simulator runs on it. Step 2 done: dealer-stall deadline and co-signed `Kick` for a stall or a rejected dealer message; voter-only signatures; a simulator withholding scenario. Step 3 done: `stall_timeout` setting, co-signed `Timeout` and `HostHandover`, removed seats ignored and banned, envelope and dealer-message size caps. Step 4a done: `net` with the LAN transports, host sequencer, join and rejoin by log replay, heartbeats, the clock, co-signed kicks and timeouts over the wire, bans and the frame cap. Step 4b-1 done: connection limit setting, logic thread, spectators, room browsing, removal notice, lobby re-join, checkpoint co-signing. Step 4b-2 done: host-handover failover (address book, successor takeover with catch-up from the longest valid log, co-signed handover, stalling hosts kicked, returning hosts step down). Wrap-up done: close-out review (`docs/m3-close-out.md`), a late-joiner network test |
| M4 TUI (done) | Ratatui app with sound; playable Bluff over LAN, multi-instance tests; the spectator-to-seat flow. Wrap-up done: close-out review (`docs/m4-close-out.md`) and the spectator-to-seat flow (`j` makes a watcher a player: a free seat in the lobby, a pending one mid-game). Step 1 done: display names (FR-3) in the genesis and the signed `Join`, numbered when equal; LAN invite codes (FR-2 fallback) with encode/decode/validate and joining by invite in `net`. Step 2a done: `crates/registry`, `session::presets`, and `apps/tui` with Home, Create, Join (name, LAN list, `IP:port`, invite, watch only) and Lobby (seats, invite with copy, host settings with the shuffle presets, stall and connection limits, start). Step 2b done: the Bluff table (own hand, legal moves only, the challenge reveal shown for 4 s and then hidden) and Results. Step 2c done: sound effects (feature `sound`, tones made in code, mute key) and multi-process tests (`cipher-cards-bot`). Step 4c done: box-drawn cards, the hand fanned when tight, the players around the table in seat order with the pile or floor in the centre, ASCII and no-colour fallbacks. Step 4b done: the host swaps two players' seats in the lobby (`RoomInput::SwapSeats`, signed and logged; keys, sessions and dealers follow), and the lobby shows the seats in order of play with team marks. Step 4a done: each game's rules sources (`GameMeta::sources`) on Create Room and in a rules panel (`?`/F1), as OSC 8 links printed over the plain URL after each frame. Step 3 done: Seep in the registry (its five host options on Create Room) and the Seep table (the bid or throw-in, the floor with ordinary and pukka houses and their owners, the played card's legal moves with overlapping captures to choose from, sweeps, captured piles, the running match, the last deal's score while the next deal starts, the match result) |
| M4 follow-up (done) | A watcher's table: `GameRules::public_view` (approved core change; FR-7's public state, M4 close-out finding 2), sent to watchers as `Snapshot::public_view` and drawn by the TUI for Bluff and Seep. The full move-history panel (finding 3) is a future item |
| M5 Games (done) | Bhabhi and 3-2-5 (Teen-Do-Paanch, the Indian trick-taking game for 3 players; requirements §1), each as a `games/` crate and registry entry (`docs/adding-a-game.md`); four approved, game-neutral core changes on the way. Close-out review: `docs/m5-close-out.md`. **Seep done:** step 1 the rules (`docs/games/seep.md`), step 2 the approved core change `GameRules::next_hand` (a game carries its own state across hands, §4) and Seep's whole matches through it (lead, baazis, dealer rotation; the game ends at the `baazis`-th baazi), and its TUI table in M4 step 3. **Bhabhi rules done** (step 3: `docs/games/bhabhi.md`, `games/bhabhi`, registry entry, sim scenarios), then the approved follow-up: one pack only and the random draw from the waste pile by default, through the approved core and dealer change `Effect::Pick` (§6 step 7), then its TUI table (hands sorted by suit; each game declares its hand order in the registry). **3-2-5 done** (step 4: `docs/games/three-two-five.md`, `games/three-two-five`, registry entry, TUI table, sim scenarios), with an approved core change (after PR #47): `DeckSpec::Stripped { cards: CardSet }` for its 30-card pack (no dealer or hash change). **Card hand-over (approved core and dealer change):** `Effect::Transfer` and its verifiable re-encryption (§6 step 8) move a face-down card from one seat to another so only the receiver learns it. **3-2-5's real pull done** through it (replacing owed tricks; the card back checked once every card is up). **Bluff's standard pickup done** through it too (only the challenged play revealed, the rest of the pile handed to the loser face down). **Bhabhi's "take the next player's whole hand" done** through it as a host option (`take_hand`; no core or dealer change) |
| M6 Internet (done) | Room codes, hole-punching, relay fallback; plan and approved decisions in `docs/m6-plan.md`, close-out review in `docs/m6-close-out.md` (the smaller choices of PRs 2–5 approved as built; M6 declared done by the user at the close-out) (one `XXXXX-XXXXX` room code for LAN and internet rooms, `CC1-` invite as fallback; public servers by default plus a self-hostable relay). **PR 2 done:** internet transports (identify, AutoNAT, relay client with reservations, DCUtR, UPnP; relayed addresses in the address book, `Request::Addrs`, routes per seat). **PR 3 done:** room codes (`RoomCode`, found by mDNS and on the DHT, `join_code` / `spectate_code`, the new host announces after a failover). **PR 4 done:** `apps/relay` (circuit relay v2 server with game-sized limits plus a Kademlia DHT server, identify, AutoNAT, ping; a stable identity from a key file). **PR 5 done:** the TUI's internet play (Create's "Play over" row, the room code in the lobby with the invite as fallback, one Join box, a room code tried on the LAN then online, the reach and each seat's route, `--internet`/`--relay`/`--bootstrap`/`--no-upnp`; the lookup cancelled at once by leaving; manual checklist `docs/m6-manual-test.md`). **Close-out done:** every requirement met in-process; the real-network manual test not yet run (a follow-up) |
| Simulator on `net` (M9) | Move `tools/sim`'s scripted games and fault injection onto `net` nodes over the memory transport (today it has its own synchronous transport) |
| M7 Hardening (done) | Plan and decisions in `docs/m7-plan.md` (approved; PRs 1–6, 8, 9 and the close-out done; PR 7 not needed); close-out review in `docs/m7-close-out.md` (no behaviour gaps; the smaller choices approved as built; FR-21 amended: a bad signature is only rejected; NFR-5's text kept, with the measured record noted under it). Cheat-detection UX (who was removed and why), kicks for illegal actions and failover from a cheating host (FR-21), proof rounds across cores against a 3.0 s +20% target for 10 seats, two decks, 80 rounds (pipelining only if missed), log trimming to the last checkpoint, `tracing` diagnostics (off unless `--log`), the M6 follow-up tests and a hole-punched route label. No protocol version bump (nothing is released) |
| M8 Web | The WASM core (`crates/wasm`: `wasm-bindgen` bindings over `session`, `tsify` types, browser libp2p over WebRTC/WebTransport) with a web UI (`apps/web`; the stack is open until M8 starts: `docs/web-mobile-options.md`, §14; §10) |
| M9 Release | Packaging for Windows, macOS and Linux; a Windows and macOS check of M6–M7 code; the simulator on `net`; the M6 manual network test (`docs/m6-manual-test.md`) before the first release. No protocol version bump |
| Later | Mobile (stack options in `docs/web-mobile-options.md`) |
| Future (mobile) | Wi-Fi hotspot play: the host's phone makes the network (Android `LocalOnlyHotspot` in the app, its name and password shown as a QR code; iOS Personal Hotspot turned on by hand, with a guide) and the others join it; the room is found by the existing mDNS discovery (§8) or the `CC1` invite code as a fallback, so no `net` protocol change is planned. Risk: some hotspots isolate clients, so peers may not reach each other directly; check whether they mesh, and if not, fall back to play relayed by the host (every message already goes through the host's sequencer, so play works; host failover, where the successor dials the other peers directly, does not, and the host's phone leaving ends the hotspot anyway). Platform alternatives: Android Nearby Connections, Apple Multipeer Connectivity (`docs/web-mobile-options.md`) |
| Future (relay) | For `apps/relay` (after M6): a Docker image; a simple shared password or token so strangers cannot use your relay (only your friends' nodes reserve and open circuits); a one-click deploy guide for a free cloud tier |
| Future (social) | Serverless voice chat (transport open: WebRTC via libp2p or a separate stack; §14) |
| Tracked (net) | Backpressure on each node's logic-thread input queue (unbounded today; frames are capped and the host serves at most the connection limit) |
| Tracked (net) | Finish or retry a hand-end checkpoint when a voter drops before signing (today it never completes and the next hand end replaces it) |
| Tracked (net) | A resynced peer checks checkpoints from before its resync (today it may lack that hand end's electorate and skips them) |
| Tracked (net) | Share bans beyond the host (today the block list lives only at the host; a new host rebuilds it from the log's removed seats, and peers only drop their connections to removed seats) |
| Tracked (net) | Failover catch-up by delta instead of a full log re-fetch by every peer; resolve concurrent takeover candidates (and two-player splits) faster than waiting for one to find the other and step down |
| Tracked (net) | Failover limits: two would-be hosts both take over (partitions, logs naming different hosts) and in a two-player room each side is a majority of one; entries only the old host held are lost; a dealer message the old host logged alone is lost when it steps down; a host kicked for stalling is never told; add a test forcing catch-up from a longer peer log |
| Future option | Rejoin after an app restart: seed in the OS keychain or an encrypted file plus log replay (recommended; §7). Not scheduled after M7; a rough size is about 6 PRs (`docs/m7-close-out.md`, finding 10) |
| Future (server) | Optional server modes, none scheduled (the user picks one when needed). **Full server-authoritative play:** a server holds the room, runs the rules, sequences and deals, and players send moves and get their own view; about 4–6 PRs, no `core` or game changes (games are pure rules behind `GamePlugin`; the server is a new trusted `Dealer` plus a host that never leaves). Two cheaper middle grounds: **a server dealer only** (`apps/dealer-server` + `crates/dealer-server`, a trusted `Dealer` chosen per room, §6 "Neutral dealer server"; play stays P2P; about 2 PRs); **a sequencing relay** (a server that only orders and relays the signed log as an always-on host while players keep the mental-poker crypto, so it sees no cards; about 2–3 PRs, partly covered by `apps/relay`'s circuits and room-code DHT). Requirements §1 (Dealing and Connectivity, Future), FR-20, NFR-6 |
| Future games | Poker (Texas Hold'em) and Teen Patti, with the coin and pot changes they need: pots/escrow and side pots in `core` (today coins move only seat-to-seat, `Effect::MoveCoins`), betting rounds, and the coin rows of FR-14–FR-16 in the UI |
| Future (TUI) | A full move-history panel for FR-13's action log (today each table shows the recent moves; M4 close-out finding 3; app only, no protocol change) |

## 14. Open questions
1. ~~Exact ZK shuffle proof (Bayer–Groth vs simpler cut-and-choose).~~ **Decided (user, M2 step 3):** cut-and-choose (Fiat–Shamir, configurable rounds) first, behind a swappable proof interface; Bayer–Groth is planned and gets added once NFR-5 benchmarks show it is needed. Where the round count is configured was approved after step 3 and built in step 5 (§6). The step-4 benchmark shows Bayer–Groth is not needed for M2; the cheaper speed-ups in §6 Performance come before it.
2. Web and mobile stack (M8 web; mobile later): **open until M8 starts.** The options with pros and cons, the browser's networking limits (no raw TCP/QUIC or mDNS, so WebRTC/WebTransport with signalling or relays, which depends on M6) and a first-load size estimate are in [`docs/web-mobile-options.md`](web-mobile-options.md). For mobile, the options include native Rust (UniFFI, or Flutter + `flutter_rust_bridge`) and the web build in a WebView (Capacitor).
3. Voice chat transport (WebRTC via libp2p vs separate stack): deferred; serverless voice chat is a future roadmap item (§13).
4. ~~Kicked players (M3 step 2).~~ **Decided (user, after M3 step 2):** kicked players are disconnected and banned from the room for now; their signatures are ignored (not counted, not failing a record), unlike spectators', which are refused. Built in M3 step 3 for every removed seat; the network-level disconnect is a `net` duty (§8).
