//! Property tests for verified replay on random high-card sessions.
//!
//! A session is a random sequence of steps: honest inputs signed by random seats (most are
//! rejected by the room, which is the point), faulty envelopes, hand checkpoints and late
//! joiners that rebuild the room from the log. Every replica receives every envelope. The
//! properties: replicas always agree (on acceptance, error, state hash, log head and keys);
//! a rejected envelope changes nothing; replaying the log or any prefix reproduces the state
//! recorded at that point; checkpoints agree and reach quorum; a tampered log is rejected;
//! an illegal-action kick passes only on an action the rules refused at its own position
//! (never on a logged one, a resend or a stale one).

use cipher_cards_core::testing::{HighCard, HighCardAction, HighCardOptions};
use cipher_cards_core::{
    Coins, DeckSpec, Digest, GameId, GamePlugin, Phase, PrivateHand, Revealed, RoomError,
    RoomSettings, Seat, SlotId,
};
use ed25519_dalek::{SigningKey, VerifyingKey};
use proptest::prelude::*;
use proptest::sample::Index;

use crate::testing::{test_key, test_name};
use crate::{
    CoSigned, HandoverMotion, KickMotion, KickReason, MotionBody, ProtocolError, Quorum, Replica,
    RoomGenesis, RoomId, RoomInput, SeatKeys, Signature, SignedEnvelope, TimeoutMotion,
};

/// Seats that may act; each joins with a `test_key(i)` for an `i` below this and signs
/// with it, under whichever seat it holds after swaps ([`key_for`]).
const SEATS: u8 = 4;
/// Replicas following the room from genesis.
const PEERS: usize = 3;
/// Upper bound on replicas, late joiners included.
const MAX_REPLICAS: usize = 6;

/// 48 cases keep CI fast; set `PROPTEST_CASES` for a deeper local run.
fn config() -> ProptestConfig {
    let default = ProptestConfig::default();
    let cases = match std::env::var_os("PROPTEST_CASES") {
        Some(_) => default.cases,
        None => 48,
    };
    ProptestConfig { cases, ..default }
}

fn genesis() -> RoomGenesis {
    let settings = RoomSettings {
        game: GameId::new("high-card").unwrap(),
        options: HighCardOptions {
            stake: Coins::new(10),
        }
        .to_bytes()
        .unwrap(),
        starting_coins: Coins::new(30),
        rejoin_timeout_secs: 60,
        shuffle_rounds: None,
        stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
        connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
    };
    RoomGenesis::new(settings, test_key(0).verifying_key(), test_name(0), [9; 16])
}

/// What a seat tries to send; made concrete against the current log and room.
#[derive(Clone, Copy, Debug)]
enum Kind {
    Join,
    Leave,
    Start,
    Show,
    Fold,
    Garbage,
    /// `DealerDone` with the front task's public slots (empty if none is pending).
    Deal,
    /// `DealerDone` with one extra slot.
    DealExtra,
    Disconnect(u8),
    Reconnect,
    Timeout(u8),
    Kick(u8),
    /// A kick for an illegal action, with a delivered action the value picks as evidence
    /// (whatever became of it), mostly against its signer, else against this seat.
    IllegalKick(u8, u8),
    NextHand,
    EndGame,
    /// `HostHandover` naming the actor and the current head.
    Handover,
    /// A dealer message; mostly for the current hand, sometimes for the next one.
    Dealer(u8),
    /// `SwapSeats` of these two seats.
    Swap(u8, u8),
    /// The input the room expects next, from the seat expected to send it (ignores the
    /// step's seat); the value picks among several valid choices. Keeps sessions moving.
    Honest(u8),
}

/// How an envelope is corrupted after the actor signed it.
#[derive(Clone, Debug)]
enum Fault {
    /// XOR one byte of the encoded envelope with a non-zero mask.
    FlipByte(Index, u8),
    /// Claim a later log position.
    SeqAhead(u64),
    /// Chain onto a different head.
    PrevHash(Index, u8),
    /// Signed by another seat's key (`seat + k` mod [`SEATS`]).
    Forged(u8),
    /// Signed for another room.
    OtherRoom(u8),
    /// Resend the last accepted envelope.
    Replay,
}

#[derive(Clone, Debug)]
enum Step {
    Input(u8, Kind),
    Fault(u8, Kind, Fault),
    Checkpoint,
    LateJoin,
}

fn kind() -> impl Strategy<Value = Kind> {
    let seat = 0..SEATS;
    prop_oneof![
        24 => any::<u8>().prop_map(Kind::Honest),
        3 => Just(Kind::Join),
        1 => Just(Kind::Leave),
        2 => Just(Kind::Start),
        4 => Just(Kind::Show),
        2 => Just(Kind::Fold),
        1 => Just(Kind::Garbage),
        6 => Just(Kind::Deal),
        1 => Just(Kind::DealExtra),
        1 => seat.clone().prop_map(Kind::Disconnect),
        1 => Just(Kind::Reconnect),
        1 => seat.clone().prop_map(Kind::Timeout),
        1 => seat.clone().prop_map(Kind::Kick),
        2 => (seat, any::<u8>()).prop_map(|(s, pick)| Kind::IllegalKick(s, pick)),
        2 => Just(Kind::NextHand),
        1 => Just(Kind::EndGame),
        1 => Just(Kind::Handover),
        2 => any::<u8>().prop_map(Kind::Dealer),
        1 => (0..SEATS, 0..SEATS).prop_map(|(a, b)| Kind::Swap(a, b)),
    ]
}

fn fault() -> impl Strategy<Value = Fault> {
    prop_oneof![
        3 => (any::<Index>(), 1..=u8::MAX).prop_map(|(i, m)| Fault::FlipByte(i, m)),
        1 => (1..5u64).prop_map(Fault::SeqAhead),
        1 => (any::<Index>(), 1..=u8::MAX).prop_map(|(i, m)| Fault::PrevHash(i, m)),
        2 => (1..SEATS).prop_map(Fault::Forged),
        1 => (1..=u8::MAX).prop_map(Fault::OtherRoom),
        1 => Just(Fault::Replay),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        12 => (0..SEATS, kind()).prop_map(|(s, k)| Step::Input(s, k)),
        4 => (0..SEATS, kind(), fault()).prop_map(|(s, k, f)| Step::Fault(s, k, f)),
        2 => Just(Step::Checkpoint),
        1 => Just(Step::LateJoin),
    ]
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    prop::collection::vec(step(), 1..80)
}

fn act(a: HighCardAction) -> RoomInput {
    RoomInput::Act(a.to_bytes().unwrap())
}

/// The "shuffle" is the unshuffled deck: slot `n` holds card `n`.
fn reveal(slots: impl IntoIterator<Item = SlotId>) -> Revealed {
    slots
        .into_iter()
        .map(|s| (s, DeckSpec::SINGLE.card_at(s).unwrap()))
        .collect()
}

/// What every replica must agree on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    state: Digest,
    head: Digest,
    len: u64,
    keys: SeatKeys,
}

fn snapshot(r: &Replica) -> Snapshot {
    Snapshot {
        state: r.room().state_hash().unwrap(),
        head: r.log().head(),
        len: r.log().len(),
        keys: r.keys().clone(),
    }
}

/// The `i` of the `test_key(i)` that is `key`.
fn index_of(key: &VerifyingKey) -> Option<u8> {
    (0..SEATS).find(|&i| test_key(i).verifying_key() == *key)
}

/// The key `seat` holds in `r` (seats move keys when they swap), else `test_key(seat)`.
fn key_for(r: &Replica, seat: Seat) -> SigningKey {
    let held = r.keys().get(seat).and_then(index_of);
    test_key(held.unwrap_or(seat.index()))
}

/// The key index `actor` signs `input` with: a join's own key, else the seat's.
fn signer(r: &Replica, actor: u8, input: &RoomInput) -> u8 {
    let key = match input {
        RoomInput::Join { key, .. } => Some(*key),
        _ => r.keys().get(Seat(actor)).copied(),
    };
    key.as_ref().and_then(index_of).unwrap_or(actor)
}

/// `motion` signed by every voter of `r` except `target`.
fn cosign<B: MotionBody>(
    r: &Replica,
    mut motion: CoSigned<B>,
    target: Option<Seat>,
) -> CoSigned<B> {
    for v in r.voters().iter().filter(|&v| Some(v) != target) {
        motion.sign(&r.room_id(), v, &key_for(r, v)).unwrap();
    }
    motion
}

struct Session {
    plugin: cipher_cards_core::RulesPlugin<HighCard>,
    replicas: Vec<Replica>,
    /// State hash after each accepted entry (index = seq).
    states: Vec<Digest>,
    last_accepted: Option<SignedEnvelope>,
    last_error: Option<ProtocolError>,
    /// Every honest game action delivered, and whether the rules refused it there.
    actions: Vec<(SignedEnvelope, bool)>,
    accepted: usize,
    rejected: usize,
    faults: usize,
    checkpoints: usize,
}

impl Session {
    fn new() -> Self {
        Session {
            plugin: HighCard::plugin(),
            replicas: (0..PEERS)
                .map(|_| Replica::new(genesis()).unwrap())
                .collect(),
            states: Vec::new(),
            last_accepted: None,
            last_error: None,
            actions: Vec::new(),
            accepted: 0,
            rejected: 0,
            faults: 0,
            checkpoints: 0,
        }
    }

    fn sequencer(&self) -> &Replica {
        &self.replicas[0]
    }

    /// The actor and input for `kind` sent by `seat`.
    fn input(&self, seat: u8, kind: Kind) -> (u8, RoomInput) {
        match kind {
            Kind::Honest(pick) => self.expected(pick),
            _ => (seat, self.chosen(seat, kind)),
        }
    }

    fn expected(&self, pick: u8) -> (u8, RoomInput) {
        let room = self.sequencer().room();
        let host = room.host().map_or(0, |h| h.index());
        match room.phase() {
            Phase::Lobby => {
                let free = (0..SEATS).find(|&s| self.sequencer().keys().get(Seat(s)).is_none());
                match free {
                    Some(s) if room.seats().len() < 2 || pick.is_multiple_of(2) => {
                        let keys = self.sequencer().keys();
                        let unused = (0..SEATS)
                            .find(|&i| keys.seat_of(&test_key(i).verifying_key()).is_none())
                            .unwrap_or(s);
                        let join = RoomInput::Join {
                            key: test_key(unused).verifying_key(),
                            name: test_name(unused),
                        };
                        (s, join)
                    }
                    _ if pick % 3 == 1 && room.seats().len() >= 2 => {
                        let first = room.seats().first().map_or(0, |s| s.index());
                        let last = room.seats().iter().last().map_or(0, |s| s.index());
                        (host, self.chosen(host, Kind::Swap(first, last)))
                    }
                    _ => (host, RoomInput::Start),
                }
            }
            Phase::Dealing | Phase::Playing => {
                if room.dealer_task().is_some() {
                    return (host, self.chosen(host, Kind::Deal));
                }
                let game = room.game();
                let turn = room.seats().iter().find_map(|s| {
                    let legal = game?.legal_actions(s, &PrivateHand::new()).ok()?;
                    (!legal.is_empty()).then_some((s, legal))
                });
                match turn {
                    Some((s, legal)) => {
                        let action = legal[usize::from(pick) % legal.len()].clone();
                        (s.index(), RoomInput::Act(action))
                    }
                    None => (host, RoomInput::NextHand),
                }
            }
            Phase::Paused { .. } => match room.disconnected().first() {
                Some(s) if pick.is_multiple_of(4) => (host, self.chosen(host, Kind::Timeout(s.0))),
                Some(s) => (s.index(), RoomInput::Reconnect),
                None => (host, RoomInput::NextHand),
            },
            Phase::HandAborted => (host, RoomInput::NextHand),
            Phase::Ended { .. } => (host, RoomInput::EndGame),
        }
    }

    fn chosen(&self, seat: u8, kind: Kind) -> RoomInput {
        let r = self.sequencer();
        let task_slots = || {
            r.room()
                .dealer_task()
                .map(|t| t.public_slots())
                .unwrap_or_default()
        };
        match kind {
            Kind::Honest(pick) => self.expected(pick).1,
            Kind::Join => RoomInput::Join {
                key: test_key(seat).verifying_key(),
                name: test_name(seat),
            },
            Kind::Leave => RoomInput::Leave,
            Kind::Start => RoomInput::Start,
            Kind::Show => act(HighCardAction::Show),
            Kind::Fold => act(HighCardAction::Fold),
            Kind::Garbage => RoomInput::Act(vec![0xee, 0x01]),
            Kind::Deal => RoomInput::DealerDone(reveal(task_slots())),
            Kind::DealExtra => {
                let mut slots = task_slots();
                slots.insert(SlotId(51));
                RoomInput::DealerDone(reveal(slots))
            }
            Kind::Disconnect(s) => RoomInput::Disconnect(Seat(s)),
            Kind::Reconnect => RoomInput::Reconnect,
            // Motions are signed by every voter but the target: valid whenever the room
            // allows them.
            Kind::Timeout(s) => {
                let motion = TimeoutMotion::timeout(Seat(s), r.room().hand_number());
                RoomInput::Timeout(cosign(r, motion, Some(Seat(s))))
            }
            Kind::Kick(s) => {
                let motion = KickMotion::kick(Seat(s), r.room().hand_number(), KickReason::Stall);
                RoomInput::Kick(cosign(r, motion, Some(Seat(s))))
            }
            Kind::IllegalKick(s, pick) => {
                // Mostly against an action's own signer, else against seat `s`; mostly with
                // an action the rules refused (the rest test that taken ones never pass).
                let refused: Vec<&SignedEnvelope> = self
                    .actions
                    .iter()
                    .filter(|(_, refused)| *refused)
                    .map(|(env, _)| env)
                    .collect();
                let pool: Vec<&SignedEnvelope> = match pick % 4 {
                    0 => self.actions.iter().map(|(env, _)| env).collect(),
                    _ => refused,
                };
                let (target, reason) = match pool.len() {
                    0 => (Seat(s), KickReason::Stall),
                    n => {
                        let env = pool[usize::from(pick / 4) % n];
                        let target = if pick % 8 == 7 { Seat(s) } else { env.seat };
                        (target, KickReason::IllegalAction(Box::new(env.clone())))
                    }
                };
                let motion = KickMotion::kick(target, r.room().hand_number(), reason);
                RoomInput::Kick(cosign(r, motion, Some(target)))
            }
            Kind::NextHand => RoomInput::NextHand,
            Kind::EndGame => RoomInput::EndGame,
            Kind::Handover => {
                let last_seq = r.log().len().saturating_sub(1);
                let motion = HandoverMotion::handover(Seat(seat), last_seq, r.log().head());
                RoomInput::HostHandover(cosign(r, motion, None))
            }
            Kind::Dealer(pick) => RoomInput::Dealer {
                hand: r.room().hand_number() + u32::from(pick % 3 == 2),
                body: vec![seat, pick],
            },
            Kind::Swap(a, b) => RoomInput::SwapSeats(Seat(a), Seat(b)),
        }
    }

    /// The actor and its correctly signed envelope.
    fn honest(&self, seat: u8, kind: Kind) -> (u8, SignedEnvelope) {
        let (actor, input) = self.input(seat, kind);
        let env = self
            .sequencer()
            .sign_next(
                &test_key(signer(self.sequencer(), actor, &input)),
                Seat(actor),
                &input,
            )
            .unwrap();
        (actor, env)
    }

    /// Delivers `env` to every replica. All must give the same result; on error nothing
    /// changes anywhere. Returns whether it was accepted.
    fn deliver(&mut self, env: &SignedEnvelope) -> Result<bool, TestCaseError> {
        let before: Vec<Snapshot> = self.replicas.iter().map(snapshot).collect();
        let plugins: [&dyn GamePlugin; 1] = [&self.plugin];
        let results: Vec<Result<(), ProtocolError>> = self
            .replicas
            .iter_mut()
            .map(|r| r.receive(env, &plugins))
            .collect();
        for r in &results[1..] {
            prop_assert_eq!(r, &results[0]);
        }
        self.last_error = results[0].clone().err();
        let after: Vec<Snapshot> = self.replicas.iter().map(snapshot).collect();
        if results[0].is_ok() {
            for s in &after[1..] {
                prop_assert_eq!(s, &after[0]);
            }
            prop_assert_eq!(after[0].len, before[0].len + 1);
            self.states.push(after[0].state);
            self.last_accepted = Some(env.clone());
            self.accepted += 1;
        } else {
            prop_assert_eq!(&after, &before);
            self.rejected += 1;
        }
        Ok(results[0].is_ok())
    }

    /// Corrupts an honest envelope; every replica must reject it.
    fn inject(
        &mut self,
        seat: u8,
        honest: &SignedEnvelope,
        fault: &Fault,
    ) -> Result<(), TestCaseError> {
        let r = self.sequencer();
        let own = match RoomInput::from_bytes(&honest.payload) {
            Ok(input) => signer(r, seat, &input),
            Err(_) => seat,
        };
        let corrupt = match fault {
            Fault::FlipByte(at, mask) => {
                let mut bytes = honest.to_bytes().unwrap();
                let i = at.index(bytes.len());
                bytes[i] ^= mask;
                match SignedEnvelope::from_bytes(&bytes) {
                    // Undecodable bytes never reach a replica.
                    Err(_) => return Ok(()),
                    // A different encoding of the same envelope is not a fault.
                    Ok(env) if env == *honest => return Ok(()),
                    Ok(env) => env,
                }
            }
            Fault::SeqAhead(by) => SignedEnvelope {
                seq: honest.seq + by,
                ..honest.clone()
            },
            Fault::PrevHash(at, mask) => {
                let mut env = honest.clone();
                env.prev_hash.0[at.index(32)] ^= mask;
                env
            }
            Fault::Forged(k) => {
                let impostor = test_key((own + k) % SEATS);
                SignedEnvelope::sign(
                    &impostor,
                    r.room_id(),
                    honest.seq,
                    honest.prev_hash,
                    honest.seat,
                    honest.payload.clone(),
                )
                .unwrap()
            }
            Fault::OtherRoom(b) => SignedEnvelope::sign(
                &test_key(own),
                RoomId([*b; 32]),
                honest.seq,
                honest.prev_hash,
                honest.seat,
                honest.payload.clone(),
            )
            .unwrap(),
            Fault::Replay => match &self.last_accepted {
                Some(env) => env.clone(),
                None => return Ok(()),
            },
        };
        self.faults += 1;
        prop_assert!(!self.deliver(&corrupt)?, "fault accepted: {:?}", fault);
        Ok(())
    }

    /// Every replica records a checkpoint; they must be identical, and once every seated
    /// seat signs, every replica accepts it with an `All` quorum.
    fn checkpoint(&mut self) -> Result<(), TestCaseError> {
        let r = self.sequencer();
        let len = r.log().len();
        let fresh = len > 0 && r.log().last_checkpoint().is_none_or(|c| c.seq + 1 < len);
        if !fresh {
            return Ok(());
        }
        let mut cps: Vec<_> = self
            .replicas
            .iter_mut()
            .map(|r| r.checkpoint().unwrap())
            .collect();
        for cp in &cps[1..] {
            prop_assert_eq!(cp, &cps[0]);
        }
        let mut cp = cps.swap_remove(0);
        prop_assert_eq!(cp.checkpoint.state_hash, *self.states.last().unwrap());
        // Only voters (seated, connected) may sign; removed seats are ignored.
        let electorate = self.sequencer().electorate();
        let seats = &electorate.voters;
        if seats.is_empty() {
            // Nobody may sign, so no quorum is possible.
            let result = cp.check_quorum(self.sequencer().keys(), &electorate, Quorum::All);
            prop_assert_eq!(
                result,
                Err(ProtocolError::NoQuorum {
                    signed: 0,
                    needed: 0
                })
            );
            return Ok(());
        }
        for s in seats.iter() {
            let mut own = cp.clone();
            let sig = own.sign(s, &key_for(self.sequencer(), s)).unwrap();
            cp.add_signature(s, sig, self.sequencer().keys(), &electorate)
                .unwrap();
        }
        for r in &self.replicas {
            prop_assert_eq!(cp.verify_against(&r.room_id(), r.log()), Ok(()));
            prop_assert_eq!(cp.check_quorum(r.keys(), &electorate, Quorum::All), Ok(()));
        }
        let keys = self.sequencer().keys();
        if let Some(first) = seats.first() {
            // One missing signature breaks the `All` quorum.
            let mut short = cp.clone();
            short.sigs.remove(&first);
            let result = short.check_quorum(keys, &electorate, Quorum::All);
            let no_quorum = matches!(result, Err(ProtocolError::NoQuorum { .. }));
            prop_assert!(no_quorum, "short quorum gave {:?}", result);
            // Signatures do not carry over to another state, and a replica that recorded
            // the real one rejects it.
            let mut forged = cp.clone();
            forged.checkpoint.state_hash.0[0] ^= 1;
            let result = forged.check_quorum(keys, &electorate, Quorum::All);
            let bad_sig = matches!(result, Err(ProtocolError::BadSignature { .. }));
            prop_assert!(bad_sig, "forged checkpoint gave {:?}", result);
            prop_assert_eq!(
                forged.verify_against(&self.sequencer().room_id(), self.sequencer().log()),
                Err(ProtocolError::CheckpointMismatch {
                    seq: cp.checkpoint.seq
                })
            );
            // A signature from the wrong key for a seat is refused.
            let wrong = Signature::from_bytes(&[0; 64]);
            prop_assert!(cp
                .clone()
                .add_signature(first, wrong, keys, &electorate)
                .is_err());
            // Removed seats' signatures are dropped; other non-voters (disconnected,
            // pending, spectators) are refused even with a valid signature.
            for s in (0..=SEATS).map(Seat).filter(|&s| !seats.contains(s)) {
                let sig = cp.clone().sign(s, &key_for(self.sequencer(), s)).unwrap();
                let mut padded = cp.clone();
                let result = padded.add_signature(s, sig, keys, &electorate);
                if electorate.ignored.contains(s) {
                    prop_assert_eq!(result, Ok(()));
                    prop_assert_eq!(&padded, &cp);
                    padded.sigs.insert(s, sig);
                    prop_assert_eq!(padded.check_quorum(keys, &electorate, Quorum::All), Ok(()));
                } else {
                    prop_assert_eq!(result, Err(ProtocolError::NotEligible { seat: s }));
                }
            }
        }
        self.checkpoints += 1;
        Ok(())
    }

    fn late_join(&mut self) -> Result<(), TestCaseError> {
        if self.replicas.len() >= MAX_REPLICAS {
            return Ok(());
        }
        let entries = self.sequencer().log().entries();
        let late = Replica::replay(genesis(), entries, &[&self.plugin]).unwrap();
        let (got, want) = (snapshot(&late), snapshot(self.sequencer()));
        prop_assert_eq!(got, want);
        // The same dealer transcript for every hand so far.
        for hand in 0..=late.room().hand_number() {
            prop_assert_eq!(
                late.dealer_messages(hand).unwrap(),
                self.sequencer().dealer_messages(hand).unwrap()
            );
        }
        self.replicas.push(late);
        Ok(())
    }

    /// Records a delivered game action, and checks an accepted illegal-action kick: its
    /// evidence is an action of its target that the rules refused where it was signed.
    fn judge_action(&mut self, env: &SignedEnvelope, accepted: bool) -> Result<(), TestCaseError> {
        match RoomInput::from_bytes(&env.payload) {
            Ok(RoomInput::Act(_)) => {
                let refused = matches!(
                    &self.last_error,
                    Some(ProtocolError::Room(e)) if !matches!(e, RoomError::Removed(_))
                );
                self.actions.push((env.clone(), refused));
            }
            Ok(RoomInput::Kick(motion)) if accepted => {
                if let KickReason::IllegalAction(evidence) = &motion.body.reason {
                    prop_assert_eq!(evidence.seat, motion.body.seat);
                    let refused = self
                        .actions
                        .iter()
                        .any(|(env, refused)| env == evidence.as_ref() && *refused);
                    prop_assert!(
                        refused,
                        "kicked on an action the rules took: {:?}",
                        evidence
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn run(&mut self, steps: &[Step]) -> Result<(), TestCaseError> {
        for step in steps {
            match step {
                Step::Input(seat, kind) => {
                    let (_, env) = self.honest(*seat, *kind);
                    let wire = SignedEnvelope::from_bytes(&env.to_bytes().unwrap()).unwrap();
                    let accepted = self.deliver(&wire)?;
                    self.judge_action(&wire, accepted)?;
                }
                Step::Fault(seat, kind, fault) => {
                    let (actor, env) = self.honest(*seat, *kind);
                    self.inject(actor, &env, fault)?;
                    // The honest envelope is still judged on its own merits afterwards.
                    self.deliver(&env)?;
                }
                Step::Checkpoint => self.checkpoint()?,
                Step::LateJoin => self.late_join()?,
            }
        }
        Ok(())
    }
}

/// A prefix that always succeeds: seat 1 joins, the host starts and the cards are dealt, so
/// random steps start from a live hand about as often as from the lobby.
fn opening() -> Vec<Step> {
    vec![
        Step::Input(1, Kind::Join),
        Step::Input(0, Kind::Start),
        Step::Input(0, Kind::Deal),
    ]
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn replicas_and_late_joiners_agree_on_random_sessions(
        open in any::<bool>(),
        steps in steps(),
        prefix in any::<Index>(),
        tamper_at in any::<Index>(),
        tamper_byte in any::<Index>(),
        mask in 1..=u8::MAX,
    ) {
        let mut session = Session::new();
        if open {
            session.run(&opening())?;
        }
        session.run(&steps)?;

        // Every replica (late joiners included) ends in the same place.
        let want = snapshot(session.sequencer());
        for r in &session.replicas {
            prop_assert_eq!(&snapshot(r), &want);
        }
        let entries = session.sequencer().log().entries().to_vec();
        prop_assert_eq!(entries.len(), session.states.len());

        // Replaying the full log, or any prefix, gives the state recorded at that point.
        let plugin = HighCard::plugin();
        let full = Replica::replay(genesis(), &entries, &[&plugin]).unwrap();
        prop_assert_eq!(&snapshot(&full), &want);
        let empty = Replica::new(genesis()).unwrap().room().state_hash().unwrap();
        let n = prefix.index(entries.len() + 1);
        let partial = Replica::replay(genesis(), &entries[..n], &[&plugin]).unwrap();
        let expected = if n == 0 { empty } else { session.states[n - 1] };
        prop_assert_eq!(partial.room().state_hash().unwrap(), expected);

        // Recorded checkpoints match the state hash at their entry.
        for cp in session.sequencer().log().checkpoints() {
            prop_assert_eq!(cp.state_hash, session.states[cp.seq as usize]);
        }

        // Flipping any byte of any stored envelope makes the replay fail.
        if !entries.is_empty() {
            let mut tampered = entries.clone();
            let entry = &mut tampered[tamper_at.index(entries.len())];
            let original = SignedEnvelope::from_entry(entry).unwrap();
            let i = tamper_byte.index(entry.payload.len());
            entry.payload[i] ^= mask;
            let same = SignedEnvelope::from_bytes(&entry.payload).is_ok_and(|e| e == original);
            if !same {
                prop_assert!(Replica::replay(genesis(), &tampered, &[&plugin]).is_err());
            }
        }
    }
}

#[test]
fn the_opening_reaches_a_live_hand() {
    let mut session = Session::new();
    session.run(&opening()).unwrap();
    assert_eq!(session.accepted, 3);
    assert!(session.sequencer().room().game().is_some());
}

/// Guards the generator: honest steps alone play several hands, so random sessions are not
/// stuck in the lobby. Each hand is checkpointed and survives faults on its envelopes.
#[test]
fn honest_steps_play_whole_hands() {
    let mut steps = Vec::new();
    for pick in 0..60u8 {
        steps.push(Step::Input(0, Kind::Honest(pick)));
        if pick.is_multiple_of(5) {
            steps.push(Step::Fault(0, Kind::Honest(pick), Fault::Forged(1)));
        }
        if pick.is_multiple_of(7) {
            steps.push(Step::Checkpoint);
        }
    }
    let mut session = Session::new();
    session.run(&steps).unwrap();
    assert!(session.sequencer().room().hand_number() >= 3);
    assert!(session.checkpoints >= 3);
    assert!(session.faults >= 10);
}
