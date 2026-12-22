//! Property tests over whole simulated Bluff games: random seeds, table sizes and bot
//! choices, with random fault sequences and drops (the host included) interleaved with
//! play, with or without mental-poker dealing. Every fault must be rejected by the sequencer
//! and every peer with the same error and no state change; the game must still finish with
//! all peers, the hand checkpoint and a late joiner's replay in agreement.

use cipher_cards_bluff::{Bluff, BluffAction, BluffOptions};

use cipher_cards_core::{
    Coins, DeckSpec, GameId, Phase, Rank, Revealed, RoomError, RoomSettings, Seat, ShuffleRounds,
};
use cipher_cards_dealer::{DealerMsg, HandSetup};
use cipher_cards_dealer_mental::{EncryptedDeck, HandVerifier, MentalMsg, ShuffleProof};
use cipher_cards_protocol::{ProtocolError, Quorum, Replica, RoomInput, SignedEnvelope};
use proptest::prelude::*;
use proptest::sample::Index;

use crate::bluff::{self, BluffBot};
use crate::{Fault, Sim, SimConfig, SimError};

const MAX_MOVES: usize = 5_000;

/// 24 cases keep CI fast; set `PROPTEST_CASES` for a deeper local run.
fn config() -> ProptestConfig {
    let default = ProptestConfig::default();
    let cases = match std::env::var_os("PROPTEST_CASES") {
        Some(_) => default.cases,
        None => 24,
    };
    ProptestConfig { cases, ..default }
}

#[derive(Clone, Debug)]
enum Op {
    /// Up to this many bot moves.
    Moves(u8),
    Fault(FaultKind),
    /// The chosen seat drops and rejoins by replaying the log.
    DropRejoin(Index),
}

#[derive(Clone, Debug)]
enum FaultKind {
    /// A seat other than the one to act passes.
    OutOfTurn(Index),
    /// The seat to act plays a card from another seat's hand.
    NotHeld(Index),
    /// The seat to act sends undecodable action bytes.
    Garbage,
    /// The seat to act signs its move; the payload is swapped in transit.
    Tampered,
    /// Another seat's key signs the move of the seat to act.
    Forged(Index),
    /// The seat to act signs its move; a signature byte flips in transit.
    CorruptSignature,
    /// A seat reports a dealer task when none is pending.
    DealerReport(Index),
    /// A seat sends a bad dealer message: one of its own logged messages (key share,
    /// shuffle or decryption shares) with one byte flipped (mental dealing), or a message
    /// for the next hand.
    DealerMessage(Index, Index, u8),
}

/// The rejection every party must give.
#[derive(Clone, Debug)]
enum Expect {
    BadSignature(Seat),
    /// The room or the rules refuse the input.
    Room,
    /// The receiving peer's dealer refuses a message from this seat.
    Dealer(Seat),
    Exact(ProtocolError),
}

impl Expect {
    fn matches(&self, error: &ProtocolError) -> bool {
        match self {
            Expect::BadSignature(seat) => *error == ProtocolError::BadSignature { seat: *seat },
            Expect::Room => matches!(error, ProtocolError::Room(_)),
            Expect::Dealer(seat) => {
                matches!(error, ProtocolError::Dealer { seat: s, .. } if s == seat)
            }
            Expect::Exact(e) => error == e,
        }
    }
}

fn op() -> impl Strategy<Value = Op> {
    let fault = prop_oneof![
        any::<Index>().prop_map(FaultKind::OutOfTurn),
        any::<Index>().prop_map(FaultKind::NotHeld),
        Just(FaultKind::Garbage),
        Just(FaultKind::Tampered),
        any::<Index>().prop_map(FaultKind::Forged),
        Just(FaultKind::CorruptSignature),
        any::<Index>().prop_map(FaultKind::DealerReport),
        (any::<Index>(), any::<Index>(), 1..=u8::MAX)
            .prop_map(|(s, b, m)| FaultKind::DealerMessage(s, b, m)),
    ];
    prop_oneof![
        4 => (1..25u8).prop_map(Op::Moves),
        4 => fault.prop_map(Op::Fault),
        1 => any::<Index>().prop_map(Op::DropRejoin),
    ]
}

fn new_sim(seats: u8, decks: u8, seed: u64, mental: bool) -> Sim {
    let mut sim = lobby(seats, decks, seed, mental);
    sim.start().unwrap();
    sim
}

/// A Bluff room with `seats` peers, not started.
fn lobby(seats: u8, decks: u8, seed: u64, mental: bool) -> Sim {
    let settings = RoomSettings {
        game: GameId::new("bluff").unwrap(),
        options: BluffOptions { decks }.to_bytes().unwrap(),
        starting_coins: Coins::ZERO,
        rejoin_timeout_secs: 60,
        shuffle_rounds: None,
        stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
        connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
    };
    let config = SimConfig {
        seats,
        settings,
        seed,
        mental,
    };
    Sim::new(config, Box::new(Bluff::plugin())).unwrap()
}

/// A lobby settings change: by the host, or by another seat (refused).
#[derive(Clone, Debug)]
struct Override {
    rounds: Option<u16>,
    by_host: bool,
    other: Index,
}

fn override_op() -> impl Strategy<Value = Override> {
    // Up to 64 rounds: every peer proves or verifies every shuffle, so stay near the floor.
    let rounds = prop::option::of(ShuffleRounds::MIN.get()..=64);
    (rounds, prop::bool::weighted(0.7), any::<Index>()).prop_map(|(rounds, by_host, other)| {
        Override {
            rounds,
            by_host,
            other,
        }
    })
}

fn set_rounds(sim: &Sim, rounds: Option<ShuffleRounds>) -> RoomInput {
    let mut settings = sim.replica().unwrap().room().settings().clone();
    settings.shuffle_rounds = rounds;
    RoomInput::SetSettings(settings)
}

/// The rounds of every logged shuffle of hand 1.
fn logged_rounds(replica: &Replica) -> Vec<u16> {
    replica
        .dealer_messages(1)
        .unwrap()
        .into_iter()
        .filter_map(|(from, body)| {
            match MentalMsg::from_dealer_msg(from, &DealerMsg { hand: 1, body }).ok()? {
                MentalMsg::Shuffle(s) => {
                    let ShuffleProof::CutAndChoose(p) = s.proof;
                    Some(p.rounds)
                }
                _ => None,
            }
        })
        .collect()
}

/// Fewer cases than the fault property: every case runs a whole mental-poker game.
fn rounds_config() -> ProptestConfig {
    let default = ProptestConfig::default();
    let cases = match std::env::var_os("PROPTEST_CASES") {
        Some(_) => default.cases,
        None => 8,
    };
    ProptestConfig { cases, ..default }
}

fn ended(sim: &Sim) -> bool {
    matches!(sim.replica().unwrap().room().phase(), Phase::Ended { .. })
}

/// Seat to act (seat 0 once the game is over: every action is then rejected anyway).
fn turn(sim: &Sim) -> Seat {
    bluff::view(sim, sim.sequencer())
        .unwrap()
        .turn
        .unwrap_or(Seat(0))
}

fn act(action: &BluffAction) -> RoomInput {
    RoomInput::Act(action.to_bytes().unwrap())
}

fn moves(sim: &mut Sim, bot: &mut BluffBot, n: u8) {
    for _ in 0..n {
        if ended(sim) {
            return;
        }
        let seat = turn(sim);
        let action = bot.choose(&bluff::view(sim, seat).unwrap());
        bluff::act(sim, seat, &action).unwrap();
    }
}

/// The fault to inject now and the rejection it must get.
fn fault(sim: &Sim, bot: &mut BluffBot, kind: &FaultKind, seats: u8) -> (Fault, Expect) {
    let actor = turn(sim);
    let other = |i: &Index| {
        let k = i.index(usize::from(seats - 1)) as u8;
        Seat((actor.index() + 1 + k) % seats)
    };
    let view = bluff::view(sim, actor).unwrap();
    // The move the seat to act would make (any input once the game is over).
    let honest = if ended(sim) {
        act(&BluffAction::Pass)
    } else {
        act(&bot.choose(&view))
    };
    match kind {
        FaultKind::OutOfTurn(i) => (
            Fault::IllegalAction {
                seat: other(i),
                action: BluffAction::Pass.to_bytes().unwrap(),
            },
            Expect::Room,
        ),
        FaultKind::NotHeld(i) => {
            let owner = other(i);
            let foreign = bluff::view(sim, owner).unwrap().hand.keys().copied().next();
            let slots: Vec<_> = foreign.into_iter().collect();
            let action = if view.leading {
                BluffAction::Lead {
                    rank: Rank::Ace,
                    slots,
                }
            } else {
                BluffAction::Play { slots }
            };
            let action = action.to_bytes().unwrap();
            (
                Fault::IllegalAction {
                    seat: actor,
                    action,
                },
                Expect::Room,
            )
        }
        FaultKind::Garbage => (
            Fault::IllegalAction {
                seat: actor,
                action: vec![0xff, 0xff],
            },
            Expect::Room,
        ),
        FaultKind::Tampered => {
            let replacement = if honest == act(&BluffAction::Pass) {
                act(&BluffAction::Challenge)
            } else {
                act(&BluffAction::Pass)
            };
            let fault = Fault::TamperedPayload {
                seat: actor,
                input: honest,
                replacement: Box::new(replacement),
            };
            (fault, Expect::BadSignature(actor))
        }
        FaultKind::Forged(i) => {
            let fault = Fault::ForgedSigner {
                seat: actor,
                impostor: other(i),
                input: honest,
            };
            (fault, Expect::BadSignature(actor))
        }
        FaultKind::CorruptSignature => (
            Fault::CorruptSignature {
                seat: actor,
                input: honest,
            },
            Expect::BadSignature(actor),
        ),
        FaultKind::DealerReport(i) => {
            let fault = Fault::DealerReport {
                seat: other(i),
                cards: Revealed::new(),
            };
            if ended(sim) {
                (fault, Expect::Room)
            } else {
                let none = ProtocolError::Room(RoomError::NoDealerTask);
                (fault, Expect::Exact(none))
            }
        }
        FaultKind::DealerMessage(i, at, mask) => {
            let seat = other(i);
            let replica = sim.replica().unwrap();
            let hand = replica.room().hand_number();
            // One of the seat's logged messages (key share, shuffle or shares), picked by the
            // mask.
            let own: Vec<Vec<u8>> = replica
                .dealer_messages(hand)
                .unwrap()
                .into_iter()
                .filter(|(s, _)| *s == seat)
                .map(|(_, body)| body)
                .collect();
            let own = (!own.is_empty()).then(|| own[usize::from(*mask) % own.len()].clone());
            let (hand, body, expect) = match own {
                _ if ended(sim) => {
                    let ended = ProtocolError::NoHand { phase: "ended" };
                    (hand, vec![1], Expect::Exact(ended))
                }
                Some(mut body) => {
                    let j = at.index(body.len());
                    body[j] ^= mask;
                    (hand, body, Expect::Dealer(seat))
                }
                None => {
                    let wrong = ProtocolError::DealerHand {
                        expected: hand,
                        got: hand + 1,
                    };
                    (hand + 1, vec![1], Expect::Exact(wrong))
                }
            };
            (Fault::DealerMessage { seat, hand, body }, expect)
        }
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn random_faults_and_drops_never_break_agreement(
        seats in 2..=6u8,
        decks in 1..=2u8,
        seed in any::<u64>(),
        mental in any::<bool>(),
        ops in prop::collection::vec(op(), 0..16),
    ) {
        // Every peer verifies every seat's shuffle proof: keep mental tables small.
        let seats = if mental { seats.min(4) } else { seats };
        let mut sim = new_sim(seats, decks, seed, mental);
        let mut bot = BluffBot::new(seed, decks);
        for op in &ops {
            match op {
                Op::Moves(n) => moves(&mut sim, &mut bot, *n),
                Op::Fault(kind) => {
                    let (fault, expect) = fault(&sim, &mut bot, kind, seats);
                    let before = sim.agreement().unwrap();
                    let report = sim.inject(fault.clone()).unwrap();
                    prop_assert!(
                        expect.matches(&report.sequencer),
                        "{:?} got {:?}, expected {:?}", fault, report.sequencer, expect
                    );
                    prop_assert_eq!(report.peers.len(), usize::from(seats));
                    for error in report.peers.values() {
                        prop_assert_eq!(error, &report.sequencer);
                    }
                    prop_assert_eq!(sim.agreement().unwrap(), before);
                }
                Op::DropRejoin(i) if !ended(&sim) => {
                    let seat = Seat(i.index(usize::from(seats)) as u8);
                    let hand = sim.peer(seat).unwrap().hand().clone();
                    sim.drop_peer(seat).unwrap();
                    sim.rejoin(seat).unwrap();
                    prop_assert_eq!(sim.peer(seat).unwrap().hand(), &hand);
                    prop_assert_eq!(sim.replica().unwrap().room().phase(), &Phase::Playing);
                }
                Op::DropRejoin(_) => {}
            }
        }

        bluff::play(&mut sim, &mut bot, MAX_MOVES).unwrap();
        prop_assert!(ended(&sim));
        let state = sim.agreement().unwrap();

        // One hand: one checkpoint, signed by every seat and valid for every peer.
        let cps = sim.checkpoints();
        prop_assert_eq!(cps.len(), 1);
        let replica = sim.replica().unwrap();
        let log = replica.log();
        prop_assert_eq!(cps[0].checkpoint.seq + 1, log.len());
        prop_assert_eq!(cps[0].checkpoint.state_hash, state);
        prop_assert_eq!(cps[0].sigs.len(), usize::from(seats));
        for s in 0..seats {
            let peer = sim.peer(Seat(s)).unwrap().replica().unwrap();
            prop_assert_eq!(cps[0].verify_against(&peer.room_id(), peer.log()), Ok(()));
            prop_assert_eq!(cps[0].check_quorum(peer.keys(), &peer.electorate(), Quorum::All), Ok(()));
        }

        // A late joiner rebuilds the same room from the log alone; faults left no trace.
        let plugin = Bluff::plugin();
        let late = Replica::replay(replica.genesis().clone(), log.entries(), &[&plugin]).unwrap();
        prop_assert_eq!(late.room().state_hash().unwrap(), state);
        prop_assert_eq!(late.log().head(), log.head());
        prop_assert_eq!(late.keys(), replica.keys());
        // Private cards never cross the network with mental dealing; otherwise the test
        // dealer sends exactly one deal and one card per card handed over.
        let stats = sim.network().stats();
        let private = if mental { 0 } else { 52 * u64::from(decks) + stats.released };
        prop_assert_eq!(stats.private, private);
        if mental {
            prop_assert_eq!(stats.released, 0);
        }

        // Mental dealing: one key share and one shuffle per seat in the log, then share
        // batches; every dealer holds the joint key and shuffled deck a spectator rebuilds
        // from the log alone, and every reported card is what the logged shares open to.
        let msgs = late.dealer_messages(1).unwrap();
        if mental {
            let kinds: Vec<u8> = msgs
                .iter()
                .map(|(s, body)| {
                    let msg = DealerMsg { hand: 1, body: body.clone() };
                    match MentalMsg::from_dealer_msg(*s, &msg) {
                        Ok(MentalMsg::KeyShare(_)) => 0,
                        Ok(MentalMsg::Shuffle(_)) => 1,
                        _ => 2,
                    }
                })
                .collect();
            let n = usize::from(seats);
            prop_assert!(kinds[..2 * n].iter().zip([0, 1].iter().flat_map(|k| std::iter::repeat_n(k, n))).all(|(a, b)| a == b));
            prop_assert!(kinds[2 * n..].iter().all(|&k| k == 2) && kinds.len() >= 3 * n);
            let setup = HandSetup::for_room(late.room()).unwrap().unwrap();
            let mut public = HandVerifier::new(late.room_id().0, setup);
            for (from, body) in msgs {
                prop_assert_eq!(public.receive(from, &DealerMsg { hand: 1, body }), Ok(()));
            }
            for entry in log.entries() {
                let env = SignedEnvelope::from_entry(entry).unwrap();
                if let RoomInput::DealerDone(cards) = RoomInput::from_bytes(&env.payload).unwrap() {
                    for (slot, card) in cards.iter() {
                        prop_assert_eq!(public.open(slot), Ok(card));
                    }
                }
            }
            prop_assert!(public.is_shuffled());
            let room = late.room_id().0;
            let joint = public.joint_key().unwrap();
            let initial = EncryptedDeck::initial(room, DeckSpec::standard(decks).unwrap(), joint);
            prop_assert_eq!(public.initial_deck(), Some(&initial));
            for s in 0..seats {
                let dealer = sim.peer(Seat(s)).unwrap().dealer().unwrap();
                prop_assert_eq!(dealer.joint_key(), Some(joint));
                prop_assert_eq!(dealer.deck(), public.deck());
            }
        } else {
            prop_assert!(msgs.is_empty());
        }
    }

    /// The same seed and the same operations give the same log, faults and drops included.
    #[test]
    fn simulated_games_are_reproducible(
        seed in any::<u64>(),
        mental in any::<bool>(),
        ops in prop::collection::vec(op(), 0..8),
    ) {
        // Mental runs use two seats: each run proves and verifies every shuffle.
        let seats = if mental { 2 } else { 3 };
        let run = || {
            let mut sim = new_sim(seats, 1, seed, mental);
            let mut bot = BluffBot::new(seed, 1);
            for op in &ops {
                match op {
                    Op::Moves(n) => moves(&mut sim, &mut bot, *n),
                    Op::Fault(kind) => {
                        let (fault, _) = fault(&sim, &mut bot, kind, seats);
                        sim.inject(fault).unwrap();
                    }
                    Op::DropRejoin(i) if !ended(&sim) => {
                        let seat = Seat(i.index(usize::from(seats)) as u8);
                        sim.drop_peer(seat).unwrap();
                        sim.rejoin(seat).unwrap();
                    }
                    Op::DropRejoin(_) => {}
                }
            }
            bluff::play(&mut sim, &mut bot, MAX_MOVES).unwrap();
            sim.replica().unwrap().log().head()
        };
        prop_assert_eq!(run(), run());
    }
}

proptest! {
    #![proptest_config(rounds_config())]

    /// Random lobby overrides of the shuffle rounds: only the host's count, the last one
    /// wins, it is fixed at the start, and every shuffle, dealer, spectator and late joiner
    /// uses exactly the agreed value.
    #[test]
    fn host_round_overrides_reach_every_dealer(
        seats in 2..=3u8,
        seed in any::<u64>(),
        overrides in prop::collection::vec(override_op(), 0..5),
        after_start in any::<Option<u16>>(),
    ) {
        let mut sim = lobby(seats, 1, seed, true);
        let mut agreed = None;
        for o in &overrides {
            let rounds = o.rounds.map(|k| ShuffleRounds::new(k).unwrap());
            let set = set_rounds(&sim, rounds);
            let before = sim.agreement().unwrap();
            if o.by_host {
                sim.sequence(Seat(0), &set).unwrap();
                agreed = rounds;
            } else {
                let seat = Seat(1 + o.other.index(usize::from(seats - 1)) as u8);
                let refused = sim.sequence(seat, &set);
                prop_assert!(
                    matches!(
                        &refused,
                        Err(SimError::Rejected {
                            error: ProtocolError::Room(RoomError::NotHost(s)),
                            ..
                        }) if *s == seat
                    ),
                    "{:?}", refused
                );
                prop_assert_eq!(sim.agreement().unwrap(), before);
            }
        }
        sim.start().unwrap();
        let expected = agreed.unwrap_or(ShuffleRounds::MIN);

        // After the start nobody may change it, valid count or not.
        if let Some(k) = after_start.and_then(|k| ShuffleRounds::new(k).ok()) {
            let set = set_rounds(&sim, Some(k));
            let before = sim.agreement().unwrap();
            let late = sim.sequence(Seat(0), &set);
            prop_assert!(
                matches!(
                    &late,
                    Err(SimError::Rejected {
                        error: ProtocolError::Room(RoomError::InvalidTransition { .. }),
                        ..
                    })
                ),
                "{:?}", late
            );
            prop_assert_eq!(sim.agreement().unwrap(), before);
        }

        let replica = sim.replica().unwrap();
        prop_assert_eq!(logged_rounds(replica), vec![expected.get(); usize::from(seats)]);
        for s in 0..seats {
            let peer = sim.peer(Seat(s)).unwrap();
            prop_assert_eq!(peer.replica().unwrap().room().shuffle_rounds(), Some(expected));
            let verifier = peer.dealer().unwrap().verifier().unwrap();
            prop_assert_eq!(verifier.setup().shuffle_rounds, expected);
            prop_assert!(verifier.is_shuffled());
        }

        let mut bot = BluffBot::new(seed, 1);
        bluff::play(&mut sim, &mut bot, MAX_MOVES).unwrap();
        prop_assert!(ended(&sim));
        let state = sim.agreement().unwrap();

        // A late joiner derives the same rounds from the log alone, and a spectator's
        // verifier accepts every logged message under them.
        let replica = sim.replica().unwrap();
        let plugin = Bluff::plugin();
        let late = Replica::replay(
            replica.genesis().clone(),
            replica.log().entries(),
            &[&plugin],
        )
        .unwrap();
        prop_assert_eq!(late.room().state_hash().unwrap(), state);
        prop_assert_eq!(late.room().shuffle_rounds(), Some(expected));
        let setup = HandSetup::for_room(late.room()).unwrap().unwrap();
        prop_assert_eq!(setup.shuffle_rounds, expected);
        let mut public = HandVerifier::new(late.room_id().0, setup);
        for (from, body) in late.dealer_messages(1).unwrap() {
            prop_assert_eq!(public.receive(from, &DealerMsg { hand: 1, body }), Ok(()));
        }
        prop_assert!(public.is_shuffled());
    }
}
