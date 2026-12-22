# crates/dealer-mental

**Status:** renamed to CipherCards (package `cipher-cards-dealer-mental`): `TRANSCRIPT_LABEL` is `cipher-cards dealer-mental v1` (pinned vectors regenerated). key setup (M2 step 1), card encoding plus the initial encrypted deck (M2 step 2), the verifiable shuffle (M2 step 3), the deal through decryption shares (M2 step 4) and room-configured shuffle rounds plus the dealer report check (M2 step 5) done; **M2 complete** (close-out review in `docs/m2-close-out.md`); M3 step 1 added `HandVerifier::check_report`, which `cipher-cards-session` uses to check hands its dealer is not in (close-out finding 1, now built); M3 step 2 added `HandVerifier::waiting_on` for the session's dealer-stall deadline (finding 2, now built); M5 added random picks among public slots (`DealerTask::Pick`, approved core and dealer change, for Bhabhi's waste-pile draw); M5 step 5a added card hand-over between seats (`DealerTask::Transfer`, approved core and dealer change: verifiable re-encryption to the receiver); M7 PR 6 runs a proof's independent rounds through an `Executor` hook (sequential by default; the node supplies worker threads), with byte-identical proofs. Package `cipher-cards-dealer-mental`, lib `cipher_cards_dealer_mental`. Each seat publishes a per-hand ElGamal key on Ristretto255 with a Schnorr proof of knowledge, every dealer aggregates the joint key and builds the same initial deck (the canonical cards encrypted under the joint key with public randomness). Then each seat in seat order re-randomizes and permutes the latest deck and publishes it with a zero-knowledge shuffle proof (cut-and-choose, Fiat–Shamir, behind a swappable proof interface). Tasks (private deals, public reveals, opening owned cards) are dealt with decryption shares carrying Chaum–Pedersen proofs: a private card's recipient alone adds the last share and learns it; the dealer emits `DealerOutput::Private` and `Done`. Anyone can recheck the whole hand, including every public card, from the logged messages with `HandVerifier`. A 10-seat shuffle plus full deal takes about 1.1–1.4 s (40 rounds) or 2.2–2.7 s (80 rounds) for 52 cards on one core, and 1.6 s for two decks at 80 rounds with 4 proof threads (benchmarks below; speed-ups in [Performance](#performance)). Each hand's proof rounds come from the room (`HandSetup::shuffle_rounds`), and `check_done` checks a `DealerDone` report against the logged shares for every app through the protocol's `DealerCheck` hook.

## Purpose
Trustless mental-poker `Dealer`: ElGamal on Ristretto255 with a joint key, ZK shuffle and decryption proofs (architecture §6).

## Public API (implemented)
- `dealer.rs`
  - `MentalDealer::new(seat, room: [u8; 32], seed: [u8; 32])`. `room` is the protocol room id. `seed` must be secret, uniformly random (from the session's OS CSPRNG) and fresh per room. Each hand proves and verifies shuffles with `ShuffleProofConfig::from(setup.shuffle_rounds)`, so every peer uses the room's agreed rounds. Implements `cipher_cards_dealer::Dealer`, including `check_done` (see the transport contract below). `reseat(seat) -> bool` (M4 step 4b): the dealer plays as another seat, allowed only before its first hand (`false` and unchanged after), for a lobby seat swap; the seed and room stay, so the key share it will deal with is unchanged in kind.
  - Getters: `seat`, `verifier() -> Option<&HandVerifier>` (the hand's public state), `hand`, `key_share`, `pending() -> SeatSet` (seats whose share has not arrived), `joint_key()`, `initial_deck()`, `deck()` (the latest deck: last verified shuffle's output, or the initial deck), `task() -> Option<&DealerTask>` (the task in progress), `dealt() -> Option<&DealtSlots>` (slots dealt by the hand's finished tasks). For a `Pick` task the dealer publishes its `PickMsg` (once the joint key is known; tracked as unlogged until logged, like shares) and emits `Done` with the picked candidate once every seat's pick share is in.
  - `set_executor(Arc<dyn Executor>)` (M7 PR 6): runs the rounds of its own shuffle proofs and of every shuffle it checks through the executor from now on, the current hand included. Default `Sequential`; proofs and verdicts are the same with any executor.
  - `Debug` shows seat, hand, pending seats, the joint key, the deck commitment, the running task and the hand's proof configuration, never secrets or cards.
- `verifier.rs`: `HandVerifier`, a hand's public dealer state, built from its messages in log order with no secret (spectators, replaying peers, and inside every `MentalDealer`).
  - `new(room, HandSetup)` (the proof configuration is `setup.shuffle_rounds.into()`); `set_executor(Arc<dyn Executor>)` (M7 PR 6; default `Sequential`) runs the rounds of the shuffle proofs it checks; `receive(from, &DealerMsg)` (check and apply; a resend is a no-op; on error nothing changes); `verify(from, &DealerMsg)` (check only).
  - Getters: `setup`, `proof_config`, `pending_keys`, `key_share(seat)`, `joint_key`, `initial_deck`, `deck` (latest), `shuffles() -> &[(Seat, ShuffleMsg)]`, `next_shuffler() -> Option<Seat>`, `is_shuffled`, `share(slot, seat) -> Option<&DecryptionShare>`, `sharers(slot) -> SeatSet`, `shared_slots()`, `pick_share(pick, slots, seat) -> Option<&PickMsg>`, `pick_sharers(pick, slots) -> SeatSet`, `pick_result(pick, slots) -> Result<SlotId, OpenError>` (M5), `handovers(slot) -> &[(Seat, Handover)]`, `holder(slot) -> Option<Seat>` (the latest receiver), `is_handed(&Transfer)`, `held_share(slot)`, `held(from, slot) -> Result<Ciphertext, OpenError>` (the card under `from`'s key alone; M5 step 5a), `waiting_on(Option<&DealerTask>) -> SeatSet` (M3 step 2: the seats the dealing waits on, from the published messages alone — missing key shares, else the next shuffler, else the seats whose share the front task still needs: every seat but the recipient for a private deal step, every seat for a public step, a reveal or a pick, the giving seats for a transfer, and the holder alone to open a handed-over card; empty when nothing is due).
  - Opening: `open(slot) -> Result<Card, OpenError>` (needs every seat's share), `open_all(slots) -> Result<Revealed, OpenError>`, `reveal(&DealerTask) -> Result<Revealed, OpenError>` (checks that every private step has every share except its recipient's, then opens the public steps; for a pick, the picked candidate and its card: what a task's `Done` must report), `check_report(&DealerTask, &Revealed) -> Result<(), DealError>` (a `DealerDone` check from the published shares alone: `BadReport` with `task not dealt yet: …` or `reported cards differ from the decryption shares`; shared by `MentalDealer::check_done` and the session's public check; M3 step 1).
  - `OpenError` (`#[non_exhaustive]`): `NotShuffled`, `NotInDeck(slot)`, `MissingShares { slot, seats }` (e.g. `slot 3 lacks decryption shares from seat 1, seat 2`), `NotACard(slot)` (only after an accepted forged shuffle), `MissingPickShares { pick, seats }` (M5), `MissingTransfer { slot, from, to }` (M5 step 5a). A handed-over card that is not opened yet reports `MissingShares` naming only its holder.
- `share.rs`
  - `ShareContext { room, hand, seat, slot, deck: [u8; 32] (shuffled-deck commitment), key: &PublicKey, ciphertext: &Ciphertext }`: what a share's proof is bound to.
  - `DecryptionShare { slot, share: [u8; 32] (compressed `D = sk·c1`), proof: DleqProof { challenge, response } }` (serde, raw bytes, hex `Debug`). `verify(&ShareContext) -> Result<RistrettoPoint, ShareError>`.
  - `SecretKey::decryption_share(&ShareContext, &[u8; 32]) -> DecryptionShare` (hedged, deterministic).
  - `ShareError` (`#[non_exhaustive]`): `WrongSlot`, `InvalidPoint`, `NonCanonicalScalar`, `BadProof`.
- `pick.rs` (M5): random picks among public slots.
  - `PickMsg { pick: u32, slots: Vec<SlotId>, share: [u8; 32] (compressed `P = sk·H`), proof: DleqProof }` (serde). `verify(&PickContext) -> Result<RistrettoPoint, ShareError>` (`WrongSlot` if the pick number or candidates differ from the context).
  - `PickContext { room, hand, seat, pick, slots: &[SlotId], key: &PublicKey }`; `base()` is the pick's point `H`, hashed (merlin `challenge_bytes(b"base", 64)`, `from_uniform_bytes`) from room, hand, pick number and candidates, the same for every seat.
  - `SecretKey::pick_share(&PickContext, &[u8; 32]) -> PickMsg` (hedged, deterministic; the same Chaum–Pedersen proof as a decryption share, with base `H`).
- `handover.rs` (M5 step 5a):
  - `HandoverContext { room, hand, from, to, slot, deck, from_key, to_key, held }` — what a hand-over is bound to; `held` is the card's ciphertext under `from_key` alone (`HandVerifier::held`).
  - `Handover { slot, to, ciphertext, proof: HandoverProof }` (serde). `verify(&HandoverContext) -> Result<(), ShareError>` (`WrongSlot` for another slot or receiver, `NonCanonicalScalar`, `BadProof`).
  - `HandoverProof { challenge, key_response, nonce_response }` (three 32-byte canonical scalars; `Debug` prints hex).
  - `SecretKey::hand_over(&HandoverContext, &[u8; 32]) -> Handover` — `T = (k·G, H2 − x·H1 + k·pk_to)` with a Schnorr-style proof of `pk_from = x·G`, `T1 = k·G`, `T2 − H2 = k·pk_to − x·H1`; `k` and the nonces are hedged from the transcript, the key and the randomness.
  - `picked(room, hand, pick, slots, &sum) -> Option<SlotId>`: the candidate at a 16-byte hash of `Σ P_i` modulo the candidate count.
- `shuffle.rs`
  - `ShuffleWitness`: a secret shuffle (`output_i = input_{π(i)} ⊕ Z(ρ_i)`). `from_seed(&[u8; 32], n)`, `apply(&PublicKey, &EncryptedDeck) -> EncryptedDeck`. Not `Clone`/`Serialize`, `Debug` prints `ShuffleWitness(..)`, zeroized on drop.
  - `ShuffleStatement { room, hand, seat, seats, key, input, output }`: what a proof is about.
  - `ShuffleProofSystem` trait: `type Proof`, `prove_with(&statement, &witness, &randomness, &dyn Executor) -> Proof`, `verify_with(&statement, &proof, &dyn Executor) -> Result<(), ShuffleError>` (required; M7 PR 6), and `prove` / `verify` (provided: the same with `Sequential`). Implementations bind the whole statement and their parameters, and give the same proof bytes and verdict with any executor.
  - Cut-and-choose maps its `k` rounds through the executor (prove: each round's shuffle of the input and the compressed bytes it commits to; verify: each opening's recomputation) and absorbs them into the transcript in round order. Verify reports the first failing round's error, as sequentially. Rounds of a bad proof are all recomputed (bounded by `MAX_ROUNDS`).
  - `CutAndChoose` (implements the trait): `new(rounds)` (must be in `MIN_ROUNDS..=MAX_ROUNDS`), `rounds`, `Default` = `DEFAULT_ROUNDS`. Serde as a `u16`; decoding enforces the bounds.
  - `CutAndChooseProof { rounds: u16, openings: Vec<Opening> }`, `Opening::Seed([u8; 32])` (challenge 0) or `Opening::Link { permutation: Vec<u16>, rerandomizers: Vec<[u8; 32]> }` (challenge 1).
  - `ShuffleProofConfig` (`#[non_exhaustive]`, serde, append-only): `CutAndChoose(CutAndChoose)`; `cut_and_choose(rounds)`, `prove`, `verify`, `prove_with`, `verify_with` (dispatch); `Default` = cut-and-choose with 80 rounds; `From<ShuffleRounds>` (core's validated round count) = cut-and-choose with those rounds.
  - `ShuffleProof` (serde, append-only): `CutAndChoose(CutAndChooseProof)`. A future `BayerGroth` variant goes after it.
  - `MIN_ROUNDS = 40`, `DEFAULT_ROUNDS = 80`, `MAX_ROUNDS = 256`, defined as `cipher_cards_core::ShuffleRounds::{MIN, DEFAULT, MAX}` (one source of truth).
  - `ShuffleError` (`#[non_exhaustive]`): `Rounds`, `RoundsMismatch { expected, got }`, `WrongKind`, `DeckSize { expected, got }`, `MalformedOpening`, `NonCanonicalScalar`, `BadProof`.
- `keys.rs`
  - `SecretKey` (non-zero scalar): `from_uniform_bytes(&[u8; 64])`, `public_key`, `prove(&KeyContext, &[u8; 32]) -> KeyShare`. It is not `Clone` or `Serialize`, its `Debug` prints `SecretKey(..)`, and it is zeroized on drop.
  - `PublicKey` (a canonical, non-identity Ristretto255 point): `from_bytes`, `to_bytes`, `point`.
  - `KeyContext { room, hand, seat, seats }`: what a proof is bound to.
  - `KeyShare { public: [u8; 32], proof: SchnorrProof { commitment: [u8; 32], response: [u8; 32] } }` (serde, raw bytes). `verify(&KeyContext) -> Result<PublicKey, KeyError>`.
  - `JointKey`:
    - `aggregate(hand, BTreeMap<Seat, PublicKey>)` rejects an empty set or an identity sum.
    - `from_shares(room, hand, &SeatSet, &BTreeMap<Seat, KeyShare>) -> Result<JointKey, DealError>` is the public verifier: exactly one valid share per seat, each proved for its own context. Errors: `UnknownSeat` (a share from outside the hand), `InvalidMessage` (`missing key share`, or the `KeyError` text).
    - Getters: `hand`, `public`, `keys`, `seats`.
  - `KeyError` (`#[non_exhaustive]`): `InvalidPoint`, `IdentityKey`, `NonCanonicalScalar`, `BadProof`.
  - `TRANSCRIPT_LABEL = b"cipher-cards dealer-mental v1"`.
- `deck.rs`
  - `card_point(Card) -> RistrettoPoint`: a card's fixed group point.
  - `CardPoints`: all 52 points. `new`, `point(card)`, `card(&point) -> Option<Card>` (decode a decrypted point).
  - `Ciphertext`: ElGamal `(c1, c2) = (r·G, M + r·PK)`. `encrypt(&M, &PK, &r)`, `c1`, `c2`, `to_bytes() -> [u8; 64]` (`c1 ‖ c2`, compressed), `from_bytes` (both halves must be canonical points; `KeyError::InvalidPoint`). Serde as `[[u8; 32]; 2]` (64 bytes in postcard); decoding rejects non-canonical points. `Debug` is hex.
  - `EncryptedDeck`: one ciphertext per slot, in slot order.
    - `initial(room, DeckSpec, &JointKey)` builds the hand's initial deck; `is_initial(room, deck, joint)` checks one. `from_ciphertexts(room, hand, Vec<Ciphertext>)` wraps received ciphertexts (a shuffle output).
    - Getters: `room`, `hand`, `len`, `is_empty`, `get(SlotId)`, `ciphertexts`.
    - `commitment() -> [u8; 32]`: a digest of the whole deck; shuffles name their input deck by it.
    - `Debug` shows hand, card count and commitment.
- `executor.rs` (M7 PR 6): `Executor` trait (`Send + Sync`): `run(jobs, &(dyn Fn(usize) + Sync))` must call the job once for each index in `0..jobs`, in any order or in parallel, and return when all are done. `Sequential` (the default) runs them in order on the caller's thread. The crate starts no threads: `cipher-cards-net`'s `Workers` (scoped threads) and `deal_bench`'s `--workers` bring their own. Results are collected by index, and a job an executor skips runs inline, so a faulty executor cannot change a proof or panic. Crate-internal tests default every dealer and verifier to a 4-thread test executor, so all existing dealer tests run with workers on.
- `msg.rs`: `MentalMsg` enum, the postcard body of a `DealerMsg`. Variant order is wire-stable and append-only: `KeyShare(KeyShare)` (tag 0), `Shuffle(ShuffleMsg)` (tag 1), `Shares(SharesMsg)` (tag 2), `Pick(PickMsg)` (tag 3, M5), `Transfer(TransferMsg)` (tag 4, M5 step 5a), `HeldShares(SharesMsg)` (tag 5, M5 step 5a: the holder's decryption shares of handed-over cards' held ciphertexts, to open them). `TransferMsg { handovers: Vec<Handover> }` (each slot once). `ShuffleMsg { input: [u8; 32] (input deck commitment), output: Vec<Ciphertext>, proof: ShuffleProof }`. `SharesMsg { shares: Vec<DecryptionShare> }`. Methods: `to_dealer_msg(seat, hand)` and `from_dealer_msg(from, &DealerMsg)` (trailing bytes are rejected).
- `examples/shuffle_bench.rs`: proof sizes and timings (`cargo run --release -p cipher-cards-dealer-mental --example shuffle_bench [rounds...]`).
- `examples/deal_bench.rs`: end-to-end 10-seat key setup, shuffle and deal (`cargo run --release -p cipher-cards-dealer-mental --example deal_bench [--workers N] [rounds...]`; `N` proof threads per peer, default 1).

## Key setup and the initial deck (how it runs)
1. **Start of a hand.** `handle(Shuffle(HandSetup))`:
   - The dealer's seat must be in `setup.seats`; otherwise `UnknownSeat`.
   - It draws the hand's secret key, then 32 bytes of proof randomness, from ChaCha20 on stream `hand`.
   - It emits `Send(DealerMsg { hand, body: MentalMsg::KeyShare })`.
   - It forgets the previous hand.
2. **Each other seat's share arrives.** `handle(Message { from, msg })` checks, in order:
   - the hand number (`WrongHand`);
   - that `from` is in the hand (`UnknownSeat`);
   - that the body decodes;
   - the key and proof (`InvalidMessage` with the `KeyError` text).

   An identical resend is a no-op; a different share from the same seat is rejected as `conflicting key share`. `verify` runs the same checks without applying anything.
3. **Joint key and initial deck.** Once every seat in the hand has a verified key, `joint_key()` returns `PK = Σ pk_i` and `initial_deck()` returns `EncryptedDeck::initial(room, setup.deck, PK)`. The deck needs no message: every peer computes it. Before the hand's `Shuffle`, messages and tasks return `NoHand`, so the session must buffer messages that arrive early.
4. **Shuffle.** Seats shuffle one after another in ascending seat order, starting when the joint key is known. When this seat's turn comes, the `handle` call that made it due (the last key share, or the previous seat's shuffle; or the `Shuffle` input itself) also returns a `Send` with this seat's `MentalMsg::Shuffle`. The dealer draws a 32-byte witness seed and 32 bytes of proof randomness from ChaCha20 stream `2^32 + hand`, shuffles the latest deck, proves it and applies its own shuffle at once. A received shuffle is checked, in order, for:
   - a joint key (`shuffle before key setup completed`);
   - the sender not having shuffled already: an identical resend is a no-op, anything else is `conflicting shuffle`;
   - the sender's turn (`shuffle out of turn`);
   - `input` equal to the latest deck's commitment (`shuffle of another deck`);
   - the proof under the room's `ShuffleProofConfig` (`ShuffleError` text, e.g. `output deck has 51 cards, expected 52`, `proof has 80 rounds, the room uses 40`, `shuffle proof does not verify`).

   All errors are `InvalidMessage { seat: from, .. }`. After the last seat, `deck()` is the shuffled deck.
5. **Deal.** `handle(Task(task))` returns `NoHand` before the hand's `Shuffle`, `TaskPending` while another task runs, and the `DealtSlots::plan` errors (`AlreadyDealt`, `NotDealt`, `AlreadyPublic`, …); otherwise the task runs. It may arrive before the shuffle completes. Once the deck is shuffled (in that call, or in the call that completes the shuffle):
   - The dealer makes its decryption share of every slot of the task except slots dealt privately to itself, skipping slots it already shared (an owned card opened later was already shared by everyone but the owner at the deal). It publishes them as one `Send(MentalMsg::Shares)`, in task order, and applies them at once.
   - When `verifier.reveal(task)` succeeds (every share the task needs is in, from any seats, in any order), it emits `Private { seat: self, slot, card }` for each card dealt to itself: `c2 − Σ_{j≠self} D_j − sk·c1`, decoded with `CardPoints`; then `Done(revealed)` with the public cards (public deals and opened owned cards). The task is applied to `dealt()` and cleared.
   - Received `Shares` are checked share by share, in order: the deck is shuffled (`shares before the shuffle completed`), the message is non-empty (`no decryption shares`), no slot appears twice (`slot 3 appears twice`), the slot is in the deck (`slot 60 is not in the deck`), an identical known share is skipped, a different one is `conflicting decryption share for slot 3`, otherwise the proof under the sender's key (`slot 3: decryption share proof does not verify`). Errors are `InvalidMessage { seat: from, .. }`; a card that decodes to no point is blamed on the sender of the completing message.
6. **Transport (session contract).** The session sends each `Send` as a signed `RoomInput::Dealer { hand, body }` through the sequencer. Before accepting a logged dealer message it runs the dealer inside `Replica::receive_checked`: either `Dealer::verify` and then `handle`, or `handle` directly inside the check (it is atomic and is the last step before the entry is logged, so a proof is verified once; `tools/sim` does this). Outputs are queued and sent in order; `Private` stays on the device (its seat is always the dealer's own), and `Done` becomes the sequencer's `DealerDone` report. The session gives the dealer the room's front task when `task()` is `None` and `dealt().plan(task)` succeeds (a finished task no longer plans), right after `Shuffle` and after each logged message. The session passes **every** logged dealer message to `handle`, its own included: the dealer applied its own messages when it made them (a no-op now), but it tracks its share messages until they come back from the log. Before the room accepts a `DealerDone`, the protocol's `DealerCheck::report` hook (passed to `Replica::receive_checked`) calls `Dealer::check_done(hand, task, cards)`: it accepts only if every share the task needs is logged (own shares not yet seen in the log do not count) and the cards are exactly `verifier().reveal(task)`. Otherwise it returns `DealError::BadReport` with `no dealer state for this hand`, `task not dealt yet: own decryption shares not logged`, `task not dealt yet: <OpenError>` or `reported cards differ from the decryption shares`. A dealer without the hand (pending or removed seat) rejects every report. A replaying peer or spectator feeds `Replica::dealer_messages(hand)` to a `HandVerifier` and reads public cards with `open`/`reveal`.

## Formats (pinned by tests)
- **Seed to RNG.** The ChaCha20 key is the 32-byte merlin challenge `"chacha20 key"` from a transcript labelled `TRANSCRIPT_LABEL`, which absorbs `kdf = "dealer rng"`, `room`, `seat` (u64) and `seed`. Hand `n` uses ChaCha20 stream `n`. The secret key is 64 bytes reduced mod ℓ (redrawn if zero); 32 more bytes are the proof randomness.
- **Schnorr transcript.** `Transcript::new(TRANSCRIPT_LABEL)`, then:
  - `proof = "schnorr-pok"`;
  - `room` (32 bytes);
  - `hand` (u64);
  - `seat` (u64);
  - `seats` (one byte per seat, ascending);
  - `pk` (32 bytes);
  - `R` (32 bytes).

  Then 64 challenge bytes under the label `c`, reduced mod ℓ, give `c`. The prover's nonce is hedged: the 64 challenge bytes `"nonce"` from a clone of the transcript after `pk`, with `witness` (the secret key bytes) and `randomness` appended.
- **Verification.** `s` must be canonical, and `compress(s·G − c·pk)` must equal the `R` bytes, so `R` must be a canonical encoding too.
- **Card points.** A transcript labelled `TRANSCRIPT_LABEL` absorbs `map = "card point"` and `card` (u64, `Card::index`: suit-major, ♣2 = 0 … ♠A = 51). Its 64 challenge bytes `"point"` go through `RistrettoPoint::from_uniform_bytes` (the Ristretto hash-to-group map). The 52 points are distinct and non-identity (tested). Physical copies in a multi-deck game share a point.
- **Initial deck.** A transcript labelled `TRANSCRIPT_LABEL` absorbs `deck = "initial"`, `room`, `hand` (u64), `joint` (32-byte `PK`) and `cards` (u64 count). For slot `i`, a clone absorbs `slot` (u64 `i`); its 64 challenge bytes `"r"`, reduced mod ℓ, give `r_i`. Slot `i` holds `(r_i·G, M_i + r_i·PK)`, where `M_i` is the point of `DeckSpec::card_at(i)` (canonical order).
- **Deck commitment.** A transcript labelled `TRANSCRIPT_LABEL` absorbs `deck = "commitment"`, `room`, `hand` (u64), `cards` (u64), then `ct` (64 bytes) for each slot in order. Its 32 challenge bytes are `"commitment"`.
- **Shuffle stream.** Hand `n`'s shuffle draws from ChaCha20 stream `2^32 + n` (key setup uses stream `n`): 32 bytes of witness seed, then 32 bytes of proof randomness.
- **Seed expansion** (`ShuffleWitness::from_seed`, also the verifier's recomputation of `Seed` openings). A transcript labelled `TRANSCRIPT_LABEL` absorbs `expand = "shuffle"`, `seed` (32 bytes) and `cards` (u64 `n`). Then `16·n` challenge bytes `"permutation"` drive Fisher–Yates: start from the identity; for `i` from `n − 1` down to 1, swap positions `i` and `j = (u128 LE of bytes 16i..16i+16) mod (i + 1)` (bias below `2^-120`). Then `64·n` challenge bytes `"rerandomizers"` give `ρ_i` (64 bytes each, reduced mod ℓ). The shuffle is `output_i = input_{π(i)} ⊕ Z(ρ_i)` with `Z(ρ) = (ρ·G, ρ·PK)`.
- **Cut-and-choose proof.** For each round `j`, the prover commits to `F_j = D_{σ_j(i)} ⊕ Z(τ_j,i)`, a fresh shuffle of the input `D` expanded from a round seed `s_j`. Round seeds are the `32·k` challenge bytes `"seeds"` of a transcript (`TRANSCRIPT_LABEL`) absorbing `rng = "shuffle round seeds"`, `randomness`, `input` and `output` commitments. Challenge bit `b_j = 0` opens `Seed(s_j)`. `b_j = 1` opens `Link { ψ, ν }` with `ψ(i) = π^{-1}(σ_j(i))` and `ν_i = τ_j,i − ρ_{ψ(i)}`, so `F_j,i = E_{ψ(i)} ⊕ Z(ν_i)`. Both openings reveal a uniformly random permutation (zero knowledge); answering both for one round would reveal `D → E`. The proof is compressed: `F_j` is never sent. The verifier recomputes it from the opening and accepts if the challenge bits from the recomputed transcript equal the kinds of the openings.
- **Proof transcript.** `Transcript::new(TRANSCRIPT_LABEL)`, then `proof = "shuffle cut-and-choose"`, `room`, `hand` (u64), `seat` (u64), `seats` (one byte per seat, ascending), `rounds` (u64 `k`), `joint` (32-byte `PK`), `input` (32-byte commitment), `output` (32-byte commitment). Then one `F` message per round: the round's ciphertexts as `c1 ‖ c2`, concatenated in slot order. Then `ceil(k/8)` challenge bytes `"challenge"`; bit `j` is bit `j mod 8` (least significant first) of byte `j / 8`.
- **Verification.** `proof.rounds` must equal the configured rounds (`RoundsMismatch`), there must be `k` openings, and the output must have the input's size (`DeckSize`). A `Link` must be a permutation of `0..n` with `n` re-randomizers (`MalformedOpening`), each canonical (`NonCanonicalScalar`). Otherwise the result is `BadProof`.
- **Deal stream.** Hand `n`'s decryption shares take 32 bytes of proof randomness from ChaCha20 stream `2^33 + n`, the same for every share of the hand (the hedged nonce absorbs the share's whole context, so nonces differ per share and a share made twice is byte-identical).
- **Share transcript.** `Transcript::new(TRANSCRIPT_LABEL)`, then `proof = "chaum-pedersen"`, `room`, `hand` (u64), `seat` (u64), `slot` (u64), `deck` (32-byte shuffled-deck commitment), `pk` (32 bytes), `c1` (32 bytes), `share` (32-byte `D`), then `A` and `B` (32 bytes each). 64 challenge bytes `"c"`, reduced mod ℓ, give `c`; `s = w + c·sk`. The nonce `w` is the 64 challenge bytes `"nonce"` of a clone after `share`, with `witness` (secret key bytes) and `randomness` appended. The verifier needs canonical `D`, `c` and `s`, recomputes `A = s·G − c·pk`, `B = s·c1 − c·D` and checks `c`.
- **Wire.** The `DealerMsg` body is postcard `MentalMsg`. `Shares` is tag `2`, a varint count, then per share a varint slot and three 32-byte arrays (`D`, `c`, `s`): 97 bytes per share for slots below 128 (98 otherwise), so a 3-seat deal of 15 shares per seat is 2 + 5·97 bytes per message and a 10-seat, 52-card private deal logs about 45 KB of shares. For `KeyShare` that is the variant tag `0`, then `public`, `commitment` and `response` as fixed 32-byte arrays: 97 bytes, with no length prefixes. For `Shuffle` it is tag `1`, the 32-byte input commitment, a varint count and 64 bytes per output ciphertext, then the proof: tag `0` (cut-and-choose), varint `rounds`, a varint opening count, and per opening tag `0` plus 32 bytes, or tag `1`, `n` varint indices (1–2 bytes each) and `n` 32-byte scalars. A 52-card shuffle at 40 rounds is about 43 KB (sizes below). The protocol carries it as `RoomInput::Dealer { hand, body }` (see `crates/protocol/CONTEXT.md`).
- **Test vectors.** Room `[0x11; 32]`, seat `s` seeded `[s + 1; 32]`, hand 1, seats 0–2.
  - `tests.rs` pins seat 0's `pk`, `R` and `s` and the joint key, and rebuilds the Schnorr transcript by hand.
  - `deck_tests.rs` pins the ♣2 point, slot 0's ciphertext and the deck commitment. It rebuilds the card-map, deck and commitment transcripts by hand and checks `c1 = r·G` and `c2 = M + r·PK`.
  - `shuffle_tests.rs` pins the expansion of seed `[1; 32]` (first permutation entries and `ρ_0`), the shuffled deck's commitment after a 3-seat hand at 40 rounds, every message size and a digest of all message bytes. It rebuilds the expansion and proof transcripts by hand.
  - `share_tests.rs` deals slots 0–5 round-robin and slot 6 publicly in that 3-seat hand and pins the share message sizes, seat 0's first share (slot 1: `D`, `c`, `s`), a digest of all share bytes and seat 0's cards (♣6, ♦8). It rebuilds the Chaum–Pedersen transcript by hand.

## Security of the shuffle proof
- **Soundness `2^-k`.** A shuffler whose output is not a shuffle of its input can answer at most one challenge per round, so a proof passes with probability `2^-k` for `k` rounds. Zero knowledge: each opening reveals a uniformly random permutation and uniformly random re-randomizers, unrelated to the secret one. One honest shuffler hides the order from everyone.
- **Grinding (Fiat–Shamir).** The challenge is a hash, so a cheater can build every round to answer a guessed bit and retry offline until the hash agrees. That takes about `2^k` attempts, each costing a shuffle of one round plus rehashing (about 2 ms for 52 cards on one core, so about `2^40 · 2 ms` ≈ 70 core-years at `k = 40`). The transcript binds room, hand, seat, the seats, `PK`, the input deck, the output deck and `k`, so nothing can be precomputed before the input deck exists. Grinding has to happen during the hand, but low `k` is still weak: a test forges an accepted proof for a non-shuffle at `k = 4` in a few attempts. Hence a hard floor.
- **Rounds.** `MIN_ROUNDS = 40` is a hard floor (constructor and decoding reject less). `DEFAULT_ROUNDS = 80` is the recommended setting (`2^-80`). `MAX_ROUNDS = 256` caps verifier work. The round count is in the transcript, and every peer verifies against the hand's rounds from `HandSetup` (`RoundsMismatch`), so a room cannot mix round counts. The rounds are the host's lobby override if set, else the game's default (`GameMeta::shuffle_rounds`: Bluff 40, otherwise 80); both are validated by `core::ShuffleRounds` and logged, so every peer derives the same value.
- **Bayer–Groth** (logarithmic size, `2^-128` soundness, much faster at scale) is planned as a second `ShuffleProofSystem` and `ShuffleProof`/`ShuffleProofConfig` variant, to be added when NFR-5 benchmarks show cut-and-choose is too slow or too large (architecture open question 1). The step-4 end-to-end benchmark says it is not needed yet, and the cheaper speed-ups in [Performance](#performance) come first.

## Security of the deal
- **Shares are sound and zero knowledge.** The Chaum–Pedersen proof shows `log_G pk_i = log_{c1} D_i` (soundness error `≈ 2^-252`), so a seat cannot publish a wrong share without being caught; it reveals nothing about `sk_i` beyond `D_i`. The transcript binds room, hand, seat, slot and the shuffled deck, so a share cannot be replayed for another card, seat, hand or room (tested).
- **A private card reaches only its recipient.** Without the recipient's `sk_r·c1`, the other shares leave `M + sk_r·c1`, an ElGamal encryption of the card under `pk_r` alone (DDH). The recipient never publishes that share during the hand. Opening an owned card publishes it, which makes the card public, as intended.
- **What leaks.** Public cards (by design); which slots each seat holds and how many (public in the log, as in M1). Not the order of the remaining deck, since one honest shuffler hides it.
- **Withholding.** A seat can stall a hand by not sending its key share, shuffle or shares. A share cannot be faked, so a seat cannot change a card, and `Room::timeout` applies only to disconnected seats. The remedy, built in M3 step 2, is a session-level dealer deadline (`waiting_on` names who is due) followed by a co-signed `Kick` (see `crates/session/CONTEXT.md` and the M2 close-out review, `docs/m2-close-out.md`).
- **Picks are uniform while one seat is honest.** `P_i = sk_i·H` is fixed by the key the seat committed to (and proved knowledge of) before any pick existed, and the proof shows it used that key, so no seat can choose its share. `Σ P_i = sk·H` is a pseudorandom point nobody can compute before every share is in (CDH), and the index is a hash of it. The last seat to publish learns the result first and can withhold its share; that stalls the hand like a withheld decryption share (`waiting_on`, co-signed `Stall` kick), but cannot change the pick. Binding to room, hand, pick number and candidates (tested) stops replays across picks.
- **Picks cost** one ~140-byte message per seat and about 90 µs to make and 80 µs to verify a share (release, one core, 40 candidates), with every seat publishing at once; no shuffle or reveal is involved, as every candidate is already public.
- **Hand-overs reach only the receiver.** For a card O holds, every other seat's share is public, so the held ciphertext `H` is under `pk_O` alone; O publishes `T`, the same card under `pk_N` (a fresh `k`), and a proof that ties `T` to `H` and to O's committed key. Only N can decrypt `T`; a third seat or spectator sees ciphertexts and proofs (sim-tested: the log cannot open the card). The proof is bound to room, hand, both seats, slot, deck commitment, both keys, `H` and `T` (tested), so it cannot be replayed or redirected. A bad hand-over is rejected by every peer and is its sender's signed evidence for a kick; a withheld one stalls the hand (`waiting_on` names the giver). Only the holder can make the first hand-over of a slot, as `H` needs every other seat's share. The giver knows the card it gave away (unavoidable). A hand-over the room did not ask for is checked the same way and can only leak what its sender knows. To open a handed-over card, its last holder publishes a held share of `T`; the original owner's share of the deck card is never published (if it were, the card would become public, which again leaks only what that owner knows).
- **Hand-overs cost** one message per giving seat per task, 164 bytes for one card (tag, count, slot, receiver, 64-byte ciphertext, 96-byte proof); about 183 µs to make and 116 µs to verify one, and about 0.5 µs to compute `H` (release, one core; `cargo test --release -p cipher-cards-dealer-mental hand_over_cost -- --ignored --nocapture`).
- **Decode failure.** With an honest shuffle chain every fully-shared slot decodes to a card. `NotACard` means a forged shuffle proof was accepted (`2^-k`); it is reported as `InvalidMessage` against the sender of the completing message.

## Benchmarks (M2 step 3)
`cargo run --release -p cipher-cards-dealer-mental --example shuffle_bench` on the 8-core Intel Xeon cloud VM used for development (single thread; mean of 3). "Message" is the encoded `MentalMsg::Shuffle`. "10-seat path" is `10 × (prove + verify)`: each seat verifies the previous shuffle, then makes its own. It excludes network and the deal.

| Cards | Rounds | Message | Prove | Verify | 10-seat path |
|---|---|---|---|---|---|
| 52 | 40 | 43 KB | 56 ms | 53 ms | 1.1 s |
| 52 | 64 | 63 KB | 87 ms | 84 ms | 1.7 s |
| 52 | 80 | 65 KB | 108 ms | 104 ms | 2.1 s |
| 52 | 128 | 107 KB | 170 ms | 166 ms | 3.4 s |
| 104 | 40 | 86 KB | 110 ms | 105 ms | 2.1 s |
| 104 | 64 | 138 KB | 172 ms | 167 ms | 3.4 s |
| 104 | 80 | 135 KB | 213 ms | 208 ms | 4.2 s |
| 104 | 128 | 235 KB | 337 ms | 339 ms | 6.8 s |

Cost is linear in cards × rounds: about 25 µs per card per round each for prove and verify (two scalar multiplications with precomputed tables, plus point compression for the transcript). Sizes vary with the number of `Link` rounds (about `k/2`, about 33 bytes per card each). Every peer also verifies every other seat's shuffle, so a peer's total verify work for a 10-seat hand is about 10 × verify. Debug/test builds optimize `curve25519-dalek`, `merlin` and `keccak`, so tests run within about 1.3× of release.

## Benchmarks (M2 step 4): end-to-end shuffle + deal, 10 seats (NFR-5)
`cargo run --release -p cipher-cards-dealer-mental --example deal_bench`, same VM. Ten `MentalDealer`s run key setup, the shuffle chain and Bluff's initial deal (every card dealt privately, round-robin) through `Dealer::handle`. Each call is timed and replayed on a model with one core per peer and an instant network: messages are handled in log order, each when its sender has produced it. "Wall" is when the last peer has all its cards; "per peer" is the busiest peer's CPU time; "deal" is from the shuffled deck to the last card; "log" is the size of all dealer message bodies.

| Cards | Rounds | Wall | Per peer CPU | Shuffled at | Deal | Log (keys / shuffles / shares) |
|---|---|---|---|---|---|---|
| 52 | 40 | 1.14 s | 0.58 s | 1.11 s | 32 ms | 1 KB / 391 KB / 45 KB |
| 52 | 80 | 2.16 s | 1.09 s | 2.13 s | 32 ms | 1 KB / 761 KB / 45 KB |
| 104 | 40 | 2.25 s | 1.15 s | 2.18 s | 63 ms | 1 KB / 737 KB / 91 KB |
| 104 | 80 | 4.29 s | 2.18 s | 4.23 s | 65 ms | 1 KB / 1475 KB / 91 KB |

The shuffle chain is about 97% of the time; it is sequential (each seat proves after verifying its predecessor), so the wall time is about `10 × (prove + verify)` and per-peer CPU is about half of it. The deal is one round of shares (each peer makes 47 shares and verifies 9 × 47 + its own cards) and is cheap. Key setup is negligible.

**NFR-5 verdict.** "Shuffle + deal for 10 players within a few seconds" holds for one deck: 1.1 s at the 40-round floor (Bluff's proposed default) and 2.2 s at the recommended 80. Two decks at 80 rounds (4.3 s) is borderline and slower phones would be 2–4× slower. **Recommendation:** Bayer–Groth is not needed for M2; keep cut-and-choose and revisit it at M4/M5 if poker-like games want ≥ 80 rounds on phones, or two decks. The cheaper speed-ups in [Performance](#performance) come first. Network time is excluded: each shuffle (39–148 KB) crosses the relay once per seat, about 0.4–1.5 MB per peer per hand.

## Benchmarks (M7 PR 6): proof rounds across cores
`cargo run --release -p cipher-cards-dealer-mental --example deal_bench -- [--workers N] 40 80`, same 8-core VM, the step-4 model with `N` proof threads per peer (each `handle` call's wall time is replayed). 4 threads: median of 5 runs; 1 thread: median of 3, unchanged from before the executor hook (main measured 1.44 / 2.73 / 2.84 / 5.43 s on the same VM that day; the step-4 table above is from an earlier, faster VM session).

| Cards | Rounds | Wall, 1 thread | Wall, 4 threads | Per peer, 4 threads | Shuffled at, 4 threads | Deal |
|---|---|---|---|---|---|---|
| 52 | 40 | 1.45 s | 0.49 s | 0.26 s | 0.45 s | 43 ms |
| 52 | 80 | 2.74 s | 0.82 s | 0.42 s | 0.78 s | 44 ms |
| 104 | 40 | 2.85 s | 0.93 s | 0.50 s | 0.85 s | 86 ms |
| 104 | 80 | 5.44 s | 1.60 s | 0.83 s | 1.52 s | 88 ms |

About 3.4× with 4 threads (thread start-up per proof and the sequential transcript absorption are the rest). The deal itself is not parallelized.

**M7 target verdict.** 10 seats, two decks, 80 rounds, 4 threads: **1.60 s** (runs 1.60–1.62 s) against 3.0 s +20% (pass ≤ 3.6 s): **met**, so pipelined verification (M7 PR 7) is not built. One deck is about 3.3× faster, not slower. Slower phones (2–4× per core) would land around 3–6 s for two decks at 80 rounds, still with pipelining and Bayer–Groth in reserve.

## Performance
The M7 timings (10 seats, development VM, network excluded; full tables above):

| Cards | Rounds | Shuffle + deal, 1 thread | Shuffle + deal, 4 threads | Deal only | Shuffle chain share (4 threads) |
|---|---|---|---|---|---|
| 52 | 40 | 1.45 s | 0.49 s | 43 ms | ~91% |
| 52 | 80 | 2.74 s | 0.82 s | 44 ms | ~95% |
| 104 | 40 | 2.85 s | 0.93 s | 86 ms | ~91% |
| 104 | 80 | 5.44 s | 1.60 s | 88 ms | ~95% |

The wall time is the shuffle chain, about `seats × (prove + verify)`, and it grows linearly with cards × rounds. Speed-ups, cheapest first (architecture §6 "Performance"; roadmap order, all before Bayer–Groth):
1. **Proof rounds across CPU cores (built, M7 PR 6).** The `k` rounds of a cut-and-choose proof are independent: each round's shuffle, its commitment bytes and (for the verifier) its recomputation from the opening touch only that round. Prove and verify map the rounds through the `Executor` hook and absorb them into the Fiat–Shamir transcript in round order, so proofs stay byte-identical. The dealer stays pure and sequential by default; `cipher-cards-net` supplies `Workers` through the session. Measured about 3.4× with 4 threads.
2. **Checking earlier proofs while waiting for your turn (pipelining).** Not built: PR 6 met the M7 target. Each seat verifies its predecessor's shuffle and only then proves its own, so every shuffle costs `prove + verify` on the critical path. Instead, the due seat could start proving on the predecessor's output at once and verify that shuffle on another core at the same time, discarding its own proof if the check fails. The chain would approach `seats × prove + verify`, about half. Every shuffle would still be verified by every peer before anything depends on it. This needs a session-side worker and a dealer entry point that proves on an unverified input; `Dealer::verify` already separates checking from applying.
3. **Bayer–Groth** (logarithmic proofs, `2^-128` soundness) only if 1 and 2 are not enough for the target games and devices (open question 1).

The wire format, transcripts and pinned vectors did not change with 1 and would not with 2.

## Decisions (M2 step 1; approved by the user after step 1)
- **Dependencies.**
  - `curve25519-dalek` 4: Ristretto255 group, `default-features = false` with `alloc`, `precomputed-tables` and `zeroize`. Already in the tree through `ed25519-dalek`.
  - `merlin` 3, with `std` off: Fiat–Shamir transcripts, as recommended in architecture §12 and used across the dalek proof ecosystem. It adds only `keccak` and `byteorder`.
  - `zeroize` 1: wipes secrets. Already in the tree.
  - `rand_chacha` 0.10 (seeded per-hand streams) and `postcard`.

  `rand_core` 0.6 is not used directly: `rand_chacha` 0.10 implements `rand_core` 0.10, so the dealer draws raw bytes and never calls `Scalar::random` or merlin's `TranscriptRng`.
- **Per-hand keys** (not per game). The seats can change at a hand boundary (pending seats, removals), and a compromised hand key exposes only that hand.
- **The proof is bound to room, hand, seat and the hand's seats.** A share cannot be replayed for another seat, hand or room. The room id comes from the session, because `dealer` does not depend on `protocol`.
- **The seed is the only randomness.** The dealer stays pure. The RNG key is derived from (seed, room, seat), so an accidentally reused seed still gives distinct keys. Nonces are hedged with the secret key and the transcript.
- **Rejected keys.** The identity public key and an identity joint key are rejected, as is any non-canonical point or scalar.
- **Equivocation is an error.** A seat sending two different shares for one hand is rejected (cheating evidence); identical resends are accepted silently.
- **Wire format.** The body is postcard `MentalMsg` with no separate version byte. The transcript label carries `v1`, and the wire version is the protocol version.
- **Tasks before the deck exists return `DealError::NoHand`.** The `dealer` crate does not change. (Until step 4; tasks are now dealt, see the step-4 decisions.)

## Decisions (M2 step 2; approved by the user after step 2)
- **Card encoding.** Hash-to-group (`from_uniform_bytes` over a merlin challenge) per card index, not small multiples `k·G`. No discrete-log relation between card points is known, so no algebraic shortcut links two cards. Decoding is a 52-entry table lookup (`CardPoints`), which is cheap and needs no discrete log. Card identity, not deck position, picks the point: copies share a point.
- **The initial deck is encrypted under `PK` with public, deterministic randomness** (`r_i` from a transcript over room, hand, `PK`, card count and slot), rather than the "trivial" `r = 0` encryption `(O, M_i)`. Both hide nothing and both are recomputable by anyone. This choice binds the deck to the joint key and room and gives every slot a non-trivial ciphertext, so the shuffles (step 3) can treat every input deck the same way. The cost is two scalar multiplications per card per peer (one hand of 104 cards takes milliseconds).
- **No deck message.** Every peer computes the initial deck itself once the joint key is known, so nothing extra is sent or logged. The first shuffle (step 3) will name the deck it permutes by its `commitment()`.
- **Public verification.** `JointKey::from_shares` and `EncryptedDeck::initial` need only the logged shares, the room id, the hand's seats and its `DeckSpec`. Spectators and replaying peers can check key setup without a dealer.
- **`Ciphertext` and `EncryptedDeck` have no serde yet.** Their byte form (`c1 ‖ c2`) is defined; the shuffle messages (step 3) will carry them.

## Decisions (M2 step 3; approved by the user after step 3)
- **Proof system.** Cut-and-choose first, behind `ShuffleProofSystem` (trait), `ShuffleProofConfig` (the room's choice and parameters) and `ShuffleProof` (wire, tagged by system; append-only). Bayer–Groth is added later as new variants without changing messages or the dealer flow (user decision).
- **Compressed Fiat–Shamir.** Round commitments `F_j` are recomputed by the verifier instead of sent. Challenge-0 rounds open with only their 32-byte seed, because each round shuffles the *input* deck from a seed. This cuts the proof to about a third (no `k·n` commitment ciphertexts) and leaves verification cost unchanged.
- **Rounds: floor 40, default 80, cap 256.** 40 gives `2^-40` soundness and about `2^40` grinding work that must happen during the hand; that is acceptable for low-stakes games such as Bluff. 80 is the recommended default; 128 would cost 3.4 s on the 10-seat critical path for 52 cards. Proposed configuration point (not implemented here, since it changes `core`/`dealer`; for approval):
  - a per-game default: `GameMeta` gets a `shuffle_rounds` hint (Bluff: 40; future hidden-information games, e.g. poker: 80);
  - a host room option: `RoomSettings::shuffle_rounds: Option<u16>`, lobby-only, so it is logged, in the state hash and agreed by all peers;
  - effective value = host option, else game default, else 80; validated against the floor and cap when settings are set;
  - `HandSetup` carries it to every dealer, replacing `MentalDealer::with_shuffle_proof`.

  Built in M2 step 5 (see the step-5 decisions).
- **Turn order.** Ascending seat order, starting when the joint key is complete. Shuffles are chained by deck commitment (`input`), so a stale or reordered shuffle is rejected; only the due seat may shuffle, and once.
- **Own messages are applied when created.** A dealer applies its own shuffle as soon as it makes it, as it already did for its key share, so it can be one message ahead of the log. It rejects any other message in its own name, but possibly with another reason than its peers (e.g. `conflicting shuffle`). Honest sessions never sign a message their dealer did not produce.
- **Randomness.** Shuffle witness and proof randomness come from a separate ChaCha20 stream (`2^32 + hand`), so the key-setup vectors are unchanged. Round seeds are derived from the proof randomness and both deck commitments.
- **`HandVerifier`** holds all public hand state; `MentalDealer` is a `HandVerifier` plus its secret key. `deck()` now means the latest deck; `initial_deck()` is the unshuffled one.
- **Dev profile.** `merlin` and `keccak` are optimized in debug/test builds like `curve25519-dalek` (about 2× faster shuffle tests).

## Decisions (M2 step 4; approved by the user after step 4)
- **Share checks are task-agnostic.** `HandVerifier` checks each share on its own (shuffled deck, slot in deck, proof, no conflict) and stores it; the dealers track tasks with `DealtSlots`. Spectators and replaying peers therefore need no task list to check shares, and shares can arrive in any order.
- **One `SharesMsg` per task per seat**, holding every share the task needs from that seat (Bluff's deal: one message per seat for the whole deck). The shares of an owned card opened later were already published at the deal by everyone but the owner, so an open is a single one-share message from the owner.
- **Share randomness.** Stream `2^33 + hand`, 32 bytes for the whole hand; the hedged nonce makes each share's nonce unique and makes re-creating a share byte-identical.
- **Own shares are applied when created**, like keys and shuffles.
- **One task at a time.** A second task while one runs returns the new `DealError::TaskPending` (dealer crate); the session feeds the front task only when `task()` is `None` and the task plans against `dealt()`.
- **Decode failures are blamed on the sender of the completing message** (only reachable after a forged shuffle proof, `2^-k`).
- **Round count from room settings (step-3 decision 1, approved) is deferred** to its own step: it changes `core` (`GameMeta`, `RoomSettings`, every literal and the pinned state hashes) and `dealer` (`HandSetup`), which this step does not touch. (Built in step 5.)

## Decisions (M2 step 5; approved by the user after step 5)
- **Rounds come only from `HandSetup`.** `with_shuffle_proof` and `shuffle_proof()` are removed; `HandVerifier::new(room, setup)` derives `ShuffleProofConfig::from(setup.shuffle_rounds)`. A room cannot be misconfigured per peer, and a spectator needs nothing beyond the logged room. Breaking API change for callers of both.
- **Bounds live in `core`.** `MIN_ROUNDS`, `DEFAULT_ROUNDS` and `MAX_ROUNDS` are `ShuffleRounds::MIN/DEFAULT/MAX`, so validation happens once, by type, when settings are built or decoded.
- **The report check lives in the dealer** (`Dealer::check_done`); the protocol decides when to ask (`DealerCheck`, see `crates/protocol/CONTEXT.md`). Every app gets the check, not just `tools/sim`.
- **Own unlogged shares are tracked inside `MentalDealer`** (moved from the simulator's outbox). A report that relies on this seat's shares is rejected until those shares are logged, so a peer never accepts a report the log alone does not support. The cost is the session contract: own logged messages must be fed back to `handle`.
- **A dealer without the hand rejects reports** (`no dealer state for this hand`), as the simulator did before: a pending or removed seat does not vouch for cards it cannot check.

## Decisions (M5 step 5a, hand-overs; approved by the user at the M5 close-out)
- The giver knows the card it gave away; this cannot be avoided.
- A hand-over the rules did not ask for is verified like any other: it can only leak what its sender already knows, and it stalls that seat's later tasks.
- Each giving seat sends one `MentalMsg::Transfer` per task, whatever the number of cards.
- `Released` (the giver's) and `Private` (the receiver's) are emitted when the task completes.
- Only the card's current holder can hand it over, because `H` needs every other seat's share.
- A bad proof reuses the share error text ("hand-over: decryption share proof does not verify").

## Known gaps (M2 close-out review, `docs/m2-close-out.md`)
- **Peers not in the hand.** A `MentalDealer` without the current hand rejects its dealer messages (`NoHand` / `WrongHand`) and reports (`no dealer state for this hand`). A pending seat (or a removed seat still following the room) would therefore fall out of agreement. Approved fix (built with `session`, M3): the session checks such hands with a public `HandVerifier` built from the log (see `crates/dealer/CONTEXT.md`, session contract step 5).
- **Stalling** needs a session dealer deadline and a co-signed `Kick` (M3); see "Withholding" above. Built in M3 step 2: `waiting_on` names the seats due, `cipher-cards-session` times them and kicks after the room's `stall_timeout` (M3 step 3) with a majority of the other voters.
- **Message size.** A dealer body is bounded only by its envelope, and nothing caps the size of an envelope yet, so a peer can make every other peer receive, store and start decoding an oversized body before it is rejected. `net` must cap message size (M3). The largest legitimate body is a 104-card shuffle at 256 rounds, roughly 0.5 MB (twice the 128-round size measured above).

## Invariants
- A handed-over card is learned only by its new holder (and was known to the giver); its holder's share of the deck card is never published, and only the holder can open it (held share).
- A private card is learned only by its recipient: no other seat sees the recipient's decryption share before the card is opened, and `Private` is emitted only for the dealer's own seat (tested here and end to end in `tools/sim`).
- Every decryption share is verified by every dealer (and by any `HandVerifier`) before it counts; a conflicting share from the same seat is rejected. All dealers agree on which shares are in and on every public card.
- A secret key never leaves its dealer: it is not serializable, cloneable or printable, and it is wiped on drop. The derived RNG key is wiped on drop too.
- Every key share is verified by every dealer before it counts. A rejected message changes nothing.
- All dealers with the same verified shares compute the same joint key, equal to `(Σ sk_i)·G`, and the same initial deck, which decrypts with `Σ sk_i` to the canonical deck in slot order (tested).
- Every shuffle is verified by every dealer (and by any `HandVerifier`) before it counts; all of them hold the same shuffle chain and latest deck, which decrypts to exactly the hand's cards (tested, including property tests). A shuffle witness never leaves its dealer and is wiped on drop.
- Deterministic: the same seed, room, seat and hand give the same share; the same room, joint key and deck spec give the same initial deck (pinned).
- No I/O, clock, threads or OS randomness; integer and group arithmetic only.

## Planned public API
- Optional parallel-rounds executor hook for prove and verify ([Performance](#performance) item 1).
- Proving on an unverified predecessor shuffle for session pipelining ([Performance](#performance) item 2).
- Bayer–Groth shuffle proof as a second `ShuffleProofSystem`, only if the two speed-ups above are not enough (not for M2).

## Invariants (target)
- One honest shuffler ⇒ deck order unknown to everyone (holds for the implemented shuffle, given a sound proof).
- Secret keys never leave the device and are never backed up (holds in this crate; the session must keep it).
- Shuffle + deal for 10 players within a few seconds (NFR-5): holds for one deck on one core, and for two decks at 80 rounds with 4 proof threads (1.60 s; M7 target met; benchmarks above).

## Tests
- `tests.rs` (key setup) covers:
  - joint-key agreement among 4 dealers and `PK = (Σ sk_i)·G`;
  - the joint key appearing only once every share has arrived;
  - fresh keys per hand, room, seat and seed;
  - the pinned vectors and the hand-built transcript check;
  - proof binding to every context field;
  - malformed keys, scalars and proofs, including a rogue key;
  - every bad message rejected with no state change (replay as another seat, swapped proof, another room or hand, identity key, undecodable or trailing bytes, unknown seat);
  - resends accepted and equivocation rejected;
  - `NoHand` for messages and tasks before the hand's `Shuffle`; a task taken once the hand exists and `TaskPending` for a second one; an outsider seat; a new hand replacing the old one;
  - use as `Box<dyn Dealer>`;
  - `Debug` hiding secrets.
- `deck_tests.rs` (card encoding and the initial deck) covers:
  - 52 distinct, non-identity card points that decode back;
  - every dealer building the same deck (52 and 104 cards), recomputable with `initial` / `is_initial`, decrypting with `Σ sk_i` to the canonical card at every slot, with distinct randomness per slot;
  - binding to room, hand (via the hand's joint key) and deck spec;
  - ciphertext byte round trips and invalid points;
  - pinned vectors and the hand-built card-map, deck and commitment transcripts;
  - the public verifier `JointKey::from_shares` (agreement with the dealers; missing, extra and swapped shares; another room or hand; another seat set);
  - `Debug` showing only the deck commitment.
- `shuffle_tests.rs` (the shuffle) covers:
  - honest shuffles of 52 and 104 cards: same cards, permuted, every ciphertext fresh, proof verifies (both opening kinds used), other randomness gives another valid proof;
  - (M7 PR 6) the same proof bytes and verdict with `Sequential` and 1, 2 and 8 worker threads, including a proof broken in two rounds (the first round's error everywhere) and a non-canonical scalar;
  - binding to every statement field (room, hand, seat, seats, key, input) and to the output (swapped, re-randomized or replaced card);
  - every malformed opening (forged seed, wrong kind, swapped indices, changed scalar, duplicate or out-of-range index, short permutation or scalars, non-canonical scalar, missing round, other round count) and a short output deck;
  - round bounds, defaults and decoding; a proof with other rounds rejected, even when relabelled;
  - **grinding**: a forger finds an accepted proof for a non-shuffle at 4 rounds and gets nowhere at 40;
  - hand-built expansion and proof transcripts; ciphertext serde; pinned vectors;
  - dealers shuffling in seat order with chained commitments, agreeing, and a public `HandVerifier` replay (twice);
  - bad shuffles rejected with no state change (before key setup, out of turn, conflicting, wrong input, tampered output, dropped card, forged openings, 80 rounds in a 40-round room, undecodable point), resends harmless, the honest shuffle still accepted;
  - determinism and freshness per hand; `Debug` hiding the witness;
  - a dealer re-seats only before its first hand (M4 step 4b);
  - the round bounds equal core's `ShuffleRounds`; dealers shuffling and verifying with the rounds of their `HandSetup` (48), and a dealer set up with other rounds rejecting that shuffle.
- `share_tests.rs` (the deal) covers:
  - shares verifying and combining to the card; proofs bound to every context field (room, hand, seat, slot, deck, key, ciphertext), a share relabelled to another slot; malformed shares (invalid point, another slot's share, the identity, non-canonical scalars, flipped proof bytes, a swapped proof); determinism and hedging; the hand-built transcript;
  - a private deal reaching only its recipient: one share message per seat with every slot except its own private ones, each seat's `Private` outputs exactly its own cards, `Done` the public card, nobody able to `open` a private card (`MissingShares` names only the owner), and a public `HandVerifier` replay with the share messages in log or reversed order agreeing;
  - owned cards opening with only the owner's share (one card, a showdown, then a later public deal); `AlreadyPublic`, `NotDealt` and `AlreadyDealt` tasks;
  - a task given before the shuffle being dealt by the call that completes it;
  - bad share messages rejected with no state change (before the shuffle, empty, duplicate slot, outside the deck, bad proof, moved to another slot, another seat's share, not a point), the honest message accepted, a resend harmless, another proof for the same share rejected as conflicting;
  - determinism and a `Debug` that shows no card; pinned vectors;
  - `check_done`: reports rejected before the task's shares exist, while own shares are not yet logged, with wrong cards and for another hand; accepted once the logged shares open to exactly the reported cards (the deal; then an owned card opened by its owner, which the owner accepts only once its own share comes back from the log); own logged messages handled as no-ops;
  - `waiting_on` along a whole 3-seat hand in log order: all three seats, then the two without key shares, then seat 2's key, then each shuffler in turn, then the seats whose deal shares are missing (each sender leaves the set with its message); empty once dealt and without a task; a reveal of an owned card waits on its owner only, of an undealt slot on every seat.
- `pick_tests.rs` (M5): every seat agreeing on one candidate with its card after one message each, and a spectator `HandVerifier` checking the report from the log (a wrong candidate rejected); picks moving with the pick number and repeating byte for byte; bad pick shares rejected (another seat's, another pick number or candidate order, a swapped share, no candidates, a conflicting share after the first); `check_done` rejecting a pick until the own share is logged, and `waiting_on` / `MissingPickShares` naming the seats still due; only public, distinct slots can be candidates (`NotPublic`).
- `handover_tests.rs` (M5 step 5a): a card handed over reaching only the receiver (the giver releases it, a third seat and a spectator `HandVerifier` cannot open it, the report is empty and accepted); a card handed on and opened by its last holder; several seats handing over in one task; proofs bound to every context field and rejecting tampering; bad hand-overs (not held, to self or an outsider, duplicated, before the shuffle, forged) rejected without changing state; `waiting_on` and `check_done` following the hand-over; an ignored cost benchmark (`hand_over_cost`).
- `executor.rs`: results stay in index order and each job runs once with sequential, 1- and 3-thread executors and one that skips jobs (run inline instead).
- Every test above runs its dealers and verifiers on the 4-thread test executor (the crate-internal default under `cfg(test)`); the `prove` / `verify` calls on `CutAndChoose` cover the sequential path.
- `props.rs` (`proptest`): 2–10 seats with random seeds, room and hand always agree on `Σ pk_i` and on the initial deck (which `is_initial` confirms), and completing the key makes exactly seat 0's shuffle due (32 cases). A share with any byte flipped is rejected by every receiver without changing its state; the genuine share is still accepted afterwards (32 cases). 2–4 seats with 52 or 104 cards run whole shuffles: every dealer ends with the same deck holding exactly the hand's cards (8 cases). 2–4 seats deal random private and public targets, given before or after the shuffle, then open random owned cards: each card reaches exactly its owner, `Done` matches the truth and a public verifier agrees (8 cases).
- End-to-end through signed, logged dealer messages: `tools/sim` (mental mode: key setup, shuffles and the whole Bluff hand dealt and played; cards only to their owners; bad shuffles, bad shares and false reports; hand-overs over a test game with privacy checks, bad and withheld hand-overs leading to kicks) and `crates/protocol` (dealer-message rules).

## Dependencies
`cipher-cards-core`, `cipher-cards-dealer`, `curve25519-dalek`, `merlin`, `zeroize`, `rand_chacha`, `postcard`, `serde`, `thiserror`. Dev: `proptest`. No new dependencies in steps 2–5, for picks, for hand-overs or for the executor hook (M7 PR 6: `std` only).
