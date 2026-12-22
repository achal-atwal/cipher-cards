//! [`HandVerifier`]: a hand's public dealer state, rebuilt and checked from its messages.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use cipher_cards_core::{Card, DealTarget, DealerTask, Revealed, Seat, SeatSet, SlotId, Transfer};
use cipher_cards_dealer::{DealError, DealerMsg, HandSetup};
use curve25519_dalek::ristretto::RistrettoPoint;
use thiserror::Error;

use crate::executor::default_executor;

use crate::{
    picked, CardPoints, Ciphertext, DecryptionShare, EncryptedDeck, Executor, Handover,
    HandoverContext, JointKey, KeyContext, KeyShare, MentalMsg, PickContext, PickMsg, PublicKey,
    ShareContext, SharesMsg, ShuffleMsg, ShuffleProofConfig, ShuffleStatement, TransferMsg,
};

/// A pick's identity: its number and candidates.
type PickKey = (u32, Vec<SlotId>);

/// Why a card could not be opened from the published decryption shares.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum OpenError {
    /// Not every seat has shuffled yet.
    #[error("the deck is not shuffled yet")]
    NotShuffled,
    /// The slot is outside the deck.
    #[error("{0} is not in the deck")]
    NotInDeck(SlotId),
    /// These seats have not published their share of the slot.
    #[error("{slot} lacks decryption shares from {}", seat_list(seats))]
    MissingShares {
        /// Slot.
        slot: SlotId,
        /// Seats whose share is missing.
        seats: SeatSet,
    },
    /// Every share is in but the result is no card's point (only possible if a forged
    /// shuffle proof was accepted).
    #[error("{0} does not decrypt to a card")]
    NotACard(SlotId),
    /// These seats have not published their share of the pick.
    #[error("pick {pick} lacks shares from {}", seat_list(seats))]
    MissingPickShares {
        /// The hand's pick number.
        pick: u32,
        /// Seats whose share is missing.
        seats: SeatSet,
    },
    /// The card at `slot` has not been handed over from `from` to `to` yet.
    #[error("{slot} has not been handed from {from} to {to}")]
    MissingTransfer {
        /// Slot.
        slot: SlotId,
        /// Its holder.
        from: Seat,
        /// The seat it goes to.
        to: Seat,
    },
}

/// Everything public about one hand's mental deal: the verified key shares, the joint key,
/// the initial deck and the chain of verified shuffles. Built from the hand's dealer
/// messages in log order, it needs no secret, so spectators and replaying peers check a
/// hand with it exactly as seated dealers do ([`MentalDealer`](crate::MentalDealer) is one
/// plus the seat's secrets).
///
/// Seats shuffle in ascending seat order once the joint key is known. A shuffle is accepted
/// only from the next seat in that order, naming the current deck by commitment, of the
/// same size, and with a proof that verifies under the room's [`ShuffleProofConfig`].
///
/// Once every seat has shuffled, seats publish [`DecryptionShare`]s of slots of the
/// shuffled deck. Each share is checked on its own (slot in the deck, Chaum–Pedersen proof
/// under the sender's key, no conflicting share from the same seat), whatever task it
/// serves, so shares can be checked in any order. The dealers decide which shares a task
/// needs; a card is public ([`open`](Self::open)) once every seat's share of it is in.
///
/// Picks among public slots ([`DealerTask::Pick`]) take one [`PickMsg`] per seat, checked
/// against the seat's key once the joint key is known; the pick is decided
/// ([`pick_result`](Self::pick_result)) once every seat's share is in.
///
/// A face-down card moves between hands ([`DealerTask::Transfer`]) by a [`TransferMsg`] from
/// its holder: the card re-encrypted under the receiver's key with a proof ([`Handover`]).
/// The verifier keeps each slot's hand-overs in order; the latest one's ciphertext is the
/// slot's *held* ciphertext, and only its receiver can hand it on or open it, with one
/// decryption share of it (`MentalMsg::HeldShares`). The first hand-over of a slot is
/// accepted only from the seat whose share is the one missing, so only the holder can
/// make it.
#[derive(Clone, Debug)]
pub struct HandVerifier {
    room: [u8; 32],
    setup: HandSetup,
    proof: ShuffleProofConfig,
    keys: BTreeMap<Seat, (KeyShare, PublicKey)>,
    joint: Option<JointKey>,
    initial: Option<EncryptedDeck>,
    shuffles: Vec<(Seat, ShuffleMsg)>,
    /// The latest deck: the last shuffle's output, or the initial deck.
    deck: Option<EncryptedDeck>,
    /// Commitment of the shuffled deck, once every seat has shuffled.
    shuffled: Option<[u8; 32]>,
    shares: BTreeMap<SlotId, BTreeMap<Seat, (DecryptionShare, RistrettoPoint)>>,
    picks: BTreeMap<PickKey, BTreeMap<Seat, (PickMsg, RistrettoPoint)>>,
    /// Each handed-over slot's hand-overs, oldest first, with their sender.
    handovers: BTreeMap<SlotId, Vec<(Seat, Handover)>>,
    /// The holder's decryption share of a handed-over slot's held ciphertext.
    held_shares: BTreeMap<SlotId, (DecryptionShare, RistrettoPoint)>,
    /// Runs the rounds of the shuffle proofs it checks.
    executor: Arc<dyn Executor>,
}

/// The effect of one new, verified message.
pub(crate) enum Update {
    Key {
        seat: Seat,
        share: KeyShare,
        public: PublicKey,
        /// Set when this share completes the key setup.
        joint: Option<Box<(JointKey, EncryptedDeck)>>,
    },
    Shuffle {
        seat: Seat,
        msg: Box<ShuffleMsg>,
        output: EncryptedDeck,
    },
    /// The shares not already known, each with its verified point.
    Shares {
        seat: Seat,
        shares: Vec<(DecryptionShare, RistrettoPoint)>,
    },
    Pick {
        seat: Seat,
        msg: Box<PickMsg>,
        point: RistrettoPoint,
    },
    /// The hand-overs not already known.
    Transfer {
        seat: Seat,
        handovers: Vec<Handover>,
    },
    /// Held shares not already known, each with its verified point.
    HeldShares {
        shares: Vec<(DecryptionShare, RistrettoPoint)>,
    },
}

impl HandVerifier {
    /// An empty verifier for hand `setup` of room `room`. Shuffles are checked with the
    /// hand's rounds (`setup.shuffle_rounds`, from the room state, so the same on every peer).
    pub fn new(room: [u8; 32], setup: HandSetup) -> Self {
        HandVerifier {
            room,
            proof: setup.shuffle_rounds.into(),
            setup,
            keys: BTreeMap::new(),
            joint: None,
            initial: None,
            shuffles: Vec::new(),
            deck: None,
            shuffled: None,
            shares: BTreeMap::new(),
            picks: BTreeMap::new(),
            handovers: BTreeMap::new(),
            held_shares: BTreeMap::new(),
            executor: default_executor(),
        }
    }

    /// Checks shuffle proof rounds through `executor` from now on. The default is
    /// [`Sequential`](crate::Sequential); verdicts are the same with any executor.
    pub fn set_executor(&mut self, executor: Arc<dyn Executor>) {
        self.executor = executor;
    }

    /// The hand.
    pub fn setup(&self) -> &HandSetup {
        &self.setup
    }

    /// The shuffle proof system and its parameters.
    pub fn proof_config(&self) -> ShuffleProofConfig {
        self.proof
    }

    /// Seats whose key share has not arrived yet.
    pub fn pending_keys(&self) -> SeatSet {
        self.setup
            .seats
            .iter()
            .filter(|s| !self.keys.contains_key(s))
            .collect()
    }

    /// The key share verified for `seat`.
    pub fn key_share(&self, seat: Seat) -> Option<&KeyShare> {
        self.keys.get(&seat).map(|(share, _)| share)
    }

    /// The joint key, once every seat's share is verified.
    pub fn joint_key(&self) -> Option<&JointKey> {
        self.joint.as_ref()
    }

    /// The initial deck, once the joint key is known.
    pub fn initial_deck(&self) -> Option<&EncryptedDeck> {
        self.initial.as_ref()
    }

    /// The latest deck: the last verified shuffle's output, or the initial deck.
    pub fn deck(&self) -> Option<&EncryptedDeck> {
        self.deck.as_ref()
    }

    /// Verified shuffles, in order.
    pub fn shuffles(&self) -> &[(Seat, ShuffleMsg)] {
        &self.shuffles
    }

    /// The seat whose shuffle is due: `None` before the joint key is known and after the
    /// last seat shuffled.
    pub fn next_shuffler(&self) -> Option<Seat> {
        self.joint.as_ref()?;
        self.setup.seats.iter().nth(self.shuffles.len())
    }

    /// Whether every seat has shuffled.
    pub fn is_shuffled(&self) -> bool {
        self.shuffled.is_some()
    }

    /// `seat`'s verified decryption share of `slot`.
    pub fn share(&self, slot: SlotId, seat: Seat) -> Option<&DecryptionShare> {
        self.shares
            .get(&slot)
            .and_then(|by_seat| by_seat.get(&seat))
            .map(|(share, _)| share)
    }

    /// Seats whose share of `slot` is verified.
    pub fn sharers(&self, slot: SlotId) -> SeatSet {
        self.shares
            .get(&slot)
            .map_or_else(SeatSet::new, |by_seat| by_seat.keys().copied().collect())
    }

    /// Slots with at least one verified share, ascending.
    pub fn shared_slots(&self) -> impl Iterator<Item = SlotId> + '_ {
        self.shares.keys().copied()
    }

    /// `seat`'s verified share of pick `pick` among `slots`.
    pub fn pick_share(&self, pick: u32, slots: &[SlotId], seat: Seat) -> Option<&PickMsg> {
        self.picks
            .get(&(pick, slots.to_vec()))
            .and_then(|by_seat| by_seat.get(&seat))
            .map(|(msg, _)| msg)
    }

    /// Seats whose share of pick `pick` among `slots` is verified.
    pub fn pick_sharers(&self, pick: u32, slots: &[SlotId]) -> SeatSet {
        self.picks
            .get(&(pick, slots.to_vec()))
            .map_or_else(SeatSet::new, |by_seat| by_seat.keys().copied().collect())
    }

    /// The slot pick `pick` chooses among `slots`, once every seat's share is in.
    pub fn pick_result(&self, pick: u32, slots: &[SlotId]) -> Result<SlotId, OpenError> {
        let empty = BTreeMap::new();
        let by_seat = self.picks.get(&(pick, slots.to_vec())).unwrap_or(&empty);
        let missing: SeatSet = self
            .setup
            .seats
            .iter()
            .filter(|s| !by_seat.contains_key(s))
            .collect();
        if !missing.is_empty() {
            return Err(OpenError::MissingPickShares {
                pick,
                seats: missing,
            });
        }
        let sum: RistrettoPoint = by_seat.values().map(|(_, point)| point).sum();
        let slot = picked(&self.room, self.setup.hand, pick, slots, &sum);
        slot.ok_or(OpenError::MissingPickShares {
            pick,
            seats: SeatSet::new(),
        })
    }

    /// The verified hand-overs of `slot`, oldest first, with their senders.
    pub fn handovers(&self, slot: SlotId) -> &[(Seat, Handover)] {
        self.handovers.get(&slot).map_or(&[], Vec::as_slice)
    }

    /// The seat holding a handed-over `slot` (the latest hand-over's receiver); `None` for
    /// a slot never handed over.
    pub fn holder(&self, slot: SlotId) -> Option<Seat> {
        self.handovers(slot).last().map(|(_, h)| h.to)
    }

    /// Whether `transfer` is the latest hand-over of its slot.
    pub fn is_handed(&self, transfer: &Transfer) -> bool {
        matches!(
            self.handovers(transfer.slot).last(),
            Some((from, h)) if *from == transfer.from && h.to == transfer.to
        )
    }

    /// The holder's verified decryption share of a handed-over slot's held ciphertext.
    pub fn held_share(&self, slot: SlotId) -> Option<&DecryptionShare> {
        self.held_shares.get(&slot).map(|(share, _)| share)
    }

    /// The ciphertext of `slot` that `from` holds alone: the latest hand-over's if `from`
    /// received it, else, for a slot never handed over, the shuffled deck's card with every
    /// other seat's share removed (an encryption under `from`'s key). Fails when `from` does
    /// not hold the card face down.
    pub fn held(&self, from: Seat, slot: SlotId) -> Result<Ciphertext, OpenError> {
        if let Some((_, last)) = self.handovers(slot).last() {
            return if last.to == from && !self.held_shares.contains_key(&slot) {
                Ok(last.ciphertext)
            } else {
                Err(OpenError::MissingShares {
                    slot,
                    seats: SeatSet::from_iter([last.to]),
                })
            };
        }
        if self.sharers(slot).contains(from) {
            return Err(OpenError::MissingShares {
                slot,
                seats: SeatSet::new(),
            });
        }
        let rest = self.unmask(slot, Some(from))?;
        let deck = self.deck.as_ref().ok_or(OpenError::NotShuffled)?;
        let c1 = *deck.get(slot).ok_or(OpenError::NotInDeck(slot))?.c1();
        Ok(Ciphertext::from_points(c1, rest))
    }

    /// The card point of `slot` once it is public: from its holder's held share if it was
    /// handed over, else (or if every seat's share is in anyway) `c2 − Σ D_i`.
    fn public_point(&self, slot: SlotId) -> Result<RistrettoPoint, OpenError> {
        let Some((_, last)) = self.handovers(slot).last() else {
            return self.unmask(slot, None);
        };
        if let Some((_, share)) = self.held_shares.get(&slot) {
            return Ok(last.ciphertext.c2() - share);
        }
        self.unmask(slot, None)
            .map_err(|_| OpenError::MissingShares {
                slot,
                seats: SeatSet::from_iter([last.to]),
            })
    }

    /// The card at `slot` of the shuffled deck, decrypted from every seat's share
    /// (`c2 − Σ D_i`), or, for a handed-over card, from its holder's share of the held
    /// ciphertext.
    pub fn open(&self, slot: SlotId) -> Result<Card, OpenError> {
        let point = self.public_point(slot)?;
        CardPoints::new()
            .card(&point)
            .ok_or(OpenError::NotACard(slot))
    }

    /// Opens every slot of `slots` (see [`open`](Self::open)).
    pub fn open_all(&self, slots: impl IntoIterator<Item = SlotId>) -> Result<Revealed, OpenError> {
        let points = CardPoints::new();
        let mut cards = Revealed::new();
        for slot in slots {
            let point = self.public_point(slot)?;
            cards.insert(slot, points.card(&point).ok_or(OpenError::NotACard(slot))?);
        }
        Ok(cards)
    }

    /// The public cards of `task` ([`DealerTask::public_slots`]) once every share it needs
    /// is in: every seat's share of a public or opened slot, and every seat's except the
    /// recipient's of a privately dealt slot. Checks only the published shares, not which
    /// tasks came before, so a peer can check a reported `DealerDone` against it.
    pub fn reveal(&self, task: &DealerTask) -> Result<Revealed, OpenError> {
        if let DealerTask::Pick { pick, slots } = task {
            let slot = self.pick_result(*pick, slots)?;
            let mut cards = Revealed::new();
            cards.insert(slot, self.open(slot)?);
            return Ok(cards);
        }
        if let DealerTask::Transfer(moves) = task {
            return match moves.iter().find(|t| !self.is_handed(t)) {
                Some(t) => Err(OpenError::MissingTransfer {
                    slot: t.slot,
                    from: t.from,
                    to: t.to,
                }),
                None => Ok(Revealed::new()),
            };
        }
        if let DealerTask::Deal(steps) = task {
            for step in steps {
                if let DealTarget::Seat(to) = step.to {
                    self.unmask(step.slot, Some(to))?;
                }
            }
        }
        self.open_all(task.public_slots())
    }

    /// Checks a finished-task report from the published shares alone: `cards` must be
    /// exactly what `task` opens to ([`reveal`](Self::reveal)). Peers outside the hand check
    /// `DealerDone`s with this; [`MentalDealer`](crate::MentalDealer) adds its own-share rule.
    pub fn check_report(&self, task: &DealerTask, cards: &Revealed) -> Result<(), DealError> {
        match self.reveal(task) {
            Ok(opened) if opened == *cards => Ok(()),
            Ok(_) => Err(DealError::BadReport(
                "reported cards differ from the decryption shares".into(),
            )),
            Err(e) => Err(DealError::BadReport(format!("task not dealt yet: {e}"))),
        }
    }

    /// The seats the hand's dealing is waiting on, from the published messages alone: the
    /// seats whose key share is missing; else the next shuffler; else, for the front `task`,
    /// the seats whose share it still needs (see [`reveal`](Self::reveal)). Empty when
    /// nothing is due from anyone (no task, or the task only needs reporting).
    pub fn waiting_on(&self, task: Option<&DealerTask>) -> SeatSet {
        let keys = self.pending_keys();
        if !keys.is_empty() {
            return keys;
        }
        if let Some(seat) = self.next_shuffler() {
            return SeatSet::from_iter([seat]);
        }
        let Some(task) = task.filter(|_| self.is_shuffled()) else {
            return SeatSet::new();
        };
        let needs = |slot: SlotId, without: Option<Seat>| {
            let sharers = self.sharers(slot);
            self.setup
                .seats
                .iter()
                .filter(move |&s| Some(s) != without && !sharers.contains(s))
        };
        let mut waiting = SeatSet::new();
        if let DealerTask::Pick { pick, slots } = task {
            let sharers = self.pick_sharers(*pick, slots);
            waiting.extend(self.setup.seats.iter().filter(|&s| !sharers.contains(s)));
        } else if let DealerTask::Deal(steps) = task {
            for step in steps {
                let without = match step.to {
                    DealTarget::Seat(to) => Some(to),
                    DealTarget::Public => None,
                };
                waiting.extend(needs(step.slot, without));
            }
        } else if let DealerTask::Transfer(moves) = task {
            waiting.extend(moves.iter().filter(|t| !self.is_handed(t)).map(|t| t.from));
        } else {
            for slot in task.public_slots() {
                match self.holder(slot) {
                    Some(holder) if self.public_point(slot).is_err() => {
                        waiting.insert(holder);
                    }
                    Some(_) => {}
                    None => waiting.extend(needs(slot, None)),
                }
            }
        }
        waiting
    }

    /// `c2 − Σ D_i` over every seat's share of `slot`, except `without`'s (the recipient of
    /// a private card, who removes its own share locally).
    pub(crate) fn unmask(
        &self,
        slot: SlotId,
        without: Option<Seat>,
    ) -> Result<RistrettoPoint, OpenError> {
        let deck = self
            .deck
            .as_ref()
            .filter(|_| self.is_shuffled())
            .ok_or(OpenError::NotShuffled)?;
        let ciphertext = deck.get(slot).ok_or(OpenError::NotInDeck(slot))?;
        let empty = BTreeMap::new();
        let by_seat = self.shares.get(&slot).unwrap_or(&empty);
        let missing: SeatSet = self
            .setup
            .seats
            .iter()
            .filter(|&s| Some(s) != without && !by_seat.contains_key(&s))
            .collect();
        if !missing.is_empty() {
            return Err(OpenError::MissingShares {
                slot,
                seats: missing,
            });
        }
        let shares: RistrettoPoint = by_seat
            .iter()
            .filter(|(&s, _)| Some(s) != without)
            .map(|(_, (_, point))| point)
            .sum();
        Ok(ciphertext.c2() - shares)
    }

    /// Full check of `msg` from `from` without applying it.
    pub fn verify(&self, from: Seat, msg: &DealerMsg) -> Result<(), DealError> {
        self.check(from, msg).map(|_| ())
    }

    /// Checks `msg` from `from` and applies it. A resend of a message already applied is
    /// accepted and changes nothing. On error nothing changes.
    pub fn receive(&mut self, from: Seat, msg: &DealerMsg) -> Result<(), DealError> {
        if let Some(update) = self.check(from, msg)? {
            self.apply(update);
        }
        Ok(())
    }

    /// The statement a shuffle by `seat` from the current deck to `output` proves.
    pub(crate) fn statement<'a>(
        &'a self,
        seat: Seat,
        joint: &'a JointKey,
        input: &'a EncryptedDeck,
        output: &'a EncryptedDeck,
    ) -> ShuffleStatement<'a> {
        ShuffleStatement {
            room: self.room,
            hand: self.setup.hand,
            seat,
            seats: &self.setup.seats,
            key: joint.public(),
            input,
            output,
        }
    }

    pub(crate) fn key_context(&self, seat: Seat) -> KeyContext {
        KeyContext {
            room: self.room,
            hand: self.setup.hand,
            seat,
            seats: self.setup.seats.clone(),
        }
    }

    /// Full check of `msg` from `from`. Returns its effect, or `None` for a resend.
    pub(crate) fn check(&self, from: Seat, msg: &DealerMsg) -> Result<Option<Update>, DealError> {
        if msg.hand != self.setup.hand {
            return Err(DealError::WrongHand {
                expected: self.setup.hand,
                got: msg.hand,
            });
        }
        if !self.setup.seats.contains(from) {
            return Err(DealError::UnknownSeat(from));
        }
        match MentalMsg::from_dealer_msg(from, msg)? {
            MentalMsg::KeyShare(share) => self.check_key(from, share),
            MentalMsg::Shuffle(shuffle) => self.check_shuffle(from, shuffle),
            MentalMsg::Shares(shares) => self.check_shares(from, shares),
            MentalMsg::Pick(pick) => self.check_pick(from, pick),
            MentalMsg::Transfer(transfer) => self.check_transfer(from, transfer),
            MentalMsg::HeldShares(shares) => self.check_held_shares(from, shares),
        }
    }

    /// The context of a hand-over of `slot` from `from` to `to`, for `held` (from
    /// [`held`](Self::held)), once the deck is shuffled.
    pub(crate) fn handover_context<'a>(
        &'a self,
        from: Seat,
        to: Seat,
        slot: SlotId,
        held: &'a Ciphertext,
    ) -> Option<HandoverContext<'a>> {
        let keys = self.joint.as_ref()?.keys();
        Some(HandoverContext {
            room: self.room,
            hand: self.setup.hand,
            from,
            to,
            slot,
            deck: self.shuffled?,
            from_key: keys.get(&from)?,
            to_key: keys.get(&to)?,
            held,
        })
    }

    /// The context of the holder's share of a handed-over slot's held ciphertext.
    pub(crate) fn held_share_context(&self, seat: Seat, slot: SlotId) -> Option<ShareContext<'_>> {
        let (_, last) = self.handovers.get(&slot)?.last()?;
        if last.to != seat {
            return None;
        }
        Some(ShareContext {
            room: self.room,
            hand: self.setup.hand,
            seat,
            slot,
            deck: self.shuffled?,
            key: self.joint.as_ref()?.keys().get(&seat)?,
            ciphertext: &last.ciphertext,
        })
    }

    fn check_transfer(&self, from: Seat, msg: TransferMsg) -> Result<Option<Update>, DealError> {
        if !self.is_shuffled() {
            return Err(invalid(
                from,
                "hand-over before the shuffle completed".into(),
            ));
        }
        if msg.handovers.is_empty() {
            return Err(invalid(from, "no hand-overs".into()));
        }
        let mut seen = BTreeSet::new();
        let mut new = Vec::new();
        for handover in msg.handovers {
            let slot = handover.slot;
            if !seen.insert(slot) {
                return Err(invalid(from, format!("{slot} appears twice")));
            }
            if self.deck.as_ref().and_then(|d| d.get(slot)).is_none() {
                return Err(invalid(from, format!("{slot} is not in the deck")));
            }
            let known = self
                .handovers(slot)
                .iter()
                .any(|(f, h)| *f == from && *h == handover);
            if known {
                continue;
            }
            if handover.to == from || !self.setup.seats.contains(handover.to) {
                return Err(invalid(
                    from,
                    format!("{slot} cannot go to {}", handover.to),
                ));
            }
            let held = self
                .held(from, slot)
                .map_err(|_| invalid(from, format!("{from} does not hold {slot} face down")))?;
            let context = self
                .handover_context(from, handover.to, slot, &held)
                .ok_or_else(|| invalid(from, format!("{slot} is not in the deck")))?;
            handover
                .verify(&context)
                .map_err(|e| invalid(from, format!("{slot}: hand-over: {e}")))?;
            new.push(handover);
        }
        if new.is_empty() {
            return Ok(None);
        }
        Ok(Some(Update::Transfer {
            seat: from,
            handovers: new,
        }))
    }

    fn check_held_shares(&self, from: Seat, msg: SharesMsg) -> Result<Option<Update>, DealError> {
        if msg.shares.is_empty() {
            return Err(invalid(from, "no decryption shares".into()));
        }
        let mut seen = BTreeSet::new();
        let mut new = Vec::new();
        for share in msg.shares {
            let slot = share.slot;
            if !seen.insert(slot) {
                return Err(invalid(from, format!("{slot} appears twice")));
            }
            let context = self.held_share_context(from, slot).ok_or_else(|| {
                invalid(from, format!("{from} does not hold a handed-over {slot}"))
            })?;
            match self.held_share(slot) {
                Some(known) if *known == share => continue,
                Some(_) => {
                    return Err(invalid(from, format!("conflicting held share for {slot}")));
                }
                None => {}
            }
            let point = share
                .verify(&context)
                .map_err(|e| invalid(from, format!("{slot}: held share: {e}")))?;
            new.push((share, point));
        }
        if new.is_empty() {
            return Ok(None);
        }
        Ok(Some(Update::HeldShares { shares: new }))
    }

    /// The context `seat`'s share of pick `pick` among `slots` is proved for, once the
    /// joint key is known.
    pub(crate) fn pick_context<'a>(
        &'a self,
        seat: Seat,
        pick: u32,
        slots: &'a [SlotId],
    ) -> Option<PickContext<'a>> {
        let key = self.joint.as_ref()?.keys().get(&seat)?;
        Some(PickContext {
            room: self.room,
            hand: self.setup.hand,
            seat,
            pick,
            slots,
            key,
        })
    }

    fn check_pick(&self, from: Seat, msg: PickMsg) -> Result<Option<Update>, DealError> {
        if msg.slots.is_empty() {
            return Err(invalid(from, "pick without candidates".into()));
        }
        let context = self
            .pick_context(from, msg.pick, &msg.slots)
            .ok_or_else(|| invalid(from, "pick before key setup completed".into()))?;
        match self.pick_share(msg.pick, &msg.slots, from) {
            Some(known) if *known == msg => return Ok(None),
            Some(_) => {
                return Err(invalid(
                    from,
                    format!("conflicting share of pick {}", msg.pick),
                ))
            }
            None => {}
        }
        let point = msg
            .verify(&context)
            .map_err(|e| invalid(from, format!("pick {}: {e}", msg.pick)))?;
        Ok(Some(Update::Pick {
            seat: from,
            msg: Box::new(msg),
            point,
        }))
    }

    /// The context `seat`'s share of `slot` is proved for, once the deck is shuffled.
    pub(crate) fn share_context(&self, seat: Seat, slot: SlotId) -> Option<ShareContext<'_>> {
        let deck = self.shuffled?;
        let ciphertext = self.deck.as_ref()?.get(slot)?;
        let key = self.joint.as_ref()?.keys().get(&seat)?;
        Some(ShareContext {
            room: self.room,
            hand: self.setup.hand,
            seat,
            slot,
            deck,
            key,
            ciphertext,
        })
    }

    fn check_shares(&self, from: Seat, msg: SharesMsg) -> Result<Option<Update>, DealError> {
        if !self.is_shuffled() {
            return Err(invalid(from, "shares before the shuffle completed".into()));
        }
        if msg.shares.is_empty() {
            return Err(invalid(from, "no decryption shares".into()));
        }
        let mut seen = BTreeSet::new();
        let mut new = Vec::new();
        for share in msg.shares {
            let slot = share.slot;
            if !seen.insert(slot) {
                return Err(invalid(from, format!("{slot} appears twice")));
            }
            let context = self
                .share_context(from, slot)
                .ok_or_else(|| invalid(from, format!("{slot} is not in the deck")))?;
            match self.share(slot, from) {
                Some(known) if *known == share => continue,
                Some(_) => {
                    return Err(invalid(
                        from,
                        format!("conflicting decryption share for {slot}"),
                    ))
                }
                None => {}
            }
            let point = share
                .verify(&context)
                .map_err(|e| invalid(from, format!("{slot}: {e}")))?;
            new.push((share, point));
        }
        if new.is_empty() {
            return Ok(None);
        }
        Ok(Some(Update::Shares {
            seat: from,
            shares: new,
        }))
    }

    fn check_key(&self, from: Seat, share: KeyShare) -> Result<Option<Update>, DealError> {
        let public = share
            .verify(&self.key_context(from))
            .map_err(|e| invalid(from, e.to_string()))?;
        match self.keys.get(&from) {
            Some((known, _)) if *known == share => return Ok(None),
            Some(_) => return Err(invalid(from, "conflicting key share".into())),
            None => {}
        }
        let mut public_keys: BTreeMap<Seat, PublicKey> =
            self.keys.iter().map(|(&s, (_, pk))| (s, *pk)).collect();
        public_keys.insert(from, public);
        let joint = if self
            .setup
            .seats
            .iter()
            .all(|s| public_keys.contains_key(&s))
        {
            let joint = JointKey::aggregate(self.setup.hand, public_keys)
                .map_err(|e| invalid(from, format!("joint key: {e}")))?;
            let initial = EncryptedDeck::initial(self.room, self.setup.deck, &joint);
            Some(Box::new((joint, initial)))
        } else {
            None
        };
        Ok(Some(Update::Key {
            seat: from,
            share,
            public,
            joint,
        }))
    }

    fn check_shuffle(&self, from: Seat, msg: ShuffleMsg) -> Result<Option<Update>, DealError> {
        if let Some((_, known)) = self.shuffles.iter().find(|(s, _)| *s == from) {
            return if *known == msg {
                Ok(None)
            } else {
                Err(invalid(from, "conflicting shuffle".into()))
            };
        }
        let (Some(joint), Some(input)) = (&self.joint, &self.deck) else {
            return Err(invalid(from, "shuffle before key setup completed".into()));
        };
        if self.next_shuffler() != Some(from) {
            return Err(invalid(from, "shuffle out of turn".into()));
        }
        if msg.input != input.commitment() {
            return Err(invalid(from, "shuffle of another deck".into()));
        }
        let output =
            EncryptedDeck::from_ciphertexts(self.room, self.setup.hand, msg.output.clone());
        self.proof
            .verify_with(
                &self.statement(from, joint, input, &output),
                &msg.proof,
                &*self.executor,
            )
            .map_err(|e| invalid(from, e.to_string()))?;
        Ok(Some(Update::Shuffle {
            seat: from,
            msg: Box::new(msg),
            output,
        }))
    }

    pub(crate) fn apply(&mut self, update: Update) {
        match update {
            Update::Key {
                seat,
                share,
                public,
                joint,
            } => {
                self.keys.insert(seat, (share, public));
                if let Some(completed) = joint {
                    let (joint, initial) = *completed;
                    self.joint = Some(joint);
                    self.deck = Some(initial.clone());
                    self.initial = Some(initial);
                }
            }
            Update::Shuffle { seat, msg, output } => {
                self.shuffles.push((seat, *msg));
                if self.shuffles.len() == self.setup.seats.len() {
                    self.shuffled = Some(output.commitment());
                }
                self.deck = Some(output);
            }
            Update::Shares { seat, shares } => {
                for (share, point) in shares {
                    self.shares
                        .entry(share.slot)
                        .or_default()
                        .insert(seat, (share, point));
                }
            }
            Update::Pick { seat, msg, point } => {
                self.picks
                    .entry((msg.pick, msg.slots.clone()))
                    .or_default()
                    .insert(seat, (*msg, point));
            }
            Update::Transfer { seat, handovers } => {
                for handover in handovers {
                    self.handovers
                        .entry(handover.slot)
                        .or_default()
                        .push((seat, handover));
                }
            }
            Update::HeldShares { shares } => {
                for (share, point) in shares {
                    self.held_shares.insert(share.slot, (share, point));
                }
            }
        }
    }
}

/// `seat 1, seat 3`.
fn seat_list(seats: &SeatSet) -> String {
    seats
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn invalid(seat: Seat, reason: String) -> DealError {
    DealError::InvalidMessage { seat, reason }
}
