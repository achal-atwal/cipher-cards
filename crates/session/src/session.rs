//! [`Session`]: one peer's room copy, dealer and private hand.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use cipher_cards_core::{
    Card, DealerTask, GamePlugin, LogEntry, Phase, PrivateHand, Revealed, Room, RoomError, Seat,
    SeatSet, SlotId,
};
use cipher_cards_dealer::{Dealer, DealerInput, DealerMsg, DealerOutput, HandSetup};
use cipher_cards_dealer_mental::{Executor, HandVerifier, MentalDealer, Sequential};
use cipher_cards_protocol::{
    DealerCheck, HandoverMotion, KickMotion, KickReason, ProtocolError, Quorum, Replica,
    RoomGenesis, RoomInput, Signature, SignedCheckpoint, SignedEnvelope, SigningKey, TimeoutMotion,
    VerifyingKey,
};

use crate::{DealerSeed, SessionError};

/// Who deals the room's cards.
#[derive(Debug)]
pub enum DealerMode {
    /// A central dealer outside the peers (the insecure test dealer, or a future neutral
    /// dealer server): private cards arrive through [`Session::receive_private`] and dealer
    /// traffic and reports are trusted.
    Trusted,
    /// Every seated peer runs a [`MentalDealer`] seeded with this; nobody else sees a card
    /// before its owner, and every peer checks every dealer message and report.
    Mental(DealerSeed),
}

/// One peer of one room: its session key, its verified copy of the room, its dealer and its
/// private hand. Feed it every sequenced envelope ([`receive`](Self::receive)); submit what
/// it asks for ([`take_dealer_message`](Self::take_dealer_message),
/// [`take_report`](Self::take_report)) signed with [`sign`](Self::sign).
///
/// With [`DealerMode::Mental`]:
/// - every dealer message is checked and applied by the seat's [`MentalDealer`] inside the
///   replica's check, so a rejection changes neither; outputs that become due go to the
///   outbox, the seat's own cards to its hand;
/// - every `DealerDone` is checked against the logged decryption shares;
/// - when a hand the seat plays in starts, the dealer starts key setup; the room's front
///   task is passed to it once; its own messages come back through the log;
/// - for a hand the seat is not in (a pending seat, or a removed seat still following the
///   room) the same checks run on a public [`HandVerifier`] rebuilt from the log.
pub struct Session {
    key: SigningKey,
    replica: Replica,
    /// `Some` with [`DealerMode::Mental`]; kept across [`resync`](Self::resync), like the
    /// hand secrets it holds.
    dealer: Option<MentalDealer>,
    /// The current hand's public dealer state, while the seat is not in the hand.
    public: Option<HandVerifier>,
    /// Runs shuffle proof rounds for the dealer and the public verifiers.
    executor: Arc<dyn Executor>,
    out: Outputs,
    /// Per seat, a dealer message it signed that this session's dealer check rejected, or a
    /// game action it signed that the rules rejected at its log position, with its hand:
    /// evidence for a kick.
    evidence: BTreeMap<Seat, (u32, SignedEnvelope)>,
    /// The dealing stage in progress and when [`dealer_wait`](Self::dealer_wait) first saw it.
    wait: Option<(Stage, Duration)>,
    /// Own dealer messages taken for submission and not yet seen back in the log.
    sent: Vec<DealerMsg>,
    /// Per disconnected seat, when [`observe`](Self::observe) first saw it disconnected.
    gone: BTreeMap<Seat, Duration>,
}

/// What the current hand's dealing is waiting for ([`Session::dealer_wait`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DealerWait {
    /// The hand.
    pub hand: u32,
    /// The seats whose dealer messages are due (never empty).
    pub seats: SeatSet,
    /// How long they have been due, by the caller's clock.
    pub waited: Duration,
    /// The stall deadline: the room's
    /// [`stall_timeout`](cipher_cards_core::RoomSettings::stall_timeout).
    pub deadline: Duration,
}

/// How long a disconnected seat has been gone ([`Session::rejoin_waits`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejoinWait {
    /// The disconnected seat.
    pub seat: Seat,
    /// How long it has been disconnected, by the caller's clock, since this session first
    /// observed it.
    pub waited: Duration,
    /// The rejoin deadline: the room's `rejoin_timeout_secs`.
    pub deadline: Duration,
}

impl RejoinWait {
    /// Whether the wait reached the deadline, so the seat may be timed out
    /// ([`Session::propose_timeout`]).
    pub fn overdue(&self) -> bool {
        self.waited >= self.deadline
    }
}

impl DealerWait {
    /// Whether the wait reached the deadline, so the seats waited on may be kicked
    /// ([`Session::propose_kick`]).
    pub fn overdue(&self) -> bool {
        self.waited >= self.deadline
    }
}

/// One step of a hand's dealing. Within a stage the seats waited on only shrink, so the
/// clock runs from the stage's start for every seat still due.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stage {
    hand: u32,
    keys_done: bool,
    shuffles: usize,
    task: Option<DealerTask>,
    /// This seat has dealer messages of the hand not yet logged.
    own_due: bool,
}

/// Where the dealer's outputs go.
struct Outputs {
    seat: Seat,
    hand: PrivateHand,
    hand_number: u32,
    /// Dealer messages waiting to be signed and submitted, oldest first.
    outbox: Vec<DealerMsg>,
    /// The public cards of the last task the dealer finished, with the hand.
    done: Option<(u32, Revealed)>,
}

impl Outputs {
    /// Routes the outputs of hand `hand`'s dealer. A private card for another seat fails.
    fn take(&mut self, hand: u32, out: Vec<DealerOutput>) -> Result<(), SessionError> {
        for o in out {
            match o {
                DealerOutput::Send(msg) => self.outbox.push(msg),
                DealerOutput::Private { seat, slot, card } => {
                    if seat != self.seat {
                        return Err(SessionError::PrivateLeak { owner: seat });
                    }
                    self.private(hand, slot, card);
                }
                DealerOutput::Released { seat, slot } => {
                    if seat != self.seat {
                        return Err(SessionError::PrivateLeak { owner: seat });
                    }
                    self.release(hand, slot);
                }
                DealerOutput::Done(cards) => self.done = Some((hand, cards)),
            }
        }
        Ok(())
    }

    /// Adds an own card of hand `hand`; a new hand starts an empty private hand.
    fn private(&mut self, hand: u32, slot: SlotId, card: Card) {
        if self.hand_number != hand {
            self.hand = PrivateHand::new();
            self.hand_number = hand;
        }
        self.hand.insert(slot, card);
    }

    /// Drops an own card of hand `hand` that went to another seat.
    fn release(&mut self, hand: u32, slot: SlotId) {
        if self.hand_number == hand {
            self.hand.remove(slot);
        }
    }
}

impl Session {
    /// The room creator's session (seat 0, the host) for a fresh room from `genesis`.
    pub fn create(
        key: SigningKey,
        genesis: RoomGenesis,
        mode: DealerMode,
    ) -> Result<Self, SessionError> {
        Self::new(Seat(0), key, Replica::new(genesis)?, mode)
    }

    /// The session of `seat` after verifying and replaying a log received from the room:
    /// a joiner (before its `Join` is sequenced) or a spectator-turned-player. A seat that
    /// plays in the current hand needs the dealer secrets of that hand, so restarting
    /// mid-hand with a new seed is not supported; a dropped peer uses
    /// [`resync`](Self::resync) instead.
    pub fn replay(
        seat: Seat,
        key: SigningKey,
        genesis: RoomGenesis,
        entries: &[LogEntry],
        plugins: &[&dyn GamePlugin],
        mode: DealerMode,
    ) -> Result<Self, SessionError> {
        Self::new(seat, key, Replica::replay(genesis, entries, plugins)?, mode)
    }

    /// The session of `seat` over `replica`, caught up with the replica's current hand.
    /// Shuffle proofs run [`Sequential`]ly until [`set_executor`](Self::set_executor).
    pub fn new(
        seat: Seat,
        key: SigningKey,
        replica: Replica,
        mode: DealerMode,
    ) -> Result<Self, SessionError> {
        Self::new_with_executor(seat, key, replica, mode, Arc::new(Sequential))
    }

    /// [`new`](Self::new), with shuffle proof rounds run through `executor` from the start,
    /// so catching up with a hand in progress already uses it.
    pub fn new_with_executor(
        seat: Seat,
        key: SigningKey,
        replica: Replica,
        mode: DealerMode,
        executor: Arc<dyn Executor>,
    ) -> Result<Self, SessionError> {
        let dealer = match mode {
            DealerMode::Trusted => None,
            DealerMode::Mental(seed) => {
                let mut dealer = seed.into_dealer(seat, replica.room_id().0);
                dealer.set_executor(Arc::clone(&executor));
                Some(dealer)
            }
        };
        let mut session = Session {
            key,
            replica,
            dealer,
            public: None,
            executor,
            out: Outputs {
                seat,
                hand: PrivateHand::new(),
                hand_number: 0,
                outbox: Vec::new(),
                done: None,
            },
            evidence: BTreeMap::new(),
            wait: None,
            sent: Vec::new(),
            gone: BTreeMap::new(),
        };
        session.sync(true)?;
        Ok(session)
    }

    /// Runs shuffle proof rounds (the dealer's own proofs and every check of another seat's,
    /// on the dealer or a public verifier) through `executor` from now on. Proofs and
    /// verdicts are the same with any executor; only the wall time changes.
    pub fn set_executor(&mut self, executor: Arc<dyn Executor>) {
        if let Some(dealer) = &mut self.dealer {
            dealer.set_executor(Arc::clone(&executor));
        }
        if let Some(public) = &mut self.public {
            public.set_executor(Arc::clone(&executor));
        }
        self.executor = executor;
    }

    /// Verifies and applies a sequenced envelope, with this session's dealer checks. A
    /// rejection ([`SessionError::Rejected`]) changes the room and dealer state not at all;
    /// any other error happened after the envelope was accepted.
    ///
    /// A dealer message of the current hand that the dealer check rejects, or a game action
    /// at its own log position that the rules reject, is kept as evidence against its
    /// signer for [`propose_kick`](Self::propose_kick).
    ///
    /// A sequencer that forwards such an envelope is itself at fault (an honest one checks
    /// what it sequences), so a peer fails over from its host on a rejection.
    pub fn receive(
        &mut self,
        env: &SignedEnvelope,
        plugins: &[&dyn GamePlugin],
    ) -> Result<(), SessionError> {
        let check = SessionCheck {
            dealer: self.dealer.as_mut(),
            public: self.public.as_mut(),
            out: &mut self.out,
        };
        let result = self.replica.receive_checked(env, plugins, check);
        match &result {
            Err(ProtocolError::Dealer { seat, .. }) => self.keep_evidence(*seat, env),
            Err(ProtocolError::Room(e)) if !matches!(e, RoomError::Removed(_)) => {
                self.keep_evidence(env.seat, env);
            }
            _ => {}
        }
        result.map_err(SessionError::Rejected)?;
        self.follow_key()?;
        if env.seat == self.out.seat && !self.sent.is_empty() {
            if let Ok(RoomInput::Dealer { hand, body }) = RoomInput::from_bytes(&env.payload) {
                self.sent.retain(|m| (m.hand, &m.body) != (hand, &body));
            }
        }
        self.sync(false)
    }

    /// After a lobby seat swap ([`RoomInput::SwapSeats`]) this session's key holds another
    /// seat: the session and its dealer move there, so it signs and deals as that seat.
    fn follow_key(&mut self) -> Result<(), SessionError> {
        let held = self.replica.keys().seat_of(&self.key.verifying_key());
        let Some(seat) = held.filter(|&s| s != self.out.seat) else {
            return Ok(());
        };
        if let Some(dealer) = &mut self.dealer {
            if !dealer.reseat(seat) {
                return Err(SessionError::Reseat(seat));
            }
        }
        self.out.seat = seat;
        Ok(())
    }

    fn keep_evidence(&mut self, seat: Seat, env: &SignedEnvelope) {
        let hand = self.replica.room().hand_number();
        let evidence = match RoomInput::from_bytes(&env.payload) {
            Ok(RoomInput::Dealer { hand: h, .. }) => h == hand,
            Ok(RoomInput::Act(_)) => true,
            _ => false,
        };
        if env.seat != seat || !evidence {
            return;
        }
        self.evidence.retain(|_, (h, _)| *h == hand);
        self.evidence
            .entry(seat)
            .or_insert_with(|| (hand, env.clone()));
    }

    /// Who the current hand's dealing is waiting on, and for how long by the caller's
    /// clock `now` (any monotonic time; the session keeps no clock). The wait for a stage
    /// (key setup, each shuffle, each dealer task) starts at the first call that sees it.
    /// `None` without a mental dealer, outside [`Phase::Dealing`] and [`Phase::Playing`]
    /// (a paused hand restarts the wait on resume), or when no dealer message is due.
    pub fn dealer_wait(&mut self, now: Duration) -> Option<DealerWait> {
        let room = self.replica.room();
        let hand = room.hand_number();
        let live = matches!(room.phase(), Phase::Dealing | Phase::Playing);
        // The seat's dealer applies its own messages when it makes them, so until they are
        // logged its view is ahead of everyone else's: only this seat is surely due.
        let own_due = self
            .out
            .outbox
            .iter()
            .chain(&self.sent)
            .any(|m| m.hand == hand);
        let found = self.hand_verifier().filter(|_| live).and_then(|v| {
            let task = room.dealer_task();
            let seats = if own_due {
                SeatSet::from_iter([self.out.seat])
            } else {
                v.waiting_on(task)
            };
            let stage = Stage {
                hand,
                keys_done: v.pending_keys().is_empty(),
                shuffles: v.shuffles().len(),
                task: task.cloned(),
                own_due,
            };
            (!seats.is_empty()).then_some((stage, seats))
        });
        let Some((stage, seats)) = found else {
            self.wait = None;
            return None;
        };
        let deadline = Duration::from_secs(room.settings().stall_timeout.secs().into());
        let since = match &self.wait {
            Some((s, since)) if *s == stage => *since,
            _ => now,
        };
        self.wait = Some((stage, since));
        Some(DealerWait {
            hand,
            seats,
            waited: now.saturating_sub(since),
            deadline,
        })
    }

    /// Whether this session holds evidence against `seat` for the current hand: a rejected
    /// dealer message or illegal game action it signed ([`receive`](Self::receive)).
    pub fn holds_evidence(&self, seat: Seat) -> bool {
        let hand = self.replica.room().hand_number();
        self.evidence.get(&seat).is_some_and(|(h, _)| *h == hand)
    }

    /// A motion to kick `target` from the current hand, signed by this seat: with the
    /// target's rejected dealer message ([`KickReason::BadDealerMessage`]) or illegal game
    /// action ([`KickReason::IllegalAction`]) as evidence if this session holds one, else
    /// for a stall if [`dealer_wait`](Self::dealer_wait) at `now` is overdue and waits on
    /// the target. Collect the other voters' [`endorse_kick`](Self::endorse_kick)
    /// signatures (`KickMotion::add_signature`), then submit it as a [`RoomInput::Kick`].
    pub fn propose_kick(
        &mut self,
        target: Seat,
        now: Duration,
        plugins: &[&dyn GamePlugin],
    ) -> Result<KickMotion, SessionError> {
        let hand = self.replica.room().hand_number();
        if let Some((_, env)) = self.evidence.get(&target).filter(|(h, _)| *h == hand) {
            let evidence = Box::new(env.clone());
            let reason = match RoomInput::from_bytes(&env.payload) {
                Ok(RoomInput::Act(_)) => KickReason::IllegalAction(evidence),
                _ => KickReason::BadDealerMessage(evidence),
            };
            let mut motion = KickMotion::kick(target, hand, reason);
            if self.grounds(&motion, now, plugins).is_ok() {
                motion.sign(&self.replica.room_id(), self.out.seat, &self.key)?;
                return Ok(motion);
            }
        }
        let mut motion = KickMotion::kick(target, hand, KickReason::Stall);
        self.grounds(&motion, now, plugins)?;
        motion.sign(&self.replica.room_id(), self.out.seat, &self.key)?;
        Ok(motion)
    }

    /// This seat's signature on another voter's kick `motion`, after checking its grounds
    /// itself: for a stall, its own [`dealer_wait`](Self::dealer_wait) at `now` must be
    /// overdue and wait on the target; for a dealer message, its own dealer must reject it;
    /// for a game action, its own rules must reject it at its own log position
    /// ([`Replica::check_illegal_action`]). Refused ([`SessionError::NotEligible`]) unless
    /// this seat is a voter: seated, connected and not the target.
    pub fn endorse_kick(
        &mut self,
        motion: &KickMotion,
        now: Duration,
        plugins: &[&dyn GamePlugin],
    ) -> Result<Signature, SessionError> {
        self.grounds(motion, now, plugins)?;
        Ok(motion
            .clone()
            .sign(&self.replica.room_id(), self.out.seat, &self.key)?)
    }

    /// Whether this seat may sign `motion` now.
    fn grounds(
        &mut self,
        motion: &KickMotion,
        now: Duration,
        plugins: &[&dyn GamePlugin],
    ) -> Result<(), SessionError> {
        let target = motion.body.seat;
        let refuse = refusal("kick", target);
        self.voting_on(Some(target))?;
        let room = self.replica.room();
        if !room.seats().contains(target) {
            return Err(refuse("not seated"));
        }
        if motion.body.hand != room.hand_number() {
            return Err(refuse("the motion is for another hand"));
        }
        match &motion.body.reason {
            KickReason::Stall => {
                let stalled = self
                    .dealer_wait(now)
                    .is_some_and(|w| w.overdue() && w.seats.contains(target));
                if !stalled {
                    return Err(refuse("the dealing is not overdue on this seat"));
                }
            }
            KickReason::BadDealerMessage(_) => {
                let body = motion
                    .evidence(&self.replica.room_id(), self.replica.keys())
                    .map_err(|e| refuse(&e.to_string()))?
                    .ok_or_else(|| refuse("no evidence"))?;
                let Some(dealer) = self.dealer.as_ref() else {
                    return Err(refuse(
                        "a trusted-dealer session cannot check dealer messages",
                    ));
                };
                judge(
                    dealer,
                    self.public.as_ref(),
                    target,
                    motion.body.hand,
                    &body,
                )
                .map_err(|reason| refuse(&reason))?;
            }
            KickReason::IllegalAction(evidence) => self
                .replica
                .check_illegal_action(target, motion.body.hand, evidence, plugins)
                .map_err(|e| refuse(&e.to_string()))?,
        }
        Ok(())
    }

    /// Updates this session's clocks to the caller's time `now`: the stall clock of
    /// [`dealer_wait`](Self::dealer_wait) and the disconnect clocks of
    /// [`rejoin_waits`](Self::rejoin_waits). Call it whenever time passes or the room
    /// changes, so waits start when they begin rather than when first asked about.
    pub fn observe(&mut self, now: Duration) {
        self.dealer_wait(now);
        self.rejoin_waits(now);
    }

    /// Every disconnected seat and how long it has been gone by the caller's clock `now`,
    /// in seat order. A seat's wait starts at the first call (or [`observe`](Self::observe))
    /// that sees it disconnected, and is forgotten once it reconnects or is removed.
    pub fn rejoin_waits(&mut self, now: Duration) -> Vec<RejoinWait> {
        let room = self.replica.room();
        let gone = room.disconnected();
        self.gone.retain(|&s, _| gone.contains(s));
        let deadline = Duration::from_secs(room.settings().rejoin_timeout_secs.into());
        gone.iter()
            .map(|seat| {
                let since = *self.gone.entry(seat).or_insert(now);
                RejoinWait {
                    seat,
                    waited: now.saturating_sub(since),
                    deadline,
                }
            })
            .collect()
    }

    /// A motion to time out the disconnected `target`, signed by this seat, if its
    /// [`rejoin_waits`](Self::rejoin_waits) at `now` shows the target overdue. Collect the
    /// other voters' [`endorse_timeout`](Self::endorse_timeout) signatures
    /// (`TimeoutMotion::add_signature`), then submit it as a [`RoomInput::Timeout`].
    pub fn propose_timeout(
        &mut self,
        target: Seat,
        now: Duration,
    ) -> Result<TimeoutMotion, SessionError> {
        let mut motion = TimeoutMotion::timeout(target, self.replica.room().hand_number());
        self.timeout_grounds(&motion, now)?;
        motion.sign(&self.replica.room_id(), self.out.seat, &self.key)?;
        Ok(motion)
    }

    /// This seat's signature on another voter's timeout `motion`, after checking it against
    /// its own clock: the target must be disconnected past the rejoin deadline by its own
    /// [`rejoin_waits`](Self::rejoin_waits) at `now`. Refused
    /// ([`SessionError::NotEligible`]) unless this seat is a voter.
    pub fn endorse_timeout(
        &mut self,
        motion: &TimeoutMotion,
        now: Duration,
    ) -> Result<Signature, SessionError> {
        self.timeout_grounds(motion, now)?;
        Ok(motion
            .clone()
            .sign(&self.replica.room_id(), self.out.seat, &self.key)?)
    }

    fn timeout_grounds(
        &mut self,
        motion: &TimeoutMotion,
        now: Duration,
    ) -> Result<(), SessionError> {
        let target = motion.body.seat;
        let refuse = refusal("timeout", target);
        self.voting_on(Some(target))?;
        if motion.body.hand != self.replica.room().hand_number() {
            return Err(refuse("the motion is for another hand"));
        }
        match self
            .rejoin_waits(now)
            .into_iter()
            .find(|w| w.seat == target)
        {
            None => Err(refuse("not disconnected")),
            Some(w) if !w.overdue() => Err(refuse("the rejoin timeout has not expired")),
            Some(_) => Ok(()),
        }
    }

    /// A motion that this seat, the room's current host, takes over after the last logged
    /// entry, signed by this seat. Collect the other voters'
    /// [`endorse_handover`](Self::endorse_handover) signatures, then submit it as the next
    /// entry ([`RoomInput::HostHandover`]); any entry sequenced first makes it stale.
    pub fn propose_handover(&self) -> Result<HandoverMotion, SessionError> {
        let mut motion = self.current_handover(self.out.seat);
        self.handover_grounds(&motion)?;
        motion.sign(&self.replica.room_id(), self.out.seat, &self.key)?;
        Ok(motion)
    }

    /// This seat's signature on a handover `motion`, after checking it against its own room
    /// and log: the new host must be the room's host, and the motion must name this log's
    /// last entry and hash. Refused ([`SessionError::NotEligible`]) unless this seat is a
    /// voter.
    pub fn endorse_handover(&self, motion: &HandoverMotion) -> Result<Signature, SessionError> {
        self.handover_grounds(motion)?;
        Ok(motion
            .clone()
            .sign(&self.replica.room_id(), self.out.seat, &self.key)?)
    }

    fn current_handover(&self, new_host: Seat) -> HandoverMotion {
        let log = self.replica.log();
        HandoverMotion::handover(new_host, log.len().saturating_sub(1), log.head())
    }

    fn handover_grounds(&self, motion: &HandoverMotion) -> Result<(), SessionError> {
        let new_host = motion.body.new_host;
        let refuse = refusal("host handover", new_host);
        self.voting_on(None)?;
        if self.replica.room().host() != Some(new_host) {
            return Err(refuse("not the room's host"));
        }
        if self.replica.log().is_empty() || motion.body != self.current_handover(new_host).body {
            return Err(refuse("does not name the last logged entry"));
        }
        Ok(())
    }

    /// `Ok` if this seat may vote on a motion about `target`: seated, connected and not the
    /// target.
    fn voting_on(&self, target: Option<Seat>) -> Result<(), SessionError> {
        let seat = self.out.seat;
        if Some(seat) == target || !self.replica.voters().contains(seat) {
            return Err(SessionError::NotEligible { seat });
        }
        Ok(())
    }

    /// The current hand's dealer state: the seat's dealer if it is in the hand, else the
    /// public verifier.
    fn hand_verifier(&self) -> Option<&HandVerifier> {
        let hand = self.replica.room().hand_number();
        let dealer = self.dealer.as_ref()?;
        if dealer.hand() == Some(hand) {
            return dealer.verifier();
        }
        self.public.as_ref().filter(|v| v.setup().hand == hand)
    }

    /// Decodes and [`receive`](Self::receive)s an envelope; undecodable bytes are rejected.
    pub fn receive_bytes(
        &mut self,
        bytes: &[u8],
        plugins: &[&dyn GamePlugin],
    ) -> Result<(), SessionError> {
        let env = SignedEnvelope::from_bytes(bytes).map_err(SessionError::Rejected)?;
        self.receive(&env, plugins)
    }

    /// Signs `input` by this seat as the next entry of its log. A game action is first
    /// dry-run against this replica and refused ([`SessionError::Rejected`]) unless the
    /// rules take it there, so a signed action this seat sends is never evidence against
    /// it ([`KickReason::IllegalAction`]): if the log moves on first, the action goes
    /// stale instead.
    pub fn sign(&mut self, input: &RoomInput) -> Result<SignedEnvelope, SessionError> {
        if let RoomInput::Act(action) = input {
            self.replica
                .check_action(self.out.seat, action)
                .map_err(SessionError::Rejected)?;
        }
        self.sign_unchecked(input)
    }

    /// Signs `input` as [`sign`](Self::sign) does but without the dry run: for tests and
    /// simulations that play a cheating peer.
    #[doc(hidden)]
    pub fn sign_unchecked(&self, input: &RoomInput) -> Result<SignedEnvelope, SessionError> {
        Ok(self.replica.sign_next(&self.key, self.out.seat, input)?)
    }

    /// Removes and returns the oldest queued dealer message that `ready` accepts, as a
    /// [`RoomInput::Dealer`] to sign and submit. Messages for a hand that is over are
    /// dropped first. A taken message keeps this seat due in
    /// [`dealer_wait`](Self::dealer_wait) until it comes back in the log.
    pub fn take_dealer_message(
        &mut self,
        mut ready: impl FnMut(&DealerMsg) -> bool,
    ) -> Option<DealerMsg> {
        let hand = self.replica.room().hand_number();
        self.out.outbox.retain(|m| m.hand == hand);
        self.sent.retain(|m| m.hand == hand);
        let next = self.out.outbox.iter().position(&mut ready)?;
        let msg = self.out.outbox.remove(next);
        self.sent.push(msg.clone());
        Some(msg)
    }

    /// The public cards of the current hand's task this seat's dealer finished, to submit as
    /// a [`RoomInput::DealerDone`]; `None` until then, and while this seat still has dealer
    /// messages of the hand to submit (a report counts only logged shares).
    pub fn take_report(&mut self) -> Option<Revealed> {
        let hand = self.replica.room().hand_number();
        if self.out.outbox.iter().any(|m| m.hand == hand) {
            return None;
        }
        self.out
            .done
            .take()
            .filter(|(h, _)| *h == hand)
            .map(|(_, cards)| cards)
    }

    /// A private card of hand `hand` from a central dealer ([`DealerMode::Trusted`]).
    pub fn receive_private(
        &mut self,
        hand: u32,
        slot: SlotId,
        card: Card,
    ) -> Result<(), SessionError> {
        if self.dealer.is_some() {
            return Err(SessionError::UnexpectedPrivate);
        }
        self.out.private(hand, slot, card);
        Ok(())
    }

    /// From a central dealer ([`DealerMode::Trusted`]): this seat's card at `slot` of hand
    /// `hand` went to another seat ([`DealerOutput::Released`]).
    pub fn release_private(&mut self, hand: u32, slot: SlotId) -> Result<(), SessionError> {
        if self.dealer.is_some() {
            return Err(SessionError::UnexpectedPrivate);
        }
        self.out.release(hand, slot);
        Ok(())
    }

    /// After a drop: replaces the replica with one replayed from `entries` (the room's log)
    /// and catches the dealer up (key setup if it missed the hand start, every logged
    /// message of the hand, the front task). The dealer, its secrets and the private hand
    /// are kept. On error the old replica stays.
    pub fn resync(
        &mut self,
        entries: &[LogEntry],
        plugins: &[&dyn GamePlugin],
    ) -> Result<(), SessionError> {
        let replica = Replica::replay(self.replica.genesis().clone(), entries, plugins)?;
        self.resync_replica(replica)
    }

    /// [`resync`](Self::resync) with a replica the caller already replayed (for instance to
    /// check first that the seat is still this session's). A replica of another room is
    /// refused ([`ProtocolError::WrongRoom`] in [`SessionError::Protocol`]) and the old
    /// replica stays.
    pub fn resync_replica(&mut self, replica: Replica) -> Result<(), SessionError> {
        if replica.genesis() != self.replica.genesis() {
            return Err(SessionError::Protocol(ProtocolError::WrongRoom));
        }
        self.replica = replica;
        self.sync(true)
    }

    /// Records a checkpoint after the last entry without signing it, for a seat that is
    /// no voter at this hand end, so its replica can still confirm the co-signed one and
    /// trim ([`Replica::checkpoint`]).
    pub fn record_checkpoint(&mut self) -> Result<SignedCheckpoint, SessionError> {
        Ok(self.replica.checkpoint()?)
    }

    /// Takes the co-signed version of a checkpoint this session recorded
    /// ([`Replica::confirm_checkpoint`]).
    pub fn confirm_checkpoint(
        &mut self,
        checkpoint: &SignedCheckpoint,
        quorum: Quorum,
    ) -> Result<(), SessionError> {
        Ok(self.replica.confirm_checkpoint(checkpoint, quorum)?)
    }

    /// Trims the replica's log to the newest confirmed checkpoint but one
    /// ([`Replica::trim`]); the current hand, and so its dealer messages, stay in the log.
    pub fn trim(&mut self, plugins: &[&dyn GamePlugin]) -> Result<Option<u64>, SessionError> {
        Ok(self.replica.trim(plugins)?)
    }

    /// Records a checkpoint after the last entry and signs it (at hand end). Refused
    /// ([`SessionError::NotEligible`]) unless this seat is a voter (seated and connected):
    /// a pending, removed or kicked seat never signs one.
    pub fn sign_checkpoint(&mut self) -> Result<(SignedCheckpoint, Signature), SessionError> {
        if !self.replica.voters().contains(self.out.seat) {
            return Err(SessionError::NotEligible {
                seat: self.out.seat,
            });
        }
        let mut checkpoint = self.replica.checkpoint()?;
        let sig = checkpoint.sign(self.out.seat, &self.key)?;
        Ok((checkpoint, sig))
    }

    /// The seat's encoded game view, from its replica and private hand.
    pub fn view(&self) -> Result<Vec<u8>, SessionError> {
        let game = self.replica.room().game().ok_or(SessionError::NoGame)?;
        Ok(game.view(self.out.seat, &self.out.hand)?)
    }

    /// The seat's encoded legal actions, from its replica and private hand.
    pub fn legal_actions(&self) -> Result<Vec<Vec<u8>>, SessionError> {
        let game = self.replica.room().game().ok_or(SessionError::NoGame)?;
        Ok(game.legal_actions(self.out.seat, &self.out.hand)?)
    }

    /// The seat.
    pub fn seat(&self) -> Seat {
        self.out.seat
    }

    /// The seat's public session key.
    pub fn verifying_key(&self) -> VerifyingKey {
        self.key.verifying_key()
    }

    /// The verified copy of the room.
    pub fn replica(&self) -> &Replica {
        &self.replica
    }

    /// The seat's face-down cards of its latest hand.
    pub fn hand(&self) -> &PrivateHand {
        &self.out.hand
    }

    /// The hand [`hand`](Self::hand) belongs to (0 before the first card).
    pub fn hand_number(&self) -> u32 {
        self.out.hand_number
    }

    /// The seat's mental-poker dealer ([`DealerMode::Mental`]).
    pub fn dealer(&self) -> Option<&MentalDealer> {
        self.dealer.as_ref()
    }

    /// The current hand's public dealer state, rebuilt from the log, while the seat is not
    /// in the hand ([`DealerMode::Mental`]).
    pub fn public_verifier(&self) -> Option<&HandVerifier> {
        self.public.as_ref()
    }

    /// Dealer messages waiting to be submitted, oldest first.
    pub fn outbox(&self) -> &[DealerMsg] {
        &self.out.outbox
    }

    /// Brings the dealer side up to date after the replica changed: starts key setup when a
    /// hand the seat plays in has started, passes the front task, and builds the public
    /// verifier for a hand the seat is not in. With `catch_up` (after a replay) the seat's
    /// dealer also takes every logged message of the hand (ones it holds are no-ops).
    fn sync(&mut self, catch_up: bool) -> Result<(), SessionError> {
        let Some(dealer) = self.dealer.as_mut() else {
            return Ok(());
        };
        let room = self.replica.room();
        if !in_hand(room) {
            return Ok(());
        }
        let hand = room.hand_number();
        if !room.seats().contains(self.out.seat) {
            if self.public.as_ref().is_some_and(|v| v.setup().hand == hand) {
                return Ok(());
            }
            let mut public = HandVerifier::new(self.replica.room_id().0, hand_setup(room)?);
            public.set_executor(Arc::clone(&self.executor));
            for (from, body) in self.replica.dealer_messages(hand)? {
                public.receive(from, &DealerMsg { hand, body })?;
            }
            self.public = Some(public);
            return Ok(());
        }
        self.public = None;
        if dealer.hand() != Some(hand) {
            self.out.done = None;
            let out = dealer.handle(DealerInput::Shuffle(hand_setup(room)?))?;
            self.out.take(hand, out)?;
        }
        if catch_up {
            for (from, body) in self.replica.dealer_messages(hand)? {
                let msg = DealerMsg { hand, body };
                if from == self.out.seat {
                    self.sent.retain(|m| *m != msg);
                }
                let out = dealer.handle(DealerInput::Message { from, msg })?;
                self.out.take(hand, out)?;
            }
        }
        feed_task(room, dealer, &mut self.out)
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("seat", &self.out.seat)
            .field("log_len", &self.replica.log().len())
            .field("mental", &self.dealer.is_some())
            .field("hand_number", &self.out.hand_number)
            .field("cards", &self.out.hand.len())
            .field("outbox", &self.out.outbox.len())
            .finish_non_exhaustive()
    }
}

/// A [`SessionError::Refused`] builder for `motion` about `seat`.
fn refusal(motion: &'static str, seat: Seat) -> impl Fn(&str) -> SessionError {
    move |reason| SessionError::Refused {
        motion,
        seat,
        reason: reason.into(),
    }
}

/// Whether `room` has a hand in progress (dealer messages are accepted).
fn in_hand(room: &Room) -> bool {
    matches!(
        room.phase(),
        Phase::Dealing | Phase::Playing | Phase::Paused { .. }
    )
}

fn hand_setup(room: &Room) -> Result<HandSetup, SessionError> {
    HandSetup::for_room(room)?.ok_or(SessionError::NoGame)
}

/// Passes the room's front dealer task to `dealer` once: when the dealer is in the room's
/// hand, has no task in progress and has not finished this one (a finished task no longer
/// plans against its dealt slots).
fn feed_task(
    room: &Room,
    dealer: &mut MentalDealer,
    out: &mut Outputs,
) -> Result<(), SessionError> {
    let hand = room.hand_number();
    if dealer.hand() != Some(hand) || dealer.task().is_some() {
        return Ok(());
    }
    let Some(task) = room.dealer_task() else {
        return Ok(());
    };
    if dealer.dealt().is_none_or(|d| d.plan(task).is_err()) {
        return Ok(());
    }
    out.done = None;
    let outputs = dealer.handle(DealerInput::Task(task.clone()))?;
    out.take(hand, outputs)
}

/// The session's [`DealerCheck`]. Without a dealer ([`DealerMode::Trusted`]) everything
/// passes. Otherwise a message or report for the dealer's own hand goes to the dealer
/// (`Dealer::handle`, `Dealer::check_done`); one for a hand the seat is not in goes to the
/// public verifier; with neither it is rejected.
struct SessionCheck<'a> {
    dealer: Option<&'a mut MentalDealer>,
    public: Option<&'a mut HandVerifier>,
    out: &'a mut Outputs,
}

impl SessionCheck<'_> {
    fn public(&self, hand: u32) -> Result<&HandVerifier, String> {
        self.public
            .as_deref()
            .filter(|v| v.setup().hand == hand)
            .ok_or_else(|| no_state(hand))
    }
}

fn no_state(hand: u32) -> String {
    format!("no dealer state for hand {hand}")
}

impl DealerCheck for SessionCheck<'_> {
    fn message(&mut self, from: Seat, hand: u32, body: &[u8]) -> Result<(), String> {
        let Some(dealer) = self.dealer.as_deref_mut() else {
            return Ok(());
        };
        let msg = DealerMsg {
            hand,
            body: body.to_vec(),
        };
        if dealer.hand() == Some(hand) {
            let out = dealer
                .handle(DealerInput::Message { from, msg })
                .map_err(|e| e.to_string())?;
            return self.out.take(hand, out).map_err(|e| e.to_string());
        }
        match self
            .public
            .as_deref_mut()
            .filter(|v| v.setup().hand == hand)
        {
            Some(public) => public.receive(from, &msg).map_err(|e| e.to_string()),
            None => Err(no_state(hand)),
        }
    }

    fn report(
        &self,
        _: Seat,
        hand: u32,
        task: &DealerTask,
        cards: &Revealed,
    ) -> Result<(), String> {
        let Some(dealer) = self.dealer.as_deref() else {
            return Ok(());
        };
        let checked = if dealer.hand() == Some(hand) {
            dealer.check_done(hand, task, cards)
        } else {
            self.public(hand)?.check_report(task, cards)
        };
        checked.map_err(|e| e.to_string())
    }

    fn evidence(&self, offender: Seat, hand: u32, body: &[u8]) -> Result<(), String> {
        match self.dealer.as_deref() {
            Some(dealer) => judge(dealer, self.public.as_deref(), offender, hand, body),
            None => Ok(()),
        }
    }
}

/// `Ok` if `offender`'s dealer message `body` of `hand` is invalid: checked by `dealer` if
/// it is in the hand, else by the `public` verifier. A resend of a logged message is valid.
fn judge(
    dealer: &MentalDealer,
    public: Option<&HandVerifier>,
    offender: Seat,
    hand: u32,
    body: &[u8],
) -> Result<(), String> {
    let msg = DealerMsg {
        hand,
        body: body.to_vec(),
    };
    let verdict = if dealer.hand() == Some(hand) {
        dealer.verify(offender, &msg)
    } else {
        public
            .filter(|v| v.setup().hand == hand)
            .ok_or_else(|| no_state(hand))?
            .verify(offender, &msg)
    };
    match verdict {
        Ok(()) => Err("the dealer message is valid".into()),
        Err(_) => Ok(()),
    }
}
