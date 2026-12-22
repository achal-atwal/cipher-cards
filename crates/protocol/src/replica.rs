//! [`Replica`]: one peer's copy of a room, advanced only by verified envelopes.
//!
//! A replica holds the room's [`RoomGenesis`], the [`Room`] rebuilt from it, the
//! [`ActionLog`] of accepted envelopes and the [`SeatKeys`]. [`Replica::receive`] verifies an
//! envelope, applies its input to the room and appends it to the log, all or nothing. A
//! peer that joins late or rejoins rebuilds the same replica with [`Replica::replay`].
//!
//! At every hand-end [`checkpoint`](Replica::checkpoint) the replica keeps a
//! [`RoomSnapshot`] of itself. Once the checkpoint is co-signed
//! ([`confirm_checkpoint`](Replica::confirm_checkpoint)), [`trim`](Replica::trim) drops
//! the log up to the confirmed checkpoint before it, keeping one hand of slack, and the
//! snapshot there becomes the log's starting point ([`snapshot`](Replica::snapshot)). A peer
//! that joins after a trim starts from that snapshot ([`Replica::from_snapshot`]).
//!
//! Pure: no I/O, clock or randomness; the session decides when to send, receive and
//! checkpoint.

use cipher_cards_core::{
    ActionLog, DealerTask, GamePlugin, LogEntry, Phase, Revealed, Room, RoomError, Seat, SeatSet,
};
use serde::{Deserialize, Serialize};

use crate::checkpoint::seats_hash;
use crate::{
    Electorate, KickReason, ProtocolError, Quorum, RoomGenesis, RoomId, RoomInput, RoomSnapshot,
    SeatKeys, SignedCheckpoint, SignedEnvelope, MAX_DEALER_BODY, PROTOCOL_VERSION,
};

/// How many recent checkpoints' snapshots a replica keeps until they are confirmed or
/// trimmed.
const CAPTURES: usize = 4;

/// A seat removed for the rest of the game ([`Replica::removals`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovalRecord {
    /// The removed seat.
    pub seat: Seat,
    /// The room's hand number when it was removed.
    pub hand: u32,
    /// It was the room's host when it was removed.
    pub was_host: bool,
    /// Why.
    pub cause: RemovalCause,
}

/// Why a seat was removed ([`RemovalRecord`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemovalCause {
    /// It left mid-game ([`RoomInput::Leave`]).
    Left,
    /// Its rejoin timeout expired ([`RoomInput::Timeout`]).
    TimedOut,
    /// It was kicked ([`RoomInput::Kick`]) for this reason.
    Kicked(KickReason),
}

/// What a session's dealer checks for [`Replica::receive_checked`]: the parts of dealer
/// traffic the protocol cannot read. The protocol decides *when* each check runs, so every
/// app gets the same rules; the dealer decides *what* is valid.
pub trait DealerCheck {
    /// A [`RoomInput::Dealer`] `body` from `from` for `hand` that passed the protocol rules:
    /// verify it (proofs), and optionally apply it to the dealer (`Dealer::handle`). It is
    /// the last step that can fail, so applying here is atomic. Error text becomes the
    /// [`ProtocolError::Dealer`] reason.
    fn message(&mut self, from: Seat, hand: u32, body: &[u8]) -> Result<(), String>;

    /// A [`RoomInput::DealerDone`] from `reporter` for `hand` that the room would take:
    /// check that `task` is finished and that `cards` are its public cards
    /// (`Dealer::check_done`). Read-only, because the room may still reject the step.
    fn report(
        &self,
        reporter: Seat,
        hand: u32,
        task: &DealerTask,
        cards: &Revealed,
    ) -> Result<(), String>;

    /// The evidence of a [`KickReason::BadDealerMessage`](crate::KickReason) kick: `body`,
    /// a dealer message `offender` signed for `hand`. `Ok` if the dealer **rejects** it
    /// (proof that `offender` cheated); an error (e.g. the message is valid) refuses the
    /// kick. Read-only. Error text becomes the [`ProtocolError::BadEvidence`] reason.
    fn evidence(&self, offender: Seat, hand: u32, body: &[u8]) -> Result<(), String>;
}

/// Accepts every dealer message, report and kick evidence: the protocol rules only ([`Replica::receive`];
/// spectators, and sessions whose dealer is central).
#[derive(Clone, Copy, Debug, Default)]
pub struct NoDealerCheck;

impl DealerCheck for NoDealerCheck {
    fn message(&mut self, _: Seat, _: u32, _: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn report(&self, _: Seat, _: u32, _: &DealerTask, _: &Revealed) -> Result<(), String> {
        Ok(())
    }

    fn evidence(&self, _: Seat, _: u32, _: &[u8]) -> Result<(), String> {
        Ok(())
    }
}

impl<C: DealerCheck + ?Sized> DealerCheck for &mut C {
    fn message(&mut self, from: Seat, hand: u32, body: &[u8]) -> Result<(), String> {
        (**self).message(from, hand, body)
    }

    fn report(
        &self,
        reporter: Seat,
        hand: u32,
        task: &DealerTask,
        cards: &Revealed,
    ) -> Result<(), String> {
        (**self).report(reporter, hand, task, cards)
    }

    fn evidence(&self, offender: Seat, hand: u32, body: &[u8]) -> Result<(), String> {
        (**self).evidence(offender, hand, body)
    }
}

/// One peer's verified copy of a room.
#[derive(Debug)]
pub struct Replica {
    genesis: RoomGenesis,
    room_id: RoomId,
    room: Room,
    log: ActionLog,
    keys: SeatKeys,
    removals: Vec<RemovalRecord>,
    /// Snapshots at the recent checkpoints, oldest first.
    captures: Vec<Capture>,
    /// The snapshot the log starts after, once trimmed or built from one.
    base: Option<RoomSnapshot>,
}

/// The replica at one of its checkpoints.
#[derive(Debug)]
struct Capture {
    /// Holds the co-signed checkpoint once confirmed, the unsigned one before.
    snapshot: RoomSnapshot,
    /// Who signs the checkpoint.
    electorate: Electorate,
    confirmed: bool,
}

impl Replica {
    /// A fresh room from `genesis`: the creator's key holds seat 0 (the host).
    pub fn new(genesis: RoomGenesis) -> Result<Self, ProtocolError> {
        if genesis.version != PROTOCOL_VERSION {
            return Err(ProtocolError::Version {
                expected: PROTOCOL_VERSION,
                got: genesis.version,
            });
        }
        let room_id = genesis.room_id()?;
        let mut keys = SeatKeys::new();
        keys.insert(Seat(0), genesis.creator)?;
        let room = Room::new(genesis.settings.clone(), genesis.creator_name.clone());
        Ok(Replica {
            genesis,
            room_id,
            room,
            log: ActionLog::new(),
            keys,
            removals: Vec::new(),
            captures: Vec::new(),
            base: None,
        })
    }

    /// Rebuilds a replica by verifying and applying every entry of a received log.
    pub fn replay(
        genesis: RoomGenesis,
        entries: &[LogEntry],
        plugins: &[&dyn GamePlugin],
    ) -> Result<Self, ProtocolError> {
        Replica::replay_from(genesis, None, entries, plugins)
    }

    /// Rebuilds a replica from a received log that starts after `snapshot`
    /// ([`from_snapshot`](Self::from_snapshot)), or at the genesis without one, verifying
    /// and applying every entry.
    pub fn replay_from(
        genesis: RoomGenesis,
        snapshot: Option<&RoomSnapshot>,
        entries: &[LogEntry],
        plugins: &[&dyn GamePlugin],
    ) -> Result<Self, ProtocolError> {
        let mut replica = match snapshot {
            Some(snapshot) => Replica::from_snapshot(genesis, snapshot, plugins)?,
            None => Replica::new(genesis)?,
        };
        for entry in entries {
            replica.receive(&SignedEnvelope::from_entry(entry)?, plugins)?;
        }
        Ok(replica)
    }

    /// A replica of the room of `genesis` as it was at `snapshot`, with an empty log that
    /// continues after the snapshot's entry. Refused unless the snapshot belongs to this
    /// room and protocol version, its room bytes decode (with the game from `plugins`) to a
    /// room with the checkpoint's state hash, its keys and removal records have the
    /// checkpoint's seats hash, and every voter of that room signed the checkpoint with its
    /// key from the snapshot.
    ///
    /// The trimmed entries are not replayed: the joiner trusts the signers (every seated,
    /// connected seat at the checkpoint) to have replayed them, and since the snapshot
    /// brings its own keys, a snapshot forged by a peer that controls every signing key
    /// cannot be told apart. Every later entry is verified as usual.
    pub fn from_snapshot(
        genesis: RoomGenesis,
        snapshot: &RoomSnapshot,
        plugins: &[&dyn GamePlugin],
    ) -> Result<Self, ProtocolError> {
        let mut replica = Replica::new(genesis)?;
        let signed = &snapshot.checkpoint;
        if signed.version != PROTOCOL_VERSION {
            return Err(ProtocolError::Version {
                expected: PROTOCOL_VERSION,
                got: signed.version,
            });
        }
        if signed.room_id != replica.room_id {
            return Err(ProtocolError::WrongRoom);
        }
        let room = Room::from_canonical_bytes(&snapshot.room, plugins)
            .map_err(|_| ProtocolError::BadSnapshot("the room bytes do not decode"))?;
        if room.state_hash()? != signed.checkpoint.state_hash {
            return Err(ProtocolError::BadSnapshot(
                "the room does not have the checkpoint's state hash",
            ));
        }
        if seats_hash(&snapshot.keys, &snapshot.removals)? != signed.seats_hash {
            return Err(ProtocolError::BadSnapshot(
                "the seat keys and removals do not have the checkpoint's seats hash",
            ));
        }
        signed.check_quorum(&snapshot.keys, &electorate(&room), Quorum::All)?;
        let base = signed
            .checkpoint
            .seq
            .checked_add(1)
            .ok_or(ProtocolError::BadSnapshot("the checkpoint is past any log"))?;
        let mut log = ActionLog::starting_at(base, signed.head);
        log.record_checkpoint(signed.checkpoint)?;
        replica.room = room;
        replica.log = log;
        replica.keys = snapshot.keys.clone();
        replica.removals = snapshot.removals.clone();
        replica.base = Some(snapshot.clone());
        Ok(replica)
    }

    /// Verifies `env` as the next log entry ([`SignedEnvelope::verify`]), applies its input
    /// to the room and appends it to the log. `plugins` must contain the room's game for
    /// [`RoomInput::Start`]. On error nothing changes.
    ///
    /// A seat removed for the rest of the game (kicked, timed out or departed) is banned:
    /// any envelope it signs, and a [`RoomInput::Join`] with its key, is rejected with
    /// [`RoomError::Removed`]. Cutting its connection is the network layer's job.
    ///
    /// A [`RoomInput::Dealer`] is checked only by the protocol rules (seated, connected
    /// signer; a hand in progress; the current hand number): its body is opaque here, and a
    /// [`RoomInput::DealerDone`] is trusted for its card values. A session with a dealer
    /// uses [`receive_checked`](Self::receive_checked) instead.
    pub fn receive(
        &mut self,
        env: &SignedEnvelope,
        plugins: &[&dyn GamePlugin],
    ) -> Result<(), ProtocolError> {
        self.receive_checked(env, plugins, NoDealerCheck)
    }

    /// Like [`receive`](Self::receive), but the session's dealer checks what the protocol
    /// cannot read ([`DealerCheck`]). A rejection becomes [`ProtocolError::Dealer`] and
    /// nothing changes, so a bad proof or a false report never enters an honest peer's log.
    ///
    /// - A [`RoomInput::Dealer`] that passes the protocol rules goes to
    ///   [`DealerCheck::message`], the last step that can fail: once it returns `Ok` the
    ///   entry is appended.
    /// - A [`RoomInput::DealerDone`] that the room would take (seated, connected signer;
    ///   dealing or playing; its cards on exactly the front task's public slots) goes to
    ///   [`DealerCheck::report`] before the room applies it. Reports the room rejects
    ///   anyway get the room's error instead.
    pub fn receive_checked(
        &mut self,
        env: &SignedEnvelope,
        plugins: &[&dyn GamePlugin],
        mut check: impl DealerCheck,
    ) -> Result<(), ProtocolError> {
        let removed = self.room.removed();
        let input = env
            .verify(&self.room_id, &self.log, &self.keys)
            .map_err(|e| match e {
                ProtocolError::KeyInUse(seat) if removed.contains(seat) => {
                    RoomError::Removed(seat).into()
                }
                e => e,
            })?;
        if removed.contains(env.seat) {
            return Err(RoomError::Removed(env.seat).into());
        }
        let entry = env.to_entry()?;
        if let RoomInput::DealerDone(cards) = &input {
            self.check_report(env.seat, cards, &check)?;
        }
        if let RoomInput::Kick(motion) = &input {
            if let KickReason::IllegalAction(evidence) = &motion.body.reason {
                self.check_illegal_action(motion.body.seat, motion.body.hand, evidence, plugins)?;
            }
            if let Some(body) = motion.evidence(&self.room_id, &self.keys)? {
                let target = motion.body.seat;
                check
                    .evidence(target, motion.body.hand, &body)
                    .map_err(|reason| ProtocolError::BadEvidence {
                        seat: target,
                        reason,
                    })?;
            }
        }
        let host = self.room.host();
        self.apply(env, &input, plugins)?;
        if let RoomInput::Dealer { hand, body } = &input {
            // `apply` changes nothing for a dealer message, so rejecting here is atomic.
            check
                .message(env.seat, *hand, body)
                .map_err(|reason| ProtocolError::Dealer {
                    seat: env.seat,
                    reason,
                })?;
        }
        let hand = self.room.hand_number();
        let cause = match &input {
            RoomInput::Leave => Some(RemovalCause::Left),
            RoomInput::Timeout(_) => Some(RemovalCause::TimedOut),
            RoomInput::Kick(motion) => Some(RemovalCause::Kicked(motion.body.reason.clone())),
            _ => None,
        };
        if let Some(cause) = cause {
            // Every entry passes here, so the records so far cover the removed seats before
            // this one; a `Leave` from the lobby or a pending seat removes nobody.
            let new = self
                .room
                .removed()
                .iter()
                .find(|&s| !self.removals.iter().any(|r| r.seat == s));
            if let Some(seat) = new {
                self.removals.push(RemovalRecord {
                    seat,
                    hand,
                    was_host: host == Some(seat),
                    cause,
                });
            }
        }
        let room = &self.room;
        self.keys.retain(|s| {
            room.seats().contains(s) || room.pending().contains(s) || room.removed().contains(s)
        });
        // Cannot fail: `verify` checked `seq` and `prev_hash` against the log.
        self.log.push(entry)?;
        Ok(())
    }

    /// Runs [`DealerCheck::report`] on a `DealerDone` by `reporter` if the room would accept
    /// it (see [`receive_checked`](Self::receive_checked)).
    fn check_report(
        &self,
        reporter: Seat,
        cards: &Revealed,
        check: &impl DealerCheck,
    ) -> Result<(), ProtocolError> {
        let room = &self.room;
        let seated = room.seats().contains(reporter) && !room.disconnected().contains(reporter);
        let live = matches!(room.phase(), Phase::Dealing | Phase::Playing);
        let Some(task) = room.dealer_task().filter(|_| seated && live) else {
            return Ok(());
        };
        if !task.fits(cards) {
            return Ok(());
        }
        check
            .report(reporter, room.hand_number(), task, cards)
            .map_err(|reason| ProtocolError::Dealer {
                seat: reporter,
                reason,
            })
    }

    fn apply(
        &mut self,
        env: &SignedEnvelope,
        input: &RoomInput,
        plugins: &[&dyn GamePlugin],
    ) -> Result<(), ProtocolError> {
        let actor = env.seat;
        let electorate = electorate(&self.room);
        let room = &mut self.room;
        let reporter = |room: &Room| {
            if room.seats().contains(actor) && !room.disconnected().contains(actor) {
                Ok(())
            } else {
                Err(ProtocolError::NotAuthorized {
                    seat: actor,
                    input: input.name(),
                })
            }
        };
        match input {
            RoomInput::Join { key, name } => {
                let assigned = room.join(name.clone())?;
                if assigned != actor {
                    // `leave` exactly undoes a successful `join` (lobby or pending seat).
                    room.leave(assigned)?;
                    return Err(ProtocolError::JoinSeat {
                        claimed: actor,
                        assigned,
                    });
                }
                self.keys.insert(assigned, *key)?;
            }
            RoomInput::Leave => room.leave(actor)?,
            RoomInput::SetSettings(settings) => {
                let game = &settings.game;
                let plugin = plugins
                    .iter()
                    .find(|p| p.meta().id() == game)
                    .ok_or_else(|| ProtocolError::UnknownGame(game.clone()))?;
                room.set_settings(actor, settings.clone(), &plugin.meta())?
            }
            RoomInput::Start => {
                let game = &room.settings().game;
                let plugin = plugins
                    .iter()
                    .find(|p| p.meta().id() == game)
                    .ok_or_else(|| ProtocolError::UnknownGame(game.clone()))?;
                room.start(actor, *plugin)?;
            }
            RoomInput::Act(action) => room.act(actor, action)?,
            RoomInput::DealerDone(cards) => {
                reporter(room)?;
                room.dealer_done(cards)?;
            }
            RoomInput::Disconnect(seat) => {
                reporter(room)?;
                room.disconnect(*seat)?;
            }
            RoomInput::Reconnect => room.reconnect(actor)?,
            RoomInput::Timeout(motion) => {
                reporter(room)?;
                same_hand(room, "timeout", motion.body.hand)?;
                motion.check_quorum(&self.room_id, &self.keys, &electorate)?;
                room.timeout(motion.body.seat)?;
            }
            RoomInput::Kick(motion) => {
                reporter(room)?;
                same_hand(room, "kick", motion.body.hand)?;
                motion.check_quorum(&self.room_id, &self.keys, &electorate)?;
                room.kick(motion.body.seat)?;
            }
            RoomInput::NextHand => {
                reporter(room)?;
                room.next_hand()?;
            }
            RoomInput::EndGame => room.end_game(actor)?,
            RoomInput::SwapSeats(a, b) => {
                let mut keys = self.keys.clone();
                keys.swap(*a, *b)?;
                room.swap_seats(actor, *a, *b)?;
                self.keys = keys;
            }
            RoomInput::HostHandover(motion) => {
                let body = &motion.body;
                let matches = body.new_host == actor
                    && room.host() == Some(actor)
                    && body.last_seq.checked_add(1) == Some(env.seq)
                    && body.head_hash == env.prev_hash;
                if !matches {
                    return Err(ProtocolError::HandoverMismatch);
                }
                motion.check_quorum(&self.room_id, &self.keys, &electorate)?;
            }
            RoomInput::Dealer { hand, body } => {
                if body.len() > MAX_DEALER_BODY {
                    return Err(ProtocolError::TooLarge {
                        what: "dealer message body",
                        size: body.len(),
                        max: MAX_DEALER_BODY,
                    });
                }
                reporter(room)?;
                let phase = room.phase();
                if !matches!(
                    phase,
                    Phase::Dealing | Phase::Playing | Phase::Paused { .. }
                ) {
                    return Err(ProtocolError::NoHand {
                        phase: phase.name(),
                    });
                }
                if *hand != room.hand_number() {
                    return Err(ProtocolError::DealerHand {
                        expected: room.hand_number(),
                        got: *hand,
                    });
                }
            }
        }
        Ok(())
    }

    /// The dealer messages logged for `hand`, in log order: `(signer, body)`. A rejoining or
    /// late peer feeds them to its dealer, or verifies them publicly. Only the entries the
    /// log holds count; the current hand is always held, since logs are trimmed at hand
    /// ends only.
    pub fn dealer_messages(&self, hand: u32) -> Result<Vec<(Seat, Vec<u8>)>, ProtocolError> {
        let mut out = Vec::new();
        for entry in self.log.entries() {
            let env = SignedEnvelope::from_entry(entry)?;
            if let RoomInput::Dealer { hand: h, body } = RoomInput::from_bytes(&env.payload)? {
                if h == hand {
                    out.push((env.seat, body));
                }
            }
        }
        Ok(out)
    }

    /// Signs `input` by `seat` as the next entry of this replica's log.
    pub fn sign_next(
        &self,
        key: &ed25519_dalek::SigningKey,
        seat: Seat,
        input: &RoomInput,
    ) -> Result<SignedEnvelope, ProtocolError> {
        SignedEnvelope::sign_next(key, self.room_id, &self.log, seat, input)
    }

    /// Records a checkpoint of the current room state after the last entry and returns it
    /// unsigned, ready for the seats to sign. The session decides when (at hand end). The
    /// replica keeps its snapshot there until it is confirmed and trimmed (or a few newer
    /// checkpoints push it out).
    pub fn checkpoint(&mut self) -> Result<SignedCheckpoint, ProtocolError> {
        let room = self.room.canonical_bytes()?;
        let state_hash = self.room.state_hash()?;
        let seats = seats_hash(&self.keys, &self.removals)?;
        let checkpoint = self.log.checkpoint(state_hash)?;
        let signed = SignedCheckpoint::new(self.room_id, &self.log, checkpoint, seats)?;
        self.captures.push(Capture {
            snapshot: RoomSnapshot {
                checkpoint: signed.clone(),
                room,
                keys: self.keys.clone(),
                removals: self.removals.clone(),
            },
            electorate: self.electorate(),
            confirmed: false,
        });
        if self.captures.len() > CAPTURES {
            self.captures.remove(0);
        }
        Ok(signed)
    }

    /// Takes `signed` as the co-signed version of this replica's own checkpoint at its
    /// entry: it must sign exactly what this replica recorded there (state, head and seats
    /// hash), and enough of that hand end's voters must have signed for `quorum`.
    pub fn confirm_checkpoint(
        &mut self,
        signed: &SignedCheckpoint,
        quorum: Quorum,
    ) -> Result<(), ProtocolError> {
        let seq = signed.checkpoint.seq;
        let capture = self
            .captures
            .iter_mut()
            .find(|c| c.snapshot.seq() == seq)
            .ok_or(ProtocolError::CheckpointMismatch { seq })?;
        if signed.signed_bytes()? != capture.snapshot.checkpoint.signed_bytes()? {
            return Err(ProtocolError::CheckpointMismatch { seq });
        }
        signed.check_quorum(&capture.snapshot.keys, &capture.electorate, quorum)?;
        capture.snapshot.checkpoint = signed.clone();
        capture.confirmed = true;
        Ok(())
    }

    /// Trims the log to the newest confirmed checkpoint but one, keeping one hand of slack
    /// after it (the hand the newest confirmed checkpoint closed, and the current one), and
    /// returns where the log now starts after; `None` if fewer than two checkpoints are
    /// confirmed. The snapshot there becomes [`snapshot`](Self::snapshot). Refused, with
    /// nothing changed, if that snapshot's room cannot be restored from its bytes with
    /// `plugins` (a peer could not start from it).
    pub fn trim(&mut self, plugins: &[&dyn GamePlugin]) -> Result<Option<u64>, ProtocolError> {
        let mut confirmed = self
            .captures
            .iter()
            .filter(|c| c.confirmed)
            .map(|c| c.snapshot.seq());
        let (Some(_newest), Some(seq)) = (confirmed.next_back(), confirmed.next_back()) else {
            return Ok(None);
        };
        let Some(at) = self.captures.iter().position(|c| c.snapshot.seq() == seq) else {
            return Ok(None);
        };
        Room::from_canonical_bytes(&self.captures[at].snapshot.room, plugins)?;
        self.log.trim(seq)?;
        let capture = self.captures.remove(at);
        self.captures.retain(|c| c.snapshot.seq() > seq);
        self.base = Some(capture.snapshot);
        Ok(Some(seq))
    }

    /// The co-signed snapshot the log starts after: `None` while the log starts at the
    /// genesis. A peer that asks for trimmed entries gets this instead.
    pub fn snapshot(&self) -> Option<&RoomSnapshot> {
        self.base.as_ref()
    }

    /// The room's genesis.
    pub fn genesis(&self) -> &RoomGenesis {
        &self.genesis
    }

    /// The room id.
    pub fn room_id(&self) -> RoomId {
        self.room_id
    }

    /// The room as rebuilt from the log.
    pub fn room(&self) -> &Room {
        &self.room
    }

    /// The accepted envelopes, as log entries.
    pub fn log(&self) -> &ActionLog {
        &self.log
    }

    /// Current seat keys.
    pub fn keys(&self) -> &SeatKeys {
        &self.keys
    }

    /// Every seat removed for the rest of the game (left mid-game, timed out or kicked), in
    /// log order, with the hand and the cause; the same seats as the room's
    /// [`removed`](Room::removed).
    pub fn removals(&self) -> &[RemovalRecord] {
        &self.removals
    }

    /// Whether the room would take `seat`'s game `action` as the next entry, without taking
    /// it ([`Room::check_act`]). An honest seat checks every action before signing it, so
    /// it never signs one that is illegal at its own log position
    /// ([`KickReason::IllegalAction`]).
    pub fn check_action(&mut self, seat: Seat, action: &[u8]) -> Result<(), ProtocolError> {
        if self.room.removed().contains(seat) {
            return Err(RoomError::Removed(seat).into());
        }
        Ok(self.room.check_act(seat, action)?)
    }

    /// `Ok` if `evidence` proves that `target` cheated in hand `hand`: a game action the
    /// target signed for this room, which this replica's log (rebuilt up to the action's
    /// position from the genesis, or from the [`snapshot`](Self::snapshot) a trimmed log
    /// starts after) takes as its `seq` and `prev_hash` but whose rules reject it.
    /// Anything else is [`ProtocolError::BadEvidence`]: another signer, a position this log
    /// has not reached, has trimmed or that lies in another hand, a `prev_hash` this log
    /// does not have there (a stale or forked input), an input that is not a game action,
    /// or an action that was legal there (a resend of a logged action, or one that lost a
    /// race). Read-only; the replay costs a pass over the held log up to the action, which a
    /// kick can afford.
    pub fn check_illegal_action(
        &self,
        target: Seat,
        hand: u32,
        evidence: &SignedEnvelope,
        plugins: &[&dyn GamePlugin],
    ) -> Result<(), ProtocolError> {
        let bad = |reason: String| ProtocolError::BadEvidence {
            seat: target,
            reason,
        };
        if evidence.seat != target {
            return Err(bad("not signed as the target".into()));
        }
        if evidence.seq < self.log.base() {
            return Err(bad("from a log position this peer has trimmed".into()));
        }
        let at = usize::try_from(evidence.seq - self.log.base())
            .ok()
            .filter(|&at| at <= self.log.entries().len())
            .ok_or_else(|| bad("from a log position this peer has not reached".into()))?;
        let mut there = Replica::replay_from(
            self.genesis.clone(),
            self.base.as_ref(),
            &self.log.entries()[..at],
            plugins,
        )
        .map_err(|e| bad(format!("this peer's log does not replay: {e}")))?;
        if there.room.hand_number() != hand {
            return Err(bad("from another hand".into()));
        }
        let input = evidence
            .verify(&there.room_id, &there.log, &there.keys)
            .map_err(|e| bad(format!("not valid at its log position: {e}")))?;
        if !matches!(input, RoomInput::Act(_)) {
            return Err(bad("not a game action".into()));
        }
        match there.receive(evidence, plugins) {
            Ok(()) => Err(bad("the action is legal at its log position".into())),
            Err(ProtocolError::Room(RoomError::Removed(_))) => {
                Err(bad("signed by a removed seat".into()))
            }
            Err(ProtocolError::Room(_)) => Ok(()),
            Err(e) => Err(bad(format!("not a rules rejection: {e}"))),
        }
    }

    /// The seats that may sign checkpoints and motions now: seated and connected. Pending,
    /// disconnected, removed (timed out, departed or kicked) and spectating peers never are;
    /// a motion's voters also exclude its target.
    pub fn voters(&self) -> SeatSet {
        voters(&self.room)
    }

    /// Who may sign now: the [`voters`](Self::voters), with the removed seats ignored
    /// (their signatures are skipped, neither counted nor refused).
    pub fn electorate(&self) -> Electorate {
        electorate(&self.room)
    }
}

fn voters(room: &Room) -> SeatSet {
    room.seats()
        .iter()
        .filter(|&s| !room.disconnected().contains(s))
        .collect()
}

fn electorate(room: &Room) -> Electorate {
    Electorate {
        voters: voters(room),
        ignored: room.removed().clone(),
    }
}

fn same_hand(room: &Room, motion: &'static str, got: u32) -> Result<(), ProtocolError> {
    let expected = room.hand_number();
    if got == expected {
        Ok(())
    } else {
        Err(ProtocolError::MotionHand {
            motion,
            expected,
            got,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{test_key, test_name};
    use crate::{
        HandoverMotion, KickMotion, KickReason, Quorum, TimeoutMotion, MAX_SNAPSHOT_BYTES,
    };
    use cipher_cards_core::testing::{HighCard, HighCardAction, HighCardOptions};
    use cipher_cards_core::{
        Card, Coins, DealerTask, Digest, GameId, Phase, Rank, Revealed, RoomError, RoomSettings,
        SeatSet, SlotId, Suit,
    };

    fn settings() -> RoomSettings {
        RoomSettings {
            game: GameId::new("high-card").unwrap(),
            options: HighCardOptions {
                stake: Coins::new(10),
            }
            .to_bytes()
            .unwrap(),
            starting_coins: Coins::new(100),
            rejoin_timeout_secs: 60,
            shuffle_rounds: None,
            stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
            connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
        }
    }

    fn genesis() -> RoomGenesis {
        RoomGenesis::new(
            settings(),
            test_key(0).verifying_key(),
            test_name(0),
            [42; 16],
        )
    }

    /// Fixed "shuffle": slot 0 = K♥, slot 1 = A♠.
    fn reveal(slots: &[SlotId]) -> Revealed {
        let cards = [
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
        ];
        slots
            .iter()
            .map(|&s| (s, cards[usize::from(s.index())]))
            .collect()
    }

    fn act(a: HighCardAction) -> RoomInput {
        RoomInput::Act(a.to_bytes().unwrap())
    }

    /// A session dealer that answers every message and report with fixed results and
    /// records what it was asked.
    struct Script {
        message: Result<(), String>,
        report: Result<(), String>,
        messages: Vec<(Seat, u32, Vec<u8>)>,
        reports: std::cell::RefCell<Vec<(Seat, u32, DealerTask, Revealed)>>,
        evidence: std::cell::RefCell<Vec<(Seat, u32, Vec<u8>)>>,
    }

    impl Script {
        /// `report` also answers kick evidence.
        fn new(message: Result<(), &str>, report: Result<(), &str>) -> Self {
            Script {
                message: message.map_err(String::from),
                report: report.map_err(String::from),
                messages: Vec::new(),
                reports: Default::default(),
                evidence: Default::default(),
            }
        }
    }

    impl DealerCheck for Script {
        fn message(&mut self, from: Seat, hand: u32, body: &[u8]) -> Result<(), String> {
            self.messages.push((from, hand, body.to_vec()));
            self.message.clone()
        }

        fn report(
            &self,
            reporter: Seat,
            hand: u32,
            task: &DealerTask,
            cards: &Revealed,
        ) -> Result<(), String> {
            self.reports
                .borrow_mut()
                .push((reporter, hand, task.clone(), cards.clone()));
            self.report.clone()
        }

        fn evidence(&self, offender: Seat, hand: u32, body: &[u8]) -> Result<(), String> {
            self.evidence
                .borrow_mut()
                .push((offender, hand, body.to_vec()));
            self.report.clone()
        }
    }

    /// Peers that all receive every envelope, in order, from the sequencer.
    struct Table {
        peers: Vec<Replica>,
    }

    impl Table {
        fn new(peers: usize) -> Self {
            let peers = (0..peers)
                .map(|_| Replica::new(genesis()).unwrap())
                .collect();
            Table { peers }
        }

        /// `seat` signs `input` with key `key` against the sequencer's log; every peer
        /// verifies and applies it.
        fn send(&mut self, key: u8, seat: u8, input: RoomInput) {
            let plugin = HighCard::plugin();
            let env = self.peers[0]
                .sign_next(&test_key(key), Seat(seat), &input)
                .unwrap();
            let wire = SignedEnvelope::from_bytes(&env.to_bytes().unwrap()).unwrap();
            for peer in &mut self.peers {
                peer.receive(&wire, &[&plugin]).unwrap();
            }
        }

        /// The sequencer reports the front dealer task done with its public cards.
        fn deal(&mut self) {
            let task = self.peers[0].room().dealer_task().unwrap().clone();
            let slots: Vec<SlotId> = task.public_slots().into_iter().collect();
            self.send(0, 0, RoomInput::DealerDone(reveal(&slots)));
        }

        fn hashes(&self) -> Vec<Digest> {
            self.peers
                .iter()
                .map(|p| p.room().state_hash().unwrap())
                .collect()
        }
    }

    /// Lobby, one hand of high card, a hand-end checkpoint, then a host drop with handover
    /// and rejoin.
    fn play_session(table: &mut Table) {
        table.send(
            1,
            1,
            RoomInput::Join {
                key: test_key(1).verifying_key(),
                name: test_name(1),
            },
        );
        table.send(0, 0, RoomInput::Start);
        assert!(matches!(
            table.peers[0].room().dealer_task(),
            Some(DealerTask::Deal(_))
        ));
        table.deal();
        table.send(0, 0, act(HighCardAction::Show));
        table.deal();
        table.send(1, 1, act(HighCardAction::Show));
        table.deal();
        assert_eq!(table.peers[0].room().hand_number(), 2);
    }

    #[test]
    fn two_peers_replay_a_session_to_the_same_state() {
        let mut table = Table::new(2);
        play_session(&mut table);
        let hashes = table.hashes();
        assert_eq!(hashes[0], hashes[1]);
        let room = table.peers[1].room();
        assert_eq!(room.balances().get(Seat(1)), Some(Coins::new(110)));
        assert_eq!(room.balances().get(Seat(0)), Some(Coins::new(90)));
        assert_eq!(table.peers[0].log(), table.peers[1].log());

        // Hand-end checkpoint: both peers record the same one and co-sign it.
        let mut cp0 = table.peers[0].checkpoint().unwrap();
        let cp1 = table.peers[1].checkpoint().unwrap();
        assert_eq!(cp0, cp1);
        let sig1 = {
            let mut mine = cp1.clone();
            mine.sign(Seat(1), &test_key(1)).unwrap()
        };
        cp0.sign(Seat(0), &test_key(0)).unwrap();
        cp0.add_signature(
            Seat(1),
            sig1,
            table.peers[0].keys(),
            &table.peers[0].electorate(),
        )
        .unwrap();
        for peer in &table.peers {
            cp0.verify_against(&peer.room_id(), peer.log()).unwrap();
            cp0.check_quorum(peer.keys(), &peer.electorate(), Quorum::All)
                .unwrap();
        }

        // The host drops; seat 1 reports it, takes over (the only voter left, so its own
        // signature is the majority) and seat 0 rejoins.
        table.send(1, 1, RoomInput::Disconnect(Seat(0)));
        assert_eq!(table.peers[1].room().host(), Some(Seat(1)));
        let log = table.peers[0].log();
        let mut handover = HandoverMotion::handover(Seat(1), log.len() - 1, log.head());
        let room_id = table.peers[0].room_id();
        let unsigned = handover.clone();
        handover.sign(&room_id, Seat(1), &test_key(1)).unwrap();
        let sig0 = unsigned
            .clone()
            .sign(&room_id, Seat(0), &test_key(0))
            .unwrap();
        assert_eq!(
            unsigned.clone().add_signature(
                &room_id,
                Seat(0),
                sig0,
                table.peers[0].keys(),
                &table.peers[0].electorate()
            ),
            Err(ProtocolError::NotEligible { seat: Seat(0) }),
            "the dropped host may not sign"
        );
        let env = table.peers[0]
            .sign_next(&test_key(1), Seat(1), &RoomInput::HostHandover(unsigned))
            .unwrap();
        assert_eq!(
            table.peers[1].receive(&env, &[&HighCard::plugin()]),
            Err(ProtocolError::NoQuorum {
                signed: 0,
                needed: 1
            })
        );
        table.send(1, 1, RoomInput::HostHandover(handover));
        table.send(0, 0, RoomInput::Reconnect);
        assert_eq!(*table.peers[0].room().phase(), Phase::Dealing);
        let hashes = table.hashes();
        assert_eq!(hashes[0], hashes[1]);

        // A third peer rebuilds the room from the log alone.
        let plugin = HighCard::plugin();
        let entries = table.peers[0].log().entries();
        let late = Replica::replay(genesis(), entries, &[&plugin]).unwrap();
        assert_eq!(late.room().state_hash().unwrap(), hashes[0]);
        assert_eq!(late.log().head(), table.peers[0].log().head());
        assert_eq!(late.keys(), table.peers[0].keys());
    }

    #[test]
    fn session_state_hash_is_pinned() {
        // Pins room + log encoding end to end; change only on purpose.
        // Last changed in M5: the room state counts the hand's dealer picks (the log is
        // unchanged). Before that in M4: the genesis and every `Join` carry a display name.
        let mut table = Table::new(1);
        play_session(&mut table);
        assert_eq!(
            table.hashes()[0].to_string(),
            "35879052d4d3028d0a45c73e16c1dacb1a1603d5a8f6d6aaefbd7c47530f454e"
        );
        assert_eq!(
            table.peers[0].log().head().to_string(),
            "9e0e0f7b15656366328f485565a4df0bc387335ec2b97366bac8fa05f1098105"
        );
    }

    #[test]
    fn replay_rejects_a_tampered_log() {
        let mut table = Table::new(1);
        play_session(&mut table);
        let plugin = HighCard::plugin();
        let mut entries = table.peers[0].log().entries().to_vec();
        // Swap seat 1's Show for a Fold inside the stored envelope.
        let mut env = SignedEnvelope::from_entry(&entries[5]).unwrap();
        assert_eq!(env.seat, Seat(1));
        env.payload = act(HighCardAction::Fold).to_bytes().unwrap();
        entries[5].payload = env.to_bytes().unwrap();
        assert_eq!(
            Replica::replay(genesis(), &entries, &[&plugin]).unwrap_err(),
            ProtocolError::BadSignature { seat: Seat(1) }
        );
        // Dropping an entry breaks the chain.
        let mut entries = table.peers[0].log().entries().to_vec();
        entries.remove(2);
        assert!(matches!(
            Replica::replay(genesis(), &entries, &[&plugin]),
            Err(ProtocolError::Seq { .. })
        ));
        // Another room's genesis.
        let mut other = genesis();
        other.nonce = [0; 16];
        assert_eq!(
            Replica::replay(other, table.peers[0].log().entries(), &[&plugin]).unwrap_err(),
            ProtocolError::WrongRoom
        );
    }

    #[test]
    fn swapped_seats_move_their_keys_and_replay() {
        let plugin = HighCard::plugin();
        let mut table = Table::new(3);
        for key in [1, 2] {
            table.send(
                key,
                key,
                RoomInput::Join {
                    key: test_key(key).verifying_key(),
                    name: test_name(key),
                },
            );
        }
        table.send(0, 0, RoomInput::SwapSeats(Seat(1), Seat(2)));
        let room = table.peers[2].room();
        assert_eq!(
            room.name(Seat(1)).unwrap().to_string(),
            test_name(2).as_str()
        );
        let keys = table.peers[2].keys();
        assert_eq!(keys.seat_of(&test_key(2).verifying_key()), Some(Seat(1)));
        assert_eq!(keys.seat_of(&test_key(1).verifying_key()), Some(Seat(2)));

        // A player signing as their old seat is refused; as the new one, accepted.
        let peer = &mut table.peers[0];
        let stale = peer
            .sign_next(&test_key(2), Seat(2), &RoomInput::Leave)
            .unwrap();
        assert!(matches!(
            peer.receive(&stale, &[&plugin]),
            Err(ProtocolError::BadSignature { .. })
        ));
        // Only the host swaps, and only seated seats.
        let not_host = peer
            .sign_next(
                &test_key(2),
                Seat(1),
                &RoomInput::SwapSeats(Seat(0), Seat(1)),
            )
            .unwrap();
        assert_eq!(
            peer.receive(&not_host, &[&plugin]),
            Err(RoomError::NotHost(Seat(1)).into())
        );
        let empty = peer
            .sign_next(
                &test_key(0),
                Seat(0),
                &RoomInput::SwapSeats(Seat(1), Seat(7)),
            )
            .unwrap();
        assert_eq!(
            peer.receive(&empty, &[&plugin]),
            Err(ProtocolError::UnknownSeat(Seat(7)))
        );
        assert_eq!(peer.keys().len(), 3);

        // The host swaps itself: it signs as seat 2 from then on, and still hosts.
        table.send(0, 0, RoomInput::SwapSeats(Seat(0), Seat(2)));
        assert_eq!(table.peers[1].room().host(), Some(Seat(2)));
        table.send(1, 0, RoomInput::Leave);
        table.send(2, 1, RoomInput::Leave);
        table.send(
            2,
            0,
            RoomInput::Join {
                key: test_key(2).verifying_key(),
                name: test_name(2),
            },
        );
        table.send(0, 2, RoomInput::Start);
        let hashes = table.hashes();
        assert!(hashes.iter().all(|h| *h == hashes[0]));
        let replayed =
            Replica::replay(genesis(), table.peers[0].log().entries(), &[&plugin]).unwrap();
        assert_eq!(replayed.room().state_hash().unwrap(), hashes[0]);
        assert_eq!(replayed.keys(), table.peers[0].keys());
    }

    #[test]
    fn rejected_inputs_change_nothing() {
        let plugin = HighCard::plugin();
        let mut peer = Replica::new(genesis()).unwrap();
        let before = (peer.room().state_hash().unwrap(), peer.log().head());
        let unchanged = |peer: &Replica| {
            assert_eq!(
                (peer.room().state_hash().unwrap(), peer.log().head()),
                before
            );
            assert_eq!(peer.keys().len(), 1);
        };
        let send = |peer: &mut Replica, key: u8, seat: u8, input: RoomInput| {
            let env = peer.sign_next(&test_key(key), Seat(seat), &input).unwrap();
            peer.receive(&env, &[&plugin])
        };
        let join = |key: u8| RoomInput::Join {
            key: test_key(key).verifying_key(),
            name: test_name(key),
        };

        // The room assigns seat 1, not 3: the join is undone.
        assert_eq!(
            send(&mut peer, 1, 3, join(1)),
            Err(ProtocolError::JoinSeat {
                claimed: Seat(3),
                assigned: Seat(1)
            })
        );
        unchanged(&peer);
        // Joining twice with the creator's key.
        assert_eq!(
            send(&mut peer, 0, 1, join(0)),
            Err(ProtocolError::KeyInUse(Seat(0)))
        );
        unchanged(&peer);

        send(&mut peer, 1, 1, join(1)).unwrap();
        let before = (peer.room().state_hash().unwrap(), peer.log().head());
        let same = |peer: &Replica| {
            assert_eq!(
                (peer.room().state_hash().unwrap(), peer.log().head()),
                before
            );
        };
        assert_eq!(
            send(&mut peer, 1, 1, RoomInput::Start),
            Err(ProtocolError::Room(RoomError::NotHost(Seat(1))))
        );
        same(&peer);
        let env = peer
            .sign_next(&test_key(0), Seat(0), &RoomInput::Start)
            .unwrap();
        assert_eq!(
            peer.receive(&env, &[]),
            Err(ProtocolError::UnknownGame(
                GameId::new("high-card").unwrap()
            ))
        );
        same(&peer);
        let head = peer.log().head();
        assert_eq!(
            send(
                &mut peer,
                1,
                1,
                RoomInput::HostHandover(HandoverMotion::handover(Seat(1), 0, head))
            ),
            Err(ProtocolError::HandoverMismatch)
        );
        same(&peer);

        send(&mut peer, 0, 0, RoomInput::Start).unwrap();
        send(&mut peer, 1, 1, RoomInput::Disconnect(Seat(0))).unwrap();
        // A disconnected seat cannot report others.
        assert_eq!(
            send(
                &mut peer,
                0,
                0,
                RoomInput::Timeout(TimeoutMotion::timeout(Seat(1), 1))
            ),
            Err(ProtocolError::NotAuthorized {
                seat: Seat(0),
                input: "timeout"
            })
        );
        // Handover must name the entry right before it.
        let head = peer.log().head();
        assert_eq!(
            send(
                &mut peer,
                1,
                1,
                RoomInput::HostHandover(HandoverMotion::handover(Seat(1), 0, head))
            ),
            Err(ProtocolError::HandoverMismatch)
        );
    }

    #[test]
    fn freed_lobby_seat_takes_a_new_key() {
        let plugin = HighCard::plugin();
        let mut peer = Replica::new(genesis()).unwrap();
        for (key, seat, input) in [
            (
                1,
                1,
                RoomInput::Join {
                    key: test_key(1).verifying_key(),
                    name: test_name(1),
                },
            ),
            (1, 1, RoomInput::Leave),
            (
                2,
                1,
                RoomInput::Join {
                    key: test_key(2).verifying_key(),
                    name: test_name(2),
                },
            ),
        ] {
            let env = peer.sign_next(&test_key(key), Seat(seat), &input).unwrap();
            peer.receive(&env, &[&plugin]).unwrap();
        }
        assert_eq!(peer.keys().get(Seat(1)), Some(&test_key(2).verifying_key()));
        assert_eq!(peer.room().seats(), &SeatSet::first_n(2));
    }

    #[test]
    fn names_come_from_the_genesis_and_the_signed_joins() {
        let plugin = HighCard::plugin();
        let name = |s| cipher_cards_core::DisplayName::new(s).unwrap();
        let mut peer = Replica::new(genesis()).unwrap();
        assert_eq!(peer.room().name(Seat(0)).unwrap().to_string(), "Player 0");
        let join = |key: u8, name| RoomInput::Join {
            key: test_key(key).verifying_key(),
            name,
        };
        for (key, input) in [(1, join(1, name("player 0"))), (2, join(2, name("Bea")))] {
            let env = peer.sign_next(&test_key(key), Seat(key), &input).unwrap();
            peer.receive(&env, &[&plugin]).unwrap();
        }
        let shown: Vec<String> = peer
            .room()
            .names()
            .values()
            .map(|n| n.to_string())
            .collect();
        assert_eq!(shown, ["Player 0", "player 0 (2)", "Bea"]);
        // A late peer derives the same numbering from the log.
        let late = Replica::replay(genesis(), peer.log().entries(), &[&plugin]).unwrap();
        assert_eq!(late.room().names(), peer.room().names());
        assert_eq!(late.room().state_hash(), peer.room().state_hash());
    }

    fn dealer(hand: u32, body: &[u8]) -> RoomInput {
        RoomInput::Dealer {
            hand,
            body: body.to_vec(),
        }
    }

    #[test]
    fn dealer_messages_are_logged_replayed_and_checkpointed() {
        let mut table = Table::new(2);
        table.send(
            1,
            1,
            RoomInput::Join {
                key: test_key(1).verifying_key(),
                name: test_name(1),
            },
        );
        table.send(0, 0, RoomInput::Start);
        let state = table.hashes()[0];
        // Key setup: both seats publish before the deal; the room itself does not change.
        table.send(0, 0, dealer(1, b"key 0"));
        table.send(1, 1, dealer(1, b"key 1"));
        table.send(1, 1, dealer(1, b"key 1"));
        assert_eq!(table.hashes(), vec![state, state]);
        let want = vec![
            (Seat(0), b"key 0".to_vec()),
            (Seat(1), b"key 1".to_vec()),
            (Seat(1), b"key 1".to_vec()),
        ];
        for peer in &table.peers {
            assert_eq!(peer.dealer_messages(1).unwrap(), want);
            assert!(peer.dealer_messages(2).unwrap().is_empty());
        }
        // Dealer messages are allowed while playing too, then the hand ends.
        table.deal();
        table.send(1, 1, dealer(1, b"share"));
        table.send(0, 0, act(HighCardAction::Show));
        table.deal();
        table.send(1, 1, act(HighCardAction::Show));
        table.deal();
        assert_eq!(table.peers[0].room().hand_number(), 2);
        assert_eq!(table.peers[0].dealer_messages(1).unwrap().len(), 4);

        // A late peer replays the same transcript, and the checkpoint commits to it.
        let plugin = HighCard::plugin();
        let entries = table.peers[0].log().entries().to_vec();
        let late = Replica::replay(genesis(), &entries, &[&plugin]).unwrap();
        assert_eq!(
            late.dealer_messages(1).unwrap(),
            table.peers[1].dealer_messages(1).unwrap()
        );
        let cp = table.peers[0].checkpoint().unwrap();
        assert_eq!(cp.head, late.log().head());
        assert_eq!(
            table.peers[0].log().head().to_string(),
            "425d442ce7dfe15554546c7dd5222ab4311e6400ac26f11f6afd34936157409f"
        );
        // Swapping a logged dealer body breaks the signature on replay.
        let mut tampered = entries;
        let mut env = SignedEnvelope::from_entry(&tampered[2]).unwrap();
        env.payload = dealer(1, b"evil 0").to_bytes().unwrap();
        tampered[2].payload = env.to_bytes().unwrap();
        assert_eq!(
            Replica::replay(genesis(), &tampered, &[&plugin]).unwrap_err(),
            ProtocolError::BadSignature { seat: Seat(0) }
        );
    }

    #[test]
    fn dealer_messages_need_a_live_hand_a_seated_signer_and_a_passing_check() {
        let plugin = HighCard::plugin();
        let mut peer = Replica::new(genesis()).unwrap();
        let sign = |peer: &Replica, key: u8, seat: u8, input: &RoomInput| {
            peer.sign_next(&test_key(key), Seat(seat), input).unwrap()
        };
        let snapshot = |peer: &Replica| (peer.room().state_hash().unwrap(), peer.log().head());

        // Lobby: no hand yet.
        let env = sign(&peer, 0, 0, &dealer(0, b"x"));
        assert_eq!(
            peer.receive(&env, &[&plugin]),
            Err(ProtocolError::NoHand { phase: "lobby" })
        );
        for input in [
            RoomInput::Join {
                key: test_key(1).verifying_key(),
                name: test_name(1),
            },
            RoomInput::Start,
        ] {
            let (key, seat) = if matches!(input, RoomInput::Start) {
                (0, 0)
            } else {
                (1, 1)
            };
            let env = sign(&peer, key, seat, &input);
            // The dealer check runs for dealer messages and reports only.
            let mut never = Script::new(Err("never"), Err("never"));
            peer.receive_checked(&env, &[&plugin], &mut never).unwrap();
            assert!(never.messages.is_empty() && never.reports.borrow().is_empty());
        }
        let before = snapshot(&peer);

        // Wrong hand, unknown signer.
        let env = sign(&peer, 0, 0, &dealer(2, b"x"));
        assert_eq!(
            peer.receive(&env, &[&plugin]),
            Err(ProtocolError::DealerHand {
                expected: 1,
                got: 2
            })
        );
        let env = sign(&peer, 4, 4, &dealer(1, b"x"));
        assert_eq!(
            peer.receive(&env, &[&plugin]),
            Err(ProtocolError::UnknownSeat(Seat(4)))
        );
        // The session's dealer refuses the body: rejected, nothing changes.
        let env = sign(&peer, 1, 1, &dealer(1, b"bad proof"));
        let mut refuse = Script::new(Err("proof does not verify"), Ok(()));
        let result = peer.receive_checked(&env, &[&plugin], &mut refuse);
        assert_eq!(
            result,
            Err(ProtocolError::Dealer {
                seat: Seat(1),
                reason: "proof does not verify".into()
            })
        );
        assert_eq!(refuse.messages, [(Seat(1), 1, b"bad proof".to_vec())]);
        assert_eq!(snapshot(&peer), before);
        // ... and accepted once the check passes.
        peer.receive_checked(&env, &[&plugin], NoDealerCheck)
            .unwrap();
        assert_eq!(peer.room().state_hash().unwrap(), before.0);
        assert_ne!(peer.log().head(), before.1);

        // A disconnected seat may not send (the room is paused); the others still may.
        let env = sign(&peer, 0, 0, &RoomInput::Disconnect(Seat(1)));
        peer.receive(&env, &[&plugin]).unwrap();
        assert!(matches!(peer.room().phase(), Phase::Paused { .. }));
        let env = sign(&peer, 1, 1, &dealer(1, b"x"));
        assert_eq!(
            peer.receive(&env, &[&plugin]),
            Err(ProtocolError::NotAuthorized {
                seat: Seat(1),
                input: "dealer message"
            })
        );
        let env = sign(&peer, 0, 0, &dealer(1, b"x"));
        peer.receive(&env, &[&plugin]).unwrap();

        // After the hand is aborted there is no hand to talk about.
        let mut timeout = TimeoutMotion::timeout(Seat(1), 1);
        timeout
            .sign(&peer.room_id(), Seat(0), &test_key(0))
            .unwrap();
        let env = sign(&peer, 0, 0, &RoomInput::Timeout(timeout));
        peer.receive(&env, &[&plugin]).unwrap();
        let phase = peer.room().phase().name();
        let env = sign(&peer, 0, 0, &dealer(1, b"x"));
        assert_eq!(
            peer.receive(&env, &[&plugin]),
            Err(ProtocolError::NoHand { phase })
        );
    }

    #[test]
    fn dealer_reports_are_checked_by_the_session_dealer_once_the_room_would_take_them() {
        let plugin = HighCard::plugin();
        let mut peer = Replica::new(genesis()).unwrap();
        let sign = |peer: &Replica, key: u8, seat: u8, input: &RoomInput| {
            peer.sign_next(&test_key(key), Seat(seat), input).unwrap()
        };
        let snapshot = |peer: &Replica| (peer.room().state_hash().unwrap(), peer.log().head());
        let join = RoomInput::Join {
            key: test_key(1).verifying_key(),
            name: test_name(1),
        };
        for (key, input) in [(1, join), (0, RoomInput::Start)] {
            let env = sign(&peer, key, key, &input);
            peer.receive(&env, &[&plugin]).unwrap();
        }
        // The initial deal is private: its report names no card.
        let task = peer.room().dealer_task().unwrap().clone();
        assert!(task.public_slots().is_empty());
        let before = snapshot(&peer);

        // Reports the room rejects anyway get the room's error; the dealer is not asked.
        let mut refuse = Script::new(Ok(()), Err("cards differ from the shares"));
        let wrong_slots = sign(&peer, 1, 1, &RoomInput::DealerDone(reveal(&[SlotId(0)])));
        assert_eq!(
            peer.receive_checked(&wrong_slots, &[&plugin], &mut refuse),
            Err(ProtocolError::Room(RoomError::RevealMismatch))
        );
        let outsider = sign(&peer, 4, 4, &RoomInput::DealerDone(Revealed::new()));
        assert_eq!(
            peer.receive_checked(&outsider, &[&plugin], &mut refuse),
            Err(ProtocolError::UnknownSeat(Seat(4)))
        );
        assert!(refuse.reports.borrow().is_empty());

        // A report the room would take is the dealer's call: rejected, nothing changes.
        let report = sign(&peer, 1, 1, &RoomInput::DealerDone(Revealed::new()));
        assert_eq!(
            peer.receive_checked(&report, &[&plugin], &mut refuse),
            Err(ProtocolError::Dealer {
                seat: Seat(1),
                reason: "cards differ from the shares".into()
            })
        );
        assert_eq!(
            *refuse.reports.borrow(),
            [(Seat(1), 1, task.clone(), Revealed::new())]
        );
        assert!(refuse.messages.is_empty());
        assert_eq!(snapshot(&peer), before);
        // `receive` trusts it; a passing check accepts it too.
        let mut trusting = Replica::replay(genesis(), peer.log().entries(), &[&plugin]).unwrap();
        trusting.receive(&report, &[&plugin]).unwrap();
        let mut accept = Script::new(Err("unused"), Ok(()));
        peer.receive_checked(&report, &[&plugin], &mut accept)
            .unwrap();
        assert_eq!(accept.reports.borrow().len(), 1);
        assert_eq!(peer.room().dealer_task(), None);
        assert_eq!(snapshot(&peer), snapshot(&trusting));

        // A disconnected reporter is refused by the protocol before the dealer is asked.
        let env = sign(&peer, 0, 0, &act(HighCardAction::Show));
        peer.receive(&env, &[&plugin]).unwrap();
        let env = sign(&peer, 0, 0, &RoomInput::Disconnect(Seat(1)));
        peer.receive(&env, &[&plugin]).unwrap();
        let slots: Vec<SlotId> = peer
            .room()
            .dealer_task()
            .unwrap()
            .public_slots()
            .into_iter()
            .collect();
        let late = sign(&peer, 1, 1, &RoomInput::DealerDone(reveal(&slots)));
        let mut refuse = Script::new(Ok(()), Err("never"));
        assert!(matches!(
            peer.receive_checked(&late, &[&plugin], &mut refuse),
            Err(ProtocolError::NotAuthorized { .. })
        ));
        assert!(refuse.reports.borrow().is_empty());
    }

    /// Seats 0–2 seated, hand 1 dealing.
    fn three_seats() -> Replica {
        let plugin = HighCard::plugin();
        let mut peer = Replica::new(genesis()).unwrap();
        for (key, input) in [(1, join(1)), (2, join(2)), (0, RoomInput::Start)] {
            let env = peer.sign_next(&test_key(key), Seat(key), &input).unwrap();
            peer.receive(&env, &[&plugin]).unwrap();
        }
        peer
    }

    fn join(key: u8) -> RoomInput {
        RoomInput::Join {
            key: test_key(key).verifying_key(),
            name: test_name(key),
        }
    }

    fn motion(peer: &Replica, target: u8, reason: KickReason, signers: &[u8]) -> KickMotion {
        let mut motion = KickMotion::kick(Seat(target), peer.room().hand_number(), reason);
        for &s in signers {
            motion.sign(&peer.room_id(), Seat(s), &test_key(s)).unwrap();
        }
        motion
    }

    #[test]
    fn a_kick_needs_a_majority_of_the_other_voters_and_nobody_else() {
        let plugin = HighCard::plugin();
        let mut peer = three_seats();
        let send = |peer: &mut Replica, key: u8, input: RoomInput| {
            let env = peer.sign_next(&test_key(key), Seat(key), &input).unwrap();
            peer.receive(&env, &[&plugin])
        };
        let snapshot = |peer: &Replica| (peer.room().state_hash().unwrap(), peer.log().head());
        let before = snapshot(&peer);
        // Voters on kicking seat 2 are seats 0 and 1; a majority of 2 is both.
        let kick = |m: KickMotion| RoomInput::Kick(m);
        let short = motion(&peer, 2, KickReason::Stall, &[0]);
        assert_eq!(
            send(&mut peer, 0, kick(short)),
            Err(ProtocolError::NoQuorum {
                signed: 1,
                needed: 2
            })
        );
        // The target, an unseated seat number and a spectator key never count: refused.
        let mut padded = motion(&peer, 2, KickReason::Stall, &[0, 1]);
        padded.sign(&peer.room_id(), Seat(2), &test_key(2)).unwrap();
        assert_eq!(
            send(&mut peer, 0, kick(padded)),
            Err(ProtocolError::NotEligible { seat: Seat(2) })
        );
        let mut spectator = motion(&peer, 2, KickReason::Stall, &[0, 1]);
        spectator
            .sign(&peer.room_id(), Seat(9), &test_key(9))
            .unwrap();
        assert_eq!(
            send(&mut peer, 0, kick(spectator)),
            Err(ProtocolError::NotEligible { seat: Seat(9) })
        );
        let mut stale = motion(&peer, 2, KickReason::Stall, &[]);
        stale.body.hand = 2;
        stale.sign(&peer.room_id(), Seat(0), &test_key(0)).unwrap();
        stale.sign(&peer.room_id(), Seat(1), &test_key(1)).unwrap();
        assert_eq!(
            send(&mut peer, 0, kick(stale)),
            Err(ProtocolError::MotionHand {
                motion: "kick",
                expected: 1,
                got: 2
            })
        );
        // A spectator cannot sequence anything: it holds no seat key.
        let env = peer
            .sign_next(&test_key(9), Seat(9), &act(HighCardAction::Show))
            .unwrap();
        assert_eq!(
            peer.receive(&env, &[&plugin]),
            Err(ProtocolError::UnknownSeat(Seat(9)))
        );
        assert_eq!(snapshot(&peer), before);

        let cosigned = motion(&peer, 2, KickReason::Stall, &[0, 1]);
        send(&mut peer, 1, kick(cosigned)).unwrap();
        assert_eq!(*peer.room().phase(), Phase::HandAborted);
        assert!(peer.room().removed().contains(Seat(2)));
        assert_eq!(peer.voters(), SeatSet::first_n(2));

        // The kicked seat is banned: anything it signs is rejected, and so is a join with
        // its key. Its signatures on checkpoints and motions are ignored: never counted,
        // never failing them.
        send(&mut peer, 0, RoomInput::NextHand).unwrap();
        let removed = Err(ProtocolError::Room(RoomError::Removed(Seat(2))));
        assert_eq!(send(&mut peer, 2, act(HighCardAction::Show)), removed);
        assert_eq!(send(&mut peer, 2, dealer(2, b"x")), removed);
        assert_eq!(send(&mut peer, 2, RoomInput::Reconnect), removed);
        let rejoin = peer.sign_next(&test_key(2), Seat(3), &join(2)).unwrap();
        assert_eq!(peer.receive(&rejoin, &[&plugin]), removed);
        let mut cp = peer.checkpoint().unwrap();
        let sig = cp.clone().sign(Seat(2), &test_key(2)).unwrap();
        cp.add_signature(Seat(2), sig, peer.keys(), &peer.electorate())
            .unwrap();
        assert!(cp.sigs.is_empty(), "dropped, not stored");
        cp.sigs.insert(Seat(2), sig);
        assert_eq!(
            cp.check_quorum(peer.keys(), &peer.electorate(), Quorum::All),
            Err(ProtocolError::NoQuorum {
                signed: 0,
                needed: 2
            })
        );
        cp.sign(Seat(0), &test_key(0)).unwrap();
        cp.sign(Seat(1), &test_key(1)).unwrap();
        assert_eq!(
            cp.check_quorum(peer.keys(), &peer.electorate(), Quorum::All),
            Ok(())
        );
        // Kicking seat 1 now needs seat 0 (the only other voter); seat 2 does not count.
        let by_kicked = motion(&peer, 1, KickReason::Stall, &[2]);
        assert_eq!(
            send(&mut peer, 0, kick(by_kicked)),
            Err(ProtocolError::NoQuorum {
                signed: 0,
                needed: 1
            })
        );
    }

    #[test]
    fn a_timeout_needs_a_majority_of_the_connected_seats() {
        let plugin = HighCard::plugin();
        let mut peer = three_seats();
        let send = |peer: &mut Replica, key: u8, input: RoomInput| {
            let env = peer.sign_next(&test_key(key), Seat(key), &input).unwrap();
            peer.receive(&env, &[&plugin])
        };
        let room_id = peer.room_id();
        let timeout = |hand: u32, signers: &[u8]| {
            let mut motion = TimeoutMotion::timeout(Seat(2), hand);
            for &s in signers {
                motion.sign(&room_id, Seat(s), &test_key(s)).unwrap();
            }
            RoomInput::Timeout(motion)
        };
        send(&mut peer, 0, RoomInput::Disconnect(Seat(2))).unwrap();
        let before = (peer.room().state_hash().unwrap(), peer.log().head());
        // Voters are seats 0 and 1; seat 2 (disconnected, the target) may not sign.
        assert_eq!(
            send(&mut peer, 0, timeout(1, &[0])),
            Err(ProtocolError::NoQuorum {
                signed: 1,
                needed: 2
            })
        );
        assert_eq!(
            send(&mut peer, 0, timeout(1, &[0, 1, 2])),
            Err(ProtocolError::NotEligible { seat: Seat(2) })
        );
        assert_eq!(
            send(&mut peer, 0, timeout(2, &[0, 1])),
            Err(ProtocolError::MotionHand {
                motion: "timeout",
                expected: 1,
                got: 2
            })
        );
        assert_eq!(
            send(&mut peer, 2, timeout(1, &[0, 1])),
            Err(ProtocolError::NotAuthorized {
                seat: Seat(2),
                input: "timeout"
            })
        );
        assert_eq!(
            (peer.room().state_hash().unwrap(), peer.log().head()),
            before
        );
        send(&mut peer, 1, timeout(1, &[0, 1])).unwrap();
        assert!(peer.room().removed().contains(Seat(2)));
        assert_eq!(*peer.room().phase(), Phase::HandAborted);
        assert_eq!(
            send(&mut peer, 2, RoomInput::Reconnect),
            Err(ProtocolError::Room(RoomError::Removed(Seat(2))))
        );
    }

    #[test]
    fn removals_record_the_hand_and_cause_and_replay() {
        let plugin = HighCard::plugin();
        let mut peer = Replica::new(genesis()).unwrap();
        let send = |peer: &mut Replica, key: u8, seat: u8, input: RoomInput| {
            let env = peer.sign_next(&test_key(key), Seat(seat), &input).unwrap();
            peer.receive(&env, &[&plugin])
        };
        // Leaving the lobby frees the seat and removes nobody.
        for key in 1..=4 {
            send(&mut peer, key, key, join(key)).unwrap();
        }
        send(&mut peer, 4, 4, RoomInput::Leave).unwrap();
        send(&mut peer, 0, 0, RoomInput::Start).unwrap();
        assert_eq!(peer.removals(), []);
        let room_id = peer.room_id();
        send(&mut peer, 0, 0, RoomInput::Disconnect(Seat(3))).unwrap();
        let mut timeout = TimeoutMotion::timeout(Seat(3), 1);
        for s in [0, 1] {
            timeout.sign(&room_id, Seat(s), &test_key(s)).unwrap();
        }
        send(&mut peer, 0, 0, RoomInput::Timeout(timeout)).unwrap();
        send(&mut peer, 0, 0, RoomInput::NextHand).unwrap();
        let kick = motion(&peer, 2, KickReason::Stall, &[0, 1]);
        send(&mut peer, 0, 0, RoomInput::Kick(kick)).unwrap();
        send(&mut peer, 0, 0, RoomInput::NextHand).unwrap();
        send(&mut peer, 1, 1, RoomInput::Leave).unwrap();
        let record = |seat: u8, hand: u32, cause: RemovalCause| RemovalRecord {
            seat: Seat(seat),
            hand,
            was_host: false,
            cause,
        };
        let expected = [
            record(3, 1, RemovalCause::TimedOut),
            record(2, 2, RemovalCause::Kicked(KickReason::Stall)),
            record(1, 3, RemovalCause::Left),
        ];
        assert_eq!(peer.removals(), expected);
        let seats: SeatSet = expected.iter().map(|r| r.seat).collect();
        assert_eq!(peer.room().removed(), &seats);
        let replayed = Replica::replay(genesis(), peer.log().entries(), &[&plugin]).unwrap();
        assert_eq!(replayed.removals(), expected);
    }

    #[test]
    fn an_illegal_action_kick_needs_an_action_illegal_at_its_own_position() {
        let plugin = HighCard::plugin();
        let mut peer = three_seats();
        let send = |peer: &mut Replica, key: u8, input: RoomInput| {
            let env = peer.sign_next(&test_key(key), Seat(key), &input).unwrap();
            peer.receive(&env, &[&plugin])
        };
        let task = peer.room().dealer_task().unwrap().clone();
        let slots: Vec<SlotId> = task.public_slots().into_iter().collect();
        send(&mut peer, 0, RoomInput::DealerDone(reveal(&slots))).unwrap();
        let show = act(HighCardAction::Show);
        let RoomInput::Act(show_bytes) = &show else {
            unreachable!()
        };
        let turn = (0..3)
            .find(|&s| peer.check_action(Seat(s), show_bytes).is_ok())
            .unwrap();
        let (cheat, other) = ((turn + 1) % 3, (turn + 2) % 3);
        assert!(peer.check_action(Seat(cheat), show_bytes).is_err());
        let head = peer.room().state_hash().unwrap();
        let sign = |peer: &Replica, key: u8, seat: u8, input: &RoomInput| {
            peer.sign_next(&test_key(key), Seat(seat), input).unwrap()
        };
        let kick = |peer: &Replica, target: u8, evidence: SignedEnvelope| {
            let signers: Vec<u8> = (0..3).filter(|&s| s != target).collect();
            let reason = KickReason::IllegalAction(Box::new(evidence));
            RoomInput::Kick(motion(peer, target, reason, &signers))
        };
        let refused = |peer: &mut Replica, target: u8, evidence: SignedEnvelope| {
            let signer = if target == 0 { 1 } else { 0 };
            let input = kick(peer, target, evidence);
            match send(peer, signer, input) {
                Err(ProtocolError::BadEvidence { seat, reason }) => {
                    assert_eq!(seat, Seat(target));
                    reason
                }
                other => panic!("not refused as evidence: {other:?}"),
            }
        };

        // A legal action, another signer, a forgery, an input other than an action, and a
        // position not reached yet prove nothing.
        let legal = sign(&peer, turn, turn, &show);
        let reason = refused(&mut peer, turn, legal.clone());
        assert_eq!(reason, "the action is legal at its log position");
        let theirs = sign(&peer, other, other, &show);
        let reason = refused(&mut peer, cheat, theirs);
        assert_eq!(reason, "not signed as the target");
        let forged = sign(&peer, other, cheat, &show);
        assert!(refused(&mut peer, cheat, forged).starts_with("not valid at its log position"));
        let next_hand = sign(&peer, cheat, cheat, &RoomInput::NextHand);
        assert_eq!(refused(&mut peer, cheat, next_hand), "not a game action");
        let ahead = SignedEnvelope::sign(
            &test_key(cheat),
            peer.room_id(),
            peer.log().len() + 1,
            peer.log().head(),
            Seat(cheat),
            show.to_bytes().unwrap(),
        )
        .unwrap();
        assert_eq!(
            refused(&mut peer, cheat, ahead),
            "from a log position this peer has not reached"
        );

        // A stale action (legal where it was signed, but another input took its place) and
        // a resend of a logged one are no evidence either.
        let fold = sign(&peer, turn, turn, &act(HighCardAction::Fold));
        let out_of_turn = sign(&peer, cheat, cheat, &show);
        peer.receive(&legal, &[&plugin]).unwrap();
        assert_eq!(
            refused(&mut peer, turn, fold),
            "the action is legal at its log position"
        );
        assert_eq!(
            refused(&mut peer, turn, legal),
            "the action is legal at its log position"
        );
        assert_ne!(peer.room().state_hash().unwrap(), head);

        // The out-of-turn action is evidence even after the log moved on: the kick passes
        // and is recorded with its reason.
        let input = kick(&peer, cheat, out_of_turn.clone());
        send(&mut peer, other, input).unwrap();
        assert!(peer.room().removed().contains(Seat(cheat)));
        assert_eq!(
            peer.removals().last().map(|r| &r.cause),
            Some(&RemovalCause::Kicked(KickReason::IllegalAction(Box::new(
                out_of_turn
            ))))
        );
        let replayed = Replica::replay(genesis(), peer.log().entries(), &[&plugin]).unwrap();
        assert_eq!(replayed.removals(), peer.removals());
    }

    /// A sequencer replica and an untrimmed copy that takes the same envelopes.
    struct Trimming {
        peer: Replica,
        full: Replica,
    }

    impl Trimming {
        fn send(&mut self, key: u8, input: &RoomInput) -> Result<(), ProtocolError> {
            let plugin = HighCard::plugin();
            let env = self.peer.sign_next(&test_key(key), Seat(key), input)?;
            self.peer.receive(&env, &[&plugin])?;
            self.full.receive(&env, &[&plugin])
        }

        /// The voter whose turn it is to show, if any.
        fn turn(&mut self) -> Option<u8> {
            let RoomInput::Act(show) = act(HighCardAction::Show) else {
                unreachable!()
            };
            (0..3).find(|&s| self.peer.check_action(Seat(s), &show).is_ok())
        }

        /// Deals and shows until the hand ends.
        fn play_hand(&mut self) {
            let hand = self.peer.room().hand_number();
            while self.peer.room().hand_number() == hand
                && matches!(self.peer.room().phase(), Phase::Dealing | Phase::Playing)
            {
                if let Some(task) = self.peer.room().dealer_task() {
                    let cards: Revealed = task
                        .public_slots()
                        .into_iter()
                        .map(|s| {
                            let index = u8::try_from(s.index()).unwrap();
                            (s, Card::from_index(index).unwrap())
                        })
                        .collect();
                    self.send(0, &RoomInput::DealerDone(cards)).unwrap();
                } else {
                    let turn = self.turn().unwrap();
                    self.send(turn, &act(HighCardAction::Show)).unwrap();
                }
            }
        }

        /// Every voter signs the sequencer's checkpoint, which it confirms; the untrimmed
        /// copy records the same checkpoint.
        fn cosign(&mut self) -> SignedCheckpoint {
            let mut cp = self.peer.checkpoint().unwrap();
            assert_eq!(self.full.checkpoint().unwrap(), cp);
            for seat in self.peer.voters().iter() {
                cp.sign(seat, &test_key(seat.0)).unwrap();
            }
            self.peer.confirm_checkpoint(&cp, Quorum::All).unwrap();
            cp
        }

        fn trim(&mut self) -> Option<u64> {
            self.peer.trim(&[&HighCard::plugin()]).unwrap()
        }
    }

    /// Hand 1 played, seat 2 kicked in hand 2, hand 3 played, hand 4 dealing: the log is
    /// trimmed to the end of hand 2, after the kick.
    fn trimmed() -> (Trimming, [SignedCheckpoint; 3]) {
        let mut t = Trimming {
            peer: three_seats(),
            full: three_seats(),
        };
        t.play_hand();
        let cp1 = t.cosign();
        assert_eq!(t.trim(), None, "one hand of slack");
        let kick = motion(&t.peer, 2, KickReason::Stall, &[0, 1]);
        t.send(0, &RoomInput::Kick(kick)).unwrap();
        assert_eq!(*t.peer.room().phase(), Phase::HandAborted);
        let cp2 = t.cosign();
        assert_eq!(t.trim(), Some(cp1.checkpoint.seq));
        t.send(0, &RoomInput::NextHand).unwrap();
        t.play_hand();
        let cp3 = t.cosign();
        assert_eq!(t.trim(), Some(cp2.checkpoint.seq));
        assert_eq!(t.peer.room().hand_number(), 4);
        (t, [cp1, cp2, cp3])
    }

    #[test]
    fn a_trimmed_log_keeps_one_hand_and_a_snapshot_joiner_matches_a_genesis_replay() {
        let plugin = HighCard::plugin();
        let (t, [_, cp2, cp3]) = trimmed();
        let log = t.peer.log();
        assert_eq!(log.base(), cp2.checkpoint.seq + 1);
        assert_eq!(log.len(), t.full.log().len());
        assert_eq!(log.head(), t.full.log().head());
        assert!(log.entries().len() < t.full.log().entries().len());
        let snapshot = t.peer.snapshot().unwrap();
        assert_eq!(snapshot.checkpoint, cp2);
        assert_eq!(snapshot.removals.len(), 1);

        // A joiner from the snapshot and one replaying from the genesis reach the same
        // replica, the kick from before the trim included.
        let wire = RoomSnapshot::from_bytes(&snapshot.to_bytes().unwrap()).unwrap();
        let joiner =
            Replica::replay_from(genesis(), Some(&wire), log.entries(), &[&plugin]).unwrap();
        let replayed = Replica::replay(genesis(), t.full.log().entries(), &[&plugin]).unwrap();
        for other in [&joiner, &replayed] {
            assert_eq!(other.room().state_hash(), t.peer.room().state_hash());
            assert_eq!(other.log().head(), t.peer.log().head());
            assert_eq!(other.keys(), t.peer.keys());
            assert_eq!(other.removals(), t.peer.removals());
        }
        assert_eq!(
            joiner.removals()[0].cause,
            RemovalCause::Kicked(KickReason::Stall)
        );
        assert_eq!(joiner.snapshot(), Some(&wire));
        // The co-signed checkpoint after the snapshot verifies against the joiner's log.
        cp3.verify_against(&joiner.room_id(), joiner.log()).unwrap();
        assert_eq!(
            joiner.dealer_messages(4).unwrap(),
            t.peer.dealer_messages(4).unwrap()
        );
    }

    #[test]
    fn forged_short_and_mismatched_snapshots_are_refused() {
        let plugin = HighCard::plugin();
        let (t, _) = trimmed();
        let good = t.peer.snapshot().unwrap().clone();
        let from = |s: &RoomSnapshot| Replica::from_snapshot(genesis(), s, &[&plugin]).map(|_| ());
        assert_eq!(from(&good), Ok(()));

        let mut forged = good.clone();
        let sig = forged.checkpoint.sigs[&Seat(0)];
        forged.checkpoint.sigs.insert(Seat(1), sig);
        assert_eq!(
            from(&forged),
            Err(ProtocolError::BadSignature { seat: Seat(1) })
        );
        let mut short = good.clone();
        short.checkpoint.sigs.remove(&Seat(1));
        assert_eq!(
            from(&short),
            Err(ProtocolError::NoQuorum {
                signed: 1,
                needed: 2
            })
        );
        // Keys of the snapshot's own making do not help: the seats hash covers them.
        let mut rekeyed = good.clone();
        rekeyed.keys = SeatKeys::new();
        for s in 0..3 {
            rekeyed
                .keys
                .insert(Seat(s), test_key(s + 10).verifying_key())
                .unwrap();
        }
        assert!(matches!(from(&rekeyed), Err(ProtocolError::BadSnapshot(_))));
        let mut unremoved = good.clone();
        unremoved.removals.clear();
        assert!(matches!(
            from(&unremoved),
            Err(ProtocolError::BadSnapshot(_))
        ));
        // A room that is not the checkpoint's: another hand's state, or garbage.
        let mut other_room = good.clone();
        other_room.room = t.peer.room().canonical_bytes().unwrap();
        assert!(matches!(
            from(&other_room),
            Err(ProtocolError::BadSnapshot(_))
        ));
        let mut garbage = good.clone();
        garbage.room.push(0);
        assert!(matches!(from(&garbage), Err(ProtocolError::BadSnapshot(_))));
        // Another room's genesis.
        let other = RoomGenesis::new(
            settings(),
            test_key(0).verifying_key(),
            test_name(0),
            [7; 16],
        );
        assert_eq!(
            Replica::from_snapshot(other, &good, &[&plugin]).map(|_| ()),
            Err(ProtocolError::WrongRoom)
        );
        assert!(RoomSnapshot::from_bytes(&vec![0; MAX_SNAPSHOT_BYTES + 1]).is_err());
    }

    #[test]
    fn only_a_matching_cosigned_checkpoint_is_confirmed() {
        let mut t = Trimming {
            peer: three_seats(),
            full: three_seats(),
        };
        t.play_hand();
        let mut cp = t.peer.checkpoint().unwrap();
        let mut other_seats = cp.clone();
        other_seats.seats_hash = Digest([1; 32]);
        for seat in 0..3 {
            cp.sign(Seat(seat), &test_key(seat)).unwrap();
            other_seats.sign(Seat(seat), &test_key(seat)).unwrap();
        }
        let seq = cp.checkpoint.seq;
        assert_eq!(
            t.peer.confirm_checkpoint(&other_seats, Quorum::All),
            Err(ProtocolError::CheckpointMismatch { seq })
        );
        let mut short = cp.clone();
        short.sigs.remove(&Seat(2));
        assert!(matches!(
            t.peer.confirm_checkpoint(&short, Quorum::All),
            Err(ProtocolError::NoQuorum { .. })
        ));
        let mut elsewhere = cp.clone();
        elsewhere.checkpoint.seq += 1;
        assert!(t.peer.confirm_checkpoint(&elsewhere, Quorum::All).is_err());
        t.peer.confirm_checkpoint(&cp, Quorum::All).unwrap();
    }

    #[test]
    fn illegal_action_evidence_still_replays_on_a_trimmed_log() {
        let plugin = HighCard::plugin();
        let (mut t, _) = trimmed();
        // Hand 4: deal, then the seat out of turn shows.
        let task = t.peer.room().dealer_task().unwrap().clone();
        let cards: Revealed = task
            .public_slots()
            .into_iter()
            .map(|s| {
                (
                    s,
                    Card::from_index(u8::try_from(s.index()).unwrap()).unwrap(),
                )
            })
            .collect();
        t.send(0, &RoomInput::DealerDone(cards)).unwrap();
        let turn = t.turn().unwrap();
        let cheat = 1 - turn;
        let show = act(HighCardAction::Show);
        let out_of_turn = t
            .peer
            .sign_next(&test_key(cheat), Seat(cheat), &show)
            .unwrap();
        // Evidence from before the trim cannot be checked any more.
        let old = SignedEnvelope::sign(
            &test_key(cheat),
            t.peer.room_id(),
            t.peer.log().base() - 1,
            Digest::ZERO,
            Seat(cheat),
            show.to_bytes().unwrap(),
        )
        .unwrap();
        assert_eq!(
            t.peer
                .check_illegal_action(Seat(cheat), 4, &old, &[&plugin]),
            Err(ProtocolError::BadEvidence {
                seat: Seat(cheat),
                reason: "from a log position this peer has trimmed".into()
            })
        );
        t.send(turn, &show).unwrap();
        let reason = KickReason::IllegalAction(Box::new(out_of_turn));
        let kick = motion(&t.peer, cheat, reason.clone(), &[turn]);
        t.send(turn, &RoomInput::Kick(kick)).unwrap();
        assert!(t.peer.room().removed().contains(Seat(cheat)));
        assert_eq!(t.peer.removals(), t.full.removals());
        assert_eq!(
            t.peer.removals().last().map(|r| &r.cause),
            Some(&RemovalCause::Kicked(reason))
        );
    }

    #[test]
    fn oversized_dealer_bodies_and_envelopes_are_rejected() {
        let plugin = HighCard::plugin();
        let mut peer = three_seats();
        let before = (peer.room().state_hash().unwrap(), peer.log().head());
        let too_big = dealer(1, &vec![0; MAX_DEALER_BODY + 1]);
        let env = peer.sign_next(&test_key(0), Seat(0), &too_big).unwrap();
        assert_eq!(
            peer.receive(&env, &[&plugin]),
            Err(ProtocolError::TooLarge {
                what: "dealer message body",
                size: MAX_DEALER_BODY + 1,
                max: MAX_DEALER_BODY
            })
        );
        assert_eq!(
            (peer.room().state_hash().unwrap(), peer.log().head()),
            before
        );
        // An envelope over the cap is refused before decoding, on the wire and in `verify`.
        let huge = SignedEnvelope::sign(
            &test_key(0),
            peer.room_id(),
            peer.log().len(),
            peer.log().head(),
            Seat(0),
            vec![0; crate::MAX_ENVELOPE_BYTES + 1],
        )
        .unwrap();
        assert!(matches!(
            SignedEnvelope::from_bytes(&huge.to_bytes().unwrap()),
            Err(ProtocolError::TooLarge {
                what: "envelope",
                ..
            })
        ));
        assert!(matches!(
            peer.receive(&huge, &[&plugin]),
            Err(ProtocolError::TooLarge {
                what: "room input",
                ..
            })
        ));
        // A body at the cap is fine.
        let at_cap = dealer(1, &vec![0; MAX_DEALER_BODY]);
        let env = peer.sign_next(&test_key(0), Seat(0), &at_cap).unwrap();
        let wire = SignedEnvelope::from_bytes(&env.to_bytes().unwrap()).unwrap();
        peer.receive(&wire, &[&plugin]).unwrap();
    }

    #[test]
    fn kick_evidence_goes_to_the_dealer_check() {
        let plugin = HighCard::plugin();
        let mut peer = three_seats();
        let bad = peer
            .sign_next(&test_key(2), Seat(2), &dealer(1, b"bad proof"))
            .unwrap();
        let reason = KickReason::BadDealerMessage(Box::new(bad));
        let env = peer
            .sign_next(
                &test_key(0),
                Seat(0),
                &RoomInput::Kick(motion(&peer, 2, reason, &[0, 1])),
            )
            .unwrap();
        let before = (peer.room().state_hash().unwrap(), peer.log().head());

        // The dealer finds the message valid: not evidence, nothing changes.
        let mut valid = Script::new(Ok(()), Err("dealer message is valid"));
        assert_eq!(
            peer.receive_checked(&env, &[&plugin], &mut valid),
            Err(ProtocolError::BadEvidence {
                seat: Seat(2),
                reason: "dealer message is valid".into()
            })
        );
        assert_eq!(
            *valid.evidence.borrow(),
            [(Seat(2), 1, b"bad proof".to_vec())]
        );
        assert_eq!(
            (peer.room().state_hash().unwrap(), peer.log().head()),
            before
        );
        // The dealer rejects it: the kick stands.
        let mut rejects = Script::new(Err("never"), Ok(()));
        peer.receive_checked(&env, &[&plugin], &mut rejects)
            .unwrap();
        assert!(rejects.messages.is_empty() && rejects.reports.borrow().is_empty());
        assert!(peer.room().removed().contains(Seat(2)));
    }

    #[test]
    fn settings_are_checked_against_their_own_game() {
        let mut table = Table::new(1);
        let plugin = HighCard::plugin();
        let mut try_settings = |settings: RoomSettings| {
            let env = table.peers[0]
                .sign_next(&test_key(0), Seat(0), &RoomInput::SetSettings(settings))
                .unwrap();
            table.peers[0].receive(&env, &[&plugin])
        };
        // High card seats up to 10, so a room of it must hold at least 10 peers.
        let low = RoomSettings {
            connection_limit: cipher_cards_core::ConnectionLimit::new(9).unwrap(),
            ..settings()
        };
        assert!(matches!(
            try_settings(low),
            Err(ProtocolError::Room(RoomError::Players(
                cipher_cards_core::MetaError::ConnectionLimitBelowPlayers {
                    limit: 9,
                    max_players: 10
                }
            )))
        ));
        let unknown = RoomSettings {
            game: GameId::new("no-such-game").unwrap(),
            ..settings()
        };
        assert!(matches!(
            try_settings(unknown),
            Err(ProtocolError::UnknownGame(_))
        ));
        let fits = RoomSettings {
            connection_limit: cipher_cards_core::ConnectionLimit::new(10).unwrap(),
            ..settings()
        };
        assert_eq!(try_settings(fits), Ok(()));
    }

    #[test]
    fn genesis_version_must_match() {
        let mut g = genesis();
        g.version = 0;
        assert!(matches!(
            Replica::new(g),
            Err(ProtocolError::Version { got: 0, .. })
        ));
    }
}
