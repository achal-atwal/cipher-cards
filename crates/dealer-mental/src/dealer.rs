//! [`MentalDealer`]: one peer's mental-poker dealer behind the [`Dealer`] trait.

use std::fmt;

use std::collections::BTreeSet;
use std::sync::Arc;

use cipher_cards_core::{DealerTask, Revealed, Seat, SeatSet, SlotId};
use cipher_cards_dealer::{
    DealError, DealOp, Dealer, DealerInput, DealerMsg, DealerOutput, DealtSlots, HandSetup,
};
use merlin::Transcript;
use rand_chacha::rand_core::{Rng, SeedableRng};
use rand_chacha::ChaCha20Rng;
use zeroize::Zeroize;

use crate::executor::default_executor;
use crate::verifier::Update;
use crate::{
    CardPoints, EncryptedDeck, Executor, HandVerifier, JointKey, KeyShare, MentalMsg, OpenError,
    SecretKey, SharesMsg, ShuffleMsg, ShuffleWitness, TransferMsg, TRANSCRIPT_LABEL,
};

/// Offset of the shuffle streams: hand `n` shuffles from ChaCha20 stream `SHUFFLE_STREAM | n`,
/// disjoint from its key-setup stream `n`.
const SHUFFLE_STREAM: u64 = 1 << 32;

/// Offset of the deal streams: hand `n`'s decryption-share proofs draw from ChaCha20 stream
/// `DEAL_STREAM | n`.
const DEAL_STREAM: u64 = 2 << 32;

/// One peer's mental-poker dealer. Every seated peer runs one; together they deal without a
/// trusted party.
///
/// On [`DealerInput::Shuffle`] the dealer draws a fresh secret key for the hand and emits
/// its [`KeyShare`] as a [`DealerOutput::Send`]. Every other message arrives as
/// [`DealerInput::Message`] and is checked by the dealer's [`HandVerifier`]. Once all key
/// shares are verified the hand has its [`JointKey`] and initial [`EncryptedDeck`]; then each
/// seat in ascending order shuffles the latest deck and publishes a [`ShuffleMsg`] with a
/// proof. When this seat's turn comes, the call that made it due returns the shuffle as a
/// [`DealerOutput::Send`].
///
/// A [`DealerInput::Task`] (validated with [`DealtSlots`]) is dealt with decryption shares
/// once the deck is shuffled: the dealer publishes, in one [`SharesMsg`] per task, its share
/// of every slot the task needs from it — every slot except those dealt privately to this
/// seat. When every share the task needs is in, it emits [`DealerOutput::Private`] for each
/// card dealt to this seat (adding its own share locally, so only it learns the card) and
/// [`DealerOutput::Done`] with the task's public cards. A task may arrive before the
/// shuffle completes; its shares follow from the call that completes it.
///
/// Pure and deterministic: all randomness comes from the caller's 32-byte seed (the session
/// draws it from the OS CSPRNG, fresh per room). The ChaCha20 key is derived from the seed,
/// room and seat; hand `n` uses stream `n` for its key, stream `2^32 + n` for its shuffle
/// and stream `2^33 + n` for its decryption-share proofs, so seed, room, seat and hand
/// number fix all three regardless of earlier hands.
pub struct MentalDealer {
    seat: Seat,
    room: [u8; 32],
    rng_key: [u8; 32],
    hand: Option<OwnHand>,
    /// Runs the rounds of this seat's shuffle proofs and of the shuffles it checks.
    executor: Arc<dyn Executor>,
}

struct OwnHand {
    state: HandState,
    secret: SecretKey,
}

/// The public part of a hand, cloned and replaced as a whole so a failed input changes
/// nothing.
#[derive(Clone)]
struct HandState {
    verifier: HandVerifier,
    dealt: DealtSlots,
    task: Option<RunningTask>,
    /// This seat's share messages not yet seen back from the log, with their slots. The
    /// dealer applies its own messages when it makes them, so it is ahead of the log until
    /// the session passes them back; [`Dealer::check_done`] must not count them.
    unlogged: Vec<(Vec<u8>, BTreeSet<SlotId>)>,
}

#[derive(Clone)]
struct RunningTask {
    task: DealerTask,
    ops: Vec<DealOp>,
}

/// Whether `seat` must publish its share of `op`'s slot: everyone except the recipient of a
/// private card. Pick candidates are public already and take no decryption share, a
/// transfer takes a hand-over instead, and a handed-over card is opened by its holder's
/// share of its held ciphertext.
fn shares_in(op: &DealOp, seat: Seat, verifier: &HandVerifier) -> bool {
    match *op {
        DealOp::DealPrivate { to, .. } => to != seat,
        DealOp::RevealPublic { .. } => true,
        DealOp::OpenOwned { slot, .. } => verifier.holder(slot).is_none(),
        DealOp::Candidate { .. } | DealOp::Transfer(_) => false,
    }
}

impl MentalDealer {
    /// The dealer of `seat` in the room identified by `room` (the protocol room id), with
    /// randomness from `seed`. `seed` must be secret, uniformly random and never reused for
    /// another room. Each hand's shuffle proof rounds come from its
    /// [`HandSetup::shuffle_rounds`].
    pub fn new(seat: Seat, room: [u8; 32], mut seed: [u8; 32]) -> Self {
        // Keying ChaCha20 with (seed, room, seat) keeps keys distinct across rooms even if a
        // session reuses a seed.
        let mut kdf = Transcript::new(TRANSCRIPT_LABEL);
        kdf.append_message(b"kdf", b"dealer rng");
        kdf.append_message(b"room", &room);
        kdf.append_u64(b"seat", u64::from(seat.index()));
        kdf.append_message(b"seed", &seed);
        seed.zeroize();
        let mut key = [0u8; 32];
        kdf.challenge_bytes(b"chacha20 key", &mut key);
        MentalDealer {
            seat,
            room,
            rng_key: key,
            hand: None,
            executor: default_executor(),
        }
    }

    /// Runs shuffle proof rounds (this seat's proofs, and the checks of every other seat's)
    /// through `executor` from now on, the current hand included. The default is
    /// [`Sequential`](crate::Sequential); proofs and verdicts are the same with any executor.
    pub fn set_executor(&mut self, executor: Arc<dyn Executor>) {
        if let Some(hand) = &mut self.hand {
            hand.state.verifier.set_executor(Arc::clone(&executor));
        }
        self.executor = executor;
    }

    /// Seat this dealer belongs to.
    pub fn seat(&self) -> Seat {
        self.seat
    }

    /// Moves the dealer to `seat` (its player swapped seats in the lobby). Only before
    /// its first hand: returns `false` and changes nothing once a hand has started. The
    /// randomness keeps the old seat in its derivation, which only separates dealers.
    pub fn reseat(&mut self, seat: Seat) -> bool {
        if self.hand.is_some() {
            return false;
        }
        self.seat = seat;
        true
    }

    /// The current hand's public state.
    pub fn verifier(&self) -> Option<&HandVerifier> {
        self.hand.as_ref().map(|h| &h.state.verifier)
    }

    /// Hand number of the current hand.
    pub fn hand(&self) -> Option<u32> {
        self.verifier().map(|v| v.setup().hand)
    }

    /// This seat's key share for the current hand.
    pub fn key_share(&self) -> Option<&KeyShare> {
        self.verifier().and_then(|v| v.key_share(self.seat))
    }

    /// Seats whose key share has not arrived yet (empty once the joint key is known).
    pub fn pending(&self) -> SeatSet {
        self.verifier()
            .map_or_else(SeatSet::new, HandVerifier::pending_keys)
    }

    /// The hand's joint key, once every seat's share is verified.
    pub fn joint_key(&self) -> Option<&JointKey> {
        self.verifier().and_then(HandVerifier::joint_key)
    }

    /// The hand's initial deck, encrypted under the joint key (same on every peer).
    pub fn initial_deck(&self) -> Option<&EncryptedDeck> {
        self.verifier().and_then(HandVerifier::initial_deck)
    }

    /// The latest deck: the last verified shuffle's output, or the initial deck.
    pub fn deck(&self) -> Option<&EncryptedDeck> {
        self.verifier().and_then(HandVerifier::deck)
    }

    /// The task in progress: received, its [`DealerOutput::Done`] not yet emitted.
    pub fn task(&self) -> Option<&DealerTask> {
        self.hand
            .as_ref()
            .and_then(|h| h.state.task.as_ref())
            .map(|t| &t.task)
    }

    /// The slots dealt by finished tasks of the current hand. A session passes the room's
    /// front task only if no task is in progress and it plans against these
    /// ([`DealtSlots::plan`]); a task already finished fails to plan.
    pub fn dealt(&self) -> Option<&DealtSlots> {
        self.hand.as_ref().map(|h| &h.state.dealt)
    }

    /// Draws the hand's secret key and the proof randomness from the hand's ChaCha20 stream.
    fn key_setup(&self, setup: HandSetup) -> Result<(OwnHand, DealerMsg), DealError> {
        if !setup.seats.contains(self.seat) {
            return Err(DealError::UnknownSeat(self.seat));
        }
        let mut rng = ChaCha20Rng::from_seed(self.rng_key);
        rng.set_stream(u64::from(setup.hand));
        let mut wide = [0u8; 64];
        let secret = loop {
            rng.fill_bytes(&mut wide);
            if let Some(secret) = SecretKey::from_uniform_bytes(&wide) {
                break secret;
            }
        };
        wide.zeroize();
        let mut randomness = [0u8; 32];
        rng.fill_bytes(&mut randomness);
        let dealt = DealtSlots::new(setup.clone());
        let mut verifier = HandVerifier::new(self.room, setup);
        verifier.set_executor(Arc::clone(&self.executor));
        let share = secret.prove(&verifier.key_context(self.seat), &randomness);
        randomness.zeroize();
        let msg = MentalMsg::KeyShare(share).to_dealer_msg(self.seat, verifier.setup().hand)?;
        verifier.receive(self.seat, &msg)?;
        let state = HandState {
            verifier,
            dealt,
            task: None,
            unlogged: Vec::new(),
        };
        Ok((OwnHand { state, secret }, msg))
    }

    /// If this seat's shuffle is due in `verifier`, shuffles the latest deck with randomness
    /// from the hand's shuffle stream, applies it and returns the message to publish.
    fn shuffle_if_due(&self, verifier: &mut HandVerifier) -> Result<Option<DealerMsg>, DealError> {
        if verifier.next_shuffler() != Some(self.seat) {
            return Ok(None);
        }
        let (Some(joint), Some(input)) = (verifier.joint_key(), verifier.deck()) else {
            return Ok(None);
        };
        let hand = verifier.setup().hand;
        let mut rng = ChaCha20Rng::from_seed(self.rng_key);
        rng.set_stream(SHUFFLE_STREAM | u64::from(hand));
        let mut seed = [0u8; 32];
        rng.fill_bytes(&mut seed);
        let mut randomness = [0u8; 32];
        rng.fill_bytes(&mut randomness);
        let witness = ShuffleWitness::from_seed(&seed, input.len());
        seed.zeroize();
        let output = witness.apply(joint.public(), input);
        let proof = verifier.proof_config().prove_with(
            &verifier.statement(self.seat, joint, input, &output),
            &witness,
            &randomness,
            &*self.executor,
        );
        randomness.zeroize();
        let shuffle = ShuffleMsg {
            input: input.commitment(),
            output: output.ciphertexts().to_vec(),
            proof,
        };
        let msg = MentalMsg::Shuffle(shuffle.clone()).to_dealer_msg(self.seat, hand)?;
        verifier.apply(Update::Shuffle {
            seat: self.seat,
            msg: Box::new(shuffle),
            output,
        });
        Ok(Some(msg))
    }

    /// Advances the running task once the deck is shuffled: publishes (and applies) this
    /// seat's missing shares, then, if every share the task needs is in, finishes it. A card
    /// that does not decrypt is blamed on `blame` (the sender of the message being handled).
    fn progress(
        &self,
        state: &mut HandState,
        secret: &SecretKey,
        blame: Seat,
    ) -> Result<Vec<DealerOutput>, DealError> {
        let mut out = Vec::new();
        let Some(running) = state.task.as_ref() else {
            return Ok(out);
        };
        let verifier = &mut state.verifier;
        if !verifier.is_shuffled() {
            return Ok(out);
        }
        let hand = verifier.setup().hand;
        let mut randomness = self.share_randomness(hand);
        let mut shares = Vec::new();
        for op in running
            .ops
            .iter()
            .filter(|op| shares_in(op, self.seat, verifier))
        {
            let slot = op.slot();
            if verifier.share(slot, self.seat).is_some() {
                continue;
            }
            let context = verifier
                .share_context(self.seat, slot)
                .ok_or(DealError::NotDealt(slot))?;
            let share = secret.decryption_share(&context, &randomness);
            let point = secret.local_share(context.ciphertext);
            shares.push((share, point));
        }
        let mut pick_msg = None;
        if let DealerTask::Pick { pick, slots } = &running.task {
            if verifier.pick_share(*pick, slots, self.seat).is_none() {
                let context = verifier
                    .pick_context(self.seat, *pick, slots)
                    .ok_or(DealError::NoHand)?;
                let msg = secret.pick_share(&context, &randomness);
                let point = secret.pick_point(&context);
                pick_msg = Some((msg, point));
            }
        }
        let mut held_shares = Vec::new();
        let mut handovers = Vec::new();
        for op in &running.ops {
            match *op {
                DealOp::OpenOwned { slot, owner }
                    if owner == self.seat
                        && verifier.holder(slot) == Some(self.seat)
                        && verifier.held_share(slot).is_none() =>
                {
                    let context = verifier
                        .held_share_context(self.seat, slot)
                        .ok_or(DealError::NotDealt(slot))?;
                    let share = secret.decryption_share(&context, &randomness);
                    let point = secret.local_share(context.ciphertext);
                    held_shares.push((share, point));
                }
                DealOp::Transfer(t) if t.from == self.seat && !verifier.is_handed(&t) => {
                    let held = verifier
                        .held(self.seat, t.slot)
                        .map_err(|_| DealError::NotDealt(t.slot))?;
                    let context = verifier
                        .handover_context(self.seat, t.to, t.slot, &held)
                        .ok_or(DealError::NotDealt(t.slot))?;
                    handovers.push(secret.hand_over(&context, &randomness));
                }
                _ => {}
            }
        }
        randomness.zeroize();
        if let Some((pick, point)) = pick_msg {
            let msg = MentalMsg::Pick(pick.clone()).to_dealer_msg(self.seat, hand)?;
            let slots = pick.slots.iter().copied().collect();
            state.unlogged.push((msg.body.clone(), slots));
            out.push(DealerOutput::Send(msg));
            verifier.apply(Update::Pick {
                seat: self.seat,
                msg: Box::new(pick),
                point,
            });
        }
        if !shares.is_empty() {
            let msg = SharesMsg {
                shares: shares.iter().map(|(share, _)| share.clone()).collect(),
            };
            let msg = MentalMsg::Shares(msg).to_dealer_msg(self.seat, hand)?;
            let slots = shares.iter().map(|(share, _)| share.slot).collect();
            state.unlogged.push((msg.body.clone(), slots));
            out.push(DealerOutput::Send(msg));
            verifier.apply(Update::Shares {
                seat: self.seat,
                shares,
            });
        }
        if !held_shares.is_empty() {
            let msg = SharesMsg {
                shares: held_shares.iter().map(|(share, _)| share.clone()).collect(),
            };
            let msg = MentalMsg::HeldShares(msg).to_dealer_msg(self.seat, hand)?;
            let slots = held_shares.iter().map(|(share, _)| share.slot).collect();
            state.unlogged.push((msg.body.clone(), slots));
            out.push(DealerOutput::Send(msg));
            verifier.apply(Update::HeldShares {
                shares: held_shares,
            });
        }
        if !handovers.is_empty() {
            let msg = TransferMsg {
                handovers: handovers.clone(),
            };
            let msg = MentalMsg::Transfer(msg).to_dealer_msg(self.seat, hand)?;
            let slots = handovers.iter().map(|h| h.slot).collect();
            state.unlogged.push((msg.body.clone(), slots));
            out.push(DealerOutput::Send(msg));
            verifier.apply(Update::Transfer {
                seat: self.seat,
                handovers,
            });
        }

        let not_a_card = |e: OpenError| DealError::InvalidMessage {
            seat: blame,
            reason: e.to_string(),
        };
        let revealed = match verifier.reveal(&running.task) {
            Ok(revealed) => revealed,
            Err(
                OpenError::MissingShares { .. }
                | OpenError::MissingPickShares { .. }
                | OpenError::MissingTransfer { .. },
            ) => return Ok(out),
            Err(e) => return Err(not_a_card(e)),
        };
        let points = CardPoints::new();
        for op in &running.ops {
            let DealOp::Transfer(t) = *op else {
                continue;
            };
            if t.from == self.seat {
                out.push(DealerOutput::Released {
                    seat: self.seat,
                    slot: t.slot,
                });
            } else if t.to == self.seat {
                let (_, handover) = verifier
                    .handovers(t.slot)
                    .last()
                    .ok_or(DealError::NotDealt(t.slot))?;
                let point = secret.decrypt(&handover.ciphertext);
                let card = points
                    .card(&point)
                    .ok_or_else(|| not_a_card(OpenError::NotACard(t.slot)))?;
                out.push(DealerOutput::Private {
                    seat: self.seat,
                    slot: t.slot,
                    card,
                });
            }
        }
        for op in &running.ops {
            let DealOp::DealPrivate { slot, to } = *op else {
                continue;
            };
            if to != self.seat {
                continue;
            }
            let ciphertext = verifier
                .deck()
                .and_then(|deck| deck.get(slot))
                .ok_or(DealError::NotDealt(slot))?;
            let point = verifier.unmask(slot, Some(self.seat)).map_err(not_a_card)?
                - secret.local_share(ciphertext);
            let card = points
                .card(&point)
                .ok_or_else(|| not_a_card(OpenError::NotACard(slot)))?;
            out.push(DealerOutput::Private {
                seat: self.seat,
                slot,
                card,
            });
        }
        out.push(DealerOutput::Done(revealed));
        state.dealt.apply(&running.ops);
        state.task = None;
        Ok(out)
    }

    /// The 32 bytes of proof randomness for hand `hand`'s decryption shares. The same for
    /// every share of the hand: the hedged nonce also absorbs the secret key and the
    /// share's whole context, so every share gets its own nonce and a share made twice is
    /// byte-identical.
    fn share_randomness(&self, hand: u32) -> [u8; 32] {
        let mut rng = ChaCha20Rng::from_seed(self.rng_key);
        rng.set_stream(DEAL_STREAM | u64::from(hand));
        let mut randomness = [0u8; 32];
        rng.fill_bytes(&mut randomness);
        randomness
    }
}

impl Dealer for MentalDealer {
    fn handle(&mut self, input: DealerInput) -> Result<Vec<DealerOutput>, DealError> {
        match input {
            DealerInput::Shuffle(setup) => {
                let (mut hand, msg) = self.key_setup(setup)?;
                let mut out = vec![DealerOutput::Send(msg)];
                out.extend(
                    self.shuffle_if_due(&mut hand.state.verifier)?
                        .map(DealerOutput::Send),
                );
                self.hand = Some(hand);
                Ok(out)
            }
            DealerInput::Task(task) => {
                let hand = self.hand.as_ref().ok_or(DealError::NoHand)?;
                if hand.state.task.is_some() {
                    return Err(DealError::TaskPending);
                }
                let ops = hand.state.dealt.plan(&task)?;
                let mut state = hand.state.clone();
                state.task = Some(RunningTask { task, ops });
                let out = self.progress(&mut state, &hand.secret, self.seat)?;
                if let Some(hand) = self.hand.as_mut() {
                    hand.state = state;
                }
                Ok(out)
            }
            DealerInput::Message { from, msg } => {
                let hand = self.hand.as_ref().ok_or(DealError::NoHand)?;
                let update = hand.state.verifier.check(from, &msg)?;
                let logged_own = from == self.seat
                    && hand
                        .state
                        .unlogged
                        .iter()
                        .any(|(body, _)| *body == msg.body);
                if update.is_none() && !logged_own {
                    return Ok(Vec::new());
                }
                let mut state = hand.state.clone();
                state
                    .unlogged
                    .retain(|(body, _)| !logged_own || *body != msg.body);
                let mut out = Vec::new();
                if let Some(update) = update {
                    state.verifier.apply(update);
                    out.extend(
                        self.shuffle_if_due(&mut state.verifier)?
                            .map(DealerOutput::Send),
                    );
                    out.extend(self.progress(&mut state, &hand.secret, from)?);
                }
                if let Some(hand) = self.hand.as_mut() {
                    hand.state = state;
                }
                Ok(out)
            }
        }
    }

    fn verify(&self, from: Seat, msg: &DealerMsg) -> Result<(), DealError> {
        self.hand
            .as_ref()
            .ok_or(DealError::NoHand)?
            .state
            .verifier
            .verify(from, msg)
    }

    /// Accepts a report for this dealer's hand `hand` only if every share `task` needs is
    /// logged and `cards` are exactly what they open ([`HandVerifier::reveal`]). Own shares
    /// not yet passed back from the log do not count.
    fn check_done(&self, hand: u32, task: &DealerTask, cards: &Revealed) -> Result<(), DealError> {
        let reject = |reason: String| Err(DealError::BadReport(reason));
        let Some(own) = self
            .hand
            .as_ref()
            .filter(|h| h.state.verifier.setup().hand == hand)
        else {
            return reject("no dealer state for this hand".into());
        };
        let slots: BTreeSet<SlotId> = match task {
            DealerTask::Deal(steps) => steps.iter().map(|s| s.slot).collect(),
            DealerTask::Reveal(slots) | DealerTask::Pick { slots, .. } => {
                slots.iter().copied().collect()
            }
            DealerTask::Transfer(moves) => moves.iter().map(|t| t.slot).collect(),
        };
        if own
            .state
            .unlogged
            .iter()
            .any(|(_, mine)| !mine.is_disjoint(&slots))
        {
            return reject("task not dealt yet: own decryption shares not logged".into());
        }
        own.state.verifier.check_report(task, cards)
    }
}

impl Drop for MentalDealer {
    fn drop(&mut self) {
        self.rng_key.zeroize();
    }
}

impl fmt::Debug for MentalDealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MentalDealer")
            .field("seat", &self.seat)
            .field("hand", &self.hand())
            .field("pending", &self.pending())
            .field("joint", &self.joint_key().map(JointKey::public))
            .field("deck", &self.deck())
            .field("task", &self.task())
            .field("proof", &self.verifier().map(HandVerifier::proof_config))
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
impl MentalDealer {
    pub(crate) fn secret(&self) -> Option<&SecretKey> {
        self.hand.as_ref().map(|h| &h.secret)
    }
}
