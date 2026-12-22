//! Sessions of one Bluff room driven by a minimal in-test sequencer.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cipher_cards_bluff::{Bluff, BluffOptions};
use cipher_cards_core::RoomError;
use cipher_cards_core::{
    Card, Coins, GameId, GamePlugin, Phase, Rank, Revealed, RoomSettings, Seat, SeatSet, SlotId,
    Suit,
};
use cipher_cards_protocol::testing::{test_key, test_name};
use cipher_cards_protocol::{
    KickMotion, KickReason, ProtocolError, RemovalCause, RoomGenesis, RoomInput, SignedEnvelope,
};

use crate::{DealerMode, DealerSeed, Executor, Session, SessionError};

struct Table {
    plugin: Box<dyn GamePlugin>,
    sessions: BTreeMap<Seat, Session>,
    mental: bool,
}

impl Table {
    /// A Bluff lobby with `seats` sessions (seat 0 created the room).
    fn new(seats: u8, mental: bool) -> Self {
        let settings = RoomSettings {
            game: GameId::new("bluff").unwrap(),
            options: BluffOptions { decks: 1 }.to_bytes().unwrap(),
            starting_coins: Coins::ZERO,
            rejoin_timeout_secs: 300,
            shuffle_rounds: None,
            stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
            connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
        };
        let genesis =
            RoomGenesis::new(settings, test_key(0).verifying_key(), test_name(0), [7; 16]);
        let host = Session::create(test_key(0), genesis, mode(0, mental)).unwrap();
        let mut table = Table {
            plugin: Box::new(Bluff::plugin()),
            sessions: BTreeMap::from([(Seat(0), host)]),
            mental,
        };
        for s in 1..seats {
            table.join(Seat(s));
        }
        table
    }

    fn host(&self) -> &Session {
        &self.sessions[&Seat(0)]
    }

    /// `seat` replays the host's log and joins.
    fn join(&mut self, seat: Seat) {
        let host = self.host().replica();
        let session = Session::replay(
            seat,
            test_key(seat.index()),
            host.genesis().clone(),
            host.log().entries(),
            &[self.plugin.as_ref()],
            mode(seat.index(), self.mental),
        )
        .unwrap();
        let join = RoomInput::Join {
            key: session.verifying_key(),
            name: test_name(seat.index()),
        };
        self.sessions.insert(seat, session);
        self.submit(seat, &join);
    }

    /// `seat` signs `input`; every session accepts it.
    fn submit(&mut self, seat: Seat, input: &RoomInput) -> SignedEnvelope {
        let env = self.sessions.get_mut(&seat).unwrap().sign(input).unwrap();
        for session in self.sessions.values_mut() {
            session.receive(&env, &[self.plugin.as_ref()]).unwrap();
        }
        env
    }

    /// Submits queued dealer messages until none is left, then the host's report.
    fn deal(&mut self) {
        loop {
            let next = self.sessions.iter_mut().find_map(|(&seat, session)| {
                session.take_dealer_message(|_| true).map(|m| (seat, m))
            });
            let Some((seat, msg)) = next else { break };
            let input = RoomInput::Dealer {
                hand: msg.hand,
                body: msg.body,
            };
            self.submit(seat, &input);
        }
        let cards = self.sessions.get_mut(&Seat(0)).unwrap().take_report();
        self.submit(Seat(0), &RoomInput::DealerDone(cards.unwrap()));
    }

    /// Delivers `env` to `seat` alone.
    fn deliver(&mut self, seat: Seat, env: &SignedEnvelope) -> Result<(), SessionError> {
        let plugins = [self.plugin.as_ref()];
        self.sessions.get_mut(&seat).unwrap().receive(env, &plugins)
    }
}

fn mode(seat: u8, mental: bool) -> DealerMode {
    if mental {
        DealerMode::Mental(DealerSeed::fixed([seat + 1; 32]))
    } else {
        DealerMode::Trusted
    }
}

fn dealer_rejection(result: Result<(), SessionError>) -> (Seat, String) {
    match result {
        Err(SessionError::Rejected(ProtocolError::Dealer { seat, reason })) => (seat, reason),
        other => panic!("expected a dealer rejection, got {other:?}"),
    }
}

#[test]
fn a_pending_seat_checks_the_hand_with_a_public_verifier() {
    let mut table = Table::new(3, true);
    table.submit(Seat(0), &RoomInput::Start);
    table.join(Seat(3));
    let late = &table.sessions[&Seat(3)];
    assert!(late.replica().room().pending().contains(Seat(3)));
    assert_eq!(late.dealer().unwrap().hand(), None);
    let public = late.public_verifier().unwrap();
    assert_eq!(public.setup().hand, 1);
    assert!(!public.is_shuffled());

    // A report before any share is logged: the pending seat rejects it on its own.
    let early = table
        .sessions
        .get_mut(&Seat(0))
        .unwrap()
        .sign(&RoomInput::DealerDone(Revealed::new()));
    let (seat, reason) = dealer_rejection(table.deliver(Seat(3), &early.unwrap()));
    assert_eq!(seat, Seat(0));
    assert!(reason.starts_with("dealer report rejected: task not dealt yet"));

    // The real deal: the pending seat checks every message and the report.
    table.deal();
    let late = &table.sessions[&Seat(3)];
    assert_eq!(*late.replica().room().phase(), Phase::Playing);
    assert_eq!(
        late.replica().log().head(),
        table.host().replica().log().head()
    );
    let public = late.public_verifier().unwrap();
    assert!(public.is_shuffled());
    assert_eq!(
        public.joint_key(),
        table.host().dealer().unwrap().joint_key()
    );
    assert!(late.hand().is_empty() && late.outbox().is_empty());
    let dealt: usize = (0..3).map(|s| table.sessions[&Seat(s)].hand().len()).sum();
    assert_eq!(dealt, 52);

    // Bad dealer traffic from a seated seat: a resent key share and garbage.
    let logged = table.host().replica().dealer_messages(1).unwrap();
    let head = late.replica().log().head();
    for body in [logged[1].1.clone(), vec![0xff; 3]] {
        let input = RoomInput::Dealer { hand: 1, body };
        let env = table
            .sessions
            .get_mut(&Seat(2))
            .unwrap()
            .sign(&input)
            .unwrap();
        let (seat, _) = dealer_rejection(table.deliver(Seat(3), &env));
        assert_eq!(seat, Seat(2));
    }
    assert_eq!(table.sessions[&Seat(3)].replica().log().head(), head);
}

#[test]
fn swapped_sessions_sign_and_deal_as_their_new_seats() {
    let mut table = Table::new(3, true);
    table.submit(Seat(0), &RoomInput::SwapSeats(Seat(1), Seat(2)));
    let key_one = test_key(1).verifying_key();
    let moved = &table.sessions[&Seat(1)];
    assert_eq!(moved.verifying_key(), key_one);
    assert_eq!(moved.seat(), Seat(2));
    assert_eq!(moved.dealer().unwrap().seat(), Seat(2));
    // The host swaps itself too; every session then signs as its new seat.
    table.submit(Seat(0), &RoomInput::SwapSeats(Seat(0), Seat(1)));
    let sessions = std::mem::take(&mut table.sessions);
    table.sessions = sessions.into_values().map(|s| (s.seat(), s)).collect();
    assert_eq!(
        table.sessions[&Seat(1)].verifying_key(),
        test_key(0).verifying_key()
    );
    assert_eq!(table.sessions[&Seat(2)].verifying_key(), key_one);
    assert_eq!(table.host().replica().room().host(), Some(Seat(1)));

    // The game deals to the new seats: seat 0 (key 2) gets 18 cards, the others 17.
    let host = table
        .sessions
        .get_mut(&Seat(1))
        .unwrap()
        .sign(&RoomInput::Start)
        .unwrap();
    for session in table.sessions.values_mut() {
        session.receive(&host, &[table.plugin.as_ref()]).unwrap();
    }
    loop {
        let next = table
            .sessions
            .iter_mut()
            .find_map(|(&seat, session)| session.take_dealer_message(|_| true).map(|m| (seat, m)));
        let Some((seat, msg)) = next else { break };
        let input = RoomInput::Dealer {
            hand: msg.hand,
            body: msg.body,
        };
        table.submit(seat, &input);
    }
    let cards = table.sessions.get_mut(&Seat(1)).unwrap().take_report();
    table.submit(Seat(1), &RoomInput::DealerDone(cards.unwrap()));
    let counts: Vec<usize> = (0..3)
        .map(|s| table.sessions[&Seat(s)].hand().len())
        .collect();
    assert_eq!(counts, [18, 17, 17]);
    let session = &table.sessions[&Seat(0)];
    assert_eq!(session.verifying_key(), test_key(2).verifying_key());
    assert!(!session.legal_actions().unwrap().is_empty());
}

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn seats(s: &[u8]) -> SeatSet {
    s.iter().map(|&s| Seat(s)).collect()
}

#[test]
fn each_session_times_the_stall_itself_and_only_voters_sign() {
    let bluff = Bluff::plugin();
    let mut table = Table::new(3, true);
    table.submit(Seat(0), &RoomInput::Start);
    table.join(Seat(3));
    // Every seat's key share is queued: each session is sure only of itself.
    for s in 0..3 {
        let wait = table
            .sessions
            .get_mut(&Seat(s))
            .unwrap()
            .dealer_wait(secs(0));
        assert_eq!(wait.unwrap().seats, seats(&[s]));
    }
    // Seats 0 and 1 publish; seat 2 withholds its key share. From the next reading on,
    // everyone waits on seat 2, each by its own clock.
    for s in [0, 1] {
        let msg = table
            .sessions
            .get_mut(&Seat(s))
            .unwrap()
            .take_dealer_message(|_| true)
            .unwrap();
        let input = RoomInput::Dealer {
            hand: msg.hand,
            body: msg.body,
        };
        table.submit(Seat(s), &input);
    }
    for s in 0..4 {
        let wait = table
            .sessions
            .get_mut(&Seat(s))
            .unwrap()
            .dealer_wait(secs(10));
        let wait = wait.unwrap();
        assert_eq!((wait.hand, &wait.seats), (1, &seats(&[2])));
        assert_eq!((wait.waited, wait.deadline), (secs(0), secs(60)));
    }
    fn session(table: &mut Table, s: u8) -> &mut Session {
        table.sessions.get_mut(&Seat(s)).unwrap()
    }
    assert_eq!(
        session(&mut table, 0).dealer_wait(secs(40)).unwrap().waited,
        secs(30)
    );
    // The deadline is the stall timeout (60 s), not the rejoin timeout (300 s).
    assert!(matches!(
        session(&mut table, 0).propose_kick(Seat(2), secs(69), &[&bluff]),
        Err(SessionError::Refused {
            motion: "kick",
            seat: Seat(2),
            ..
        })
    ));
    let mut motion = session(&mut table, 0)
        .propose_kick(Seat(2), secs(70), &[&bluff])
        .unwrap();
    assert_eq!(motion.body.reason, KickReason::Stall);
    // Seat 1 signs only once its own clock agrees; the target and the pending seat never.
    assert!(matches!(
        session(&mut table, 1).endorse_kick(&motion, secs(50), &[&bluff]),
        Err(SessionError::Refused { .. })
    ));
    for s in [2, 3] {
        assert_eq!(
            session(&mut table, s).endorse_kick(&motion, secs(70), &[&bluff]),
            Err(SessionError::NotEligible { seat: Seat(s) })
        );
    }
    let sig = session(&mut table, 1)
        .endorse_kick(&motion, secs(70), &[&bluff])
        .unwrap();
    let host = table.host().replica();
    motion
        .add_signature(
            &host.room_id(),
            Seat(1),
            sig,
            host.keys(),
            &host.electorate(),
        )
        .unwrap();
    table.submit(Seat(0), &RoomInput::Kick(motion));
    assert_eq!(*table.host().replica().room().phase(), Phase::HandAborted);
    assert!(session(&mut table, 0).dealer_wait(secs(71)).is_none());

    // The kicked and the pending seat sign no checkpoint and no kick.
    for s in [2, 3] {
        assert_eq!(
            session(&mut table, s).sign_checkpoint().map(|_| ()),
            Err(SessionError::NotEligible { seat: Seat(s) })
        );
        assert_eq!(
            session(&mut table, s).propose_kick(Seat(1), secs(500), &[&bluff]),
            Err(SessionError::NotEligible { seat: Seat(s) })
        );
    }
    session(&mut table, 0).sign_checkpoint().unwrap();
}

#[test]
fn private_cards_come_from_a_central_dealer_only_in_trusted_mode() {
    let card = Card::new(Rank::Ace, Suit::Spades);
    let mut trusted = Table::new(2, false);
    let session = trusted.sessions.get_mut(&Seat(1)).unwrap();
    session.receive_private(1, SlotId(4), card).unwrap();
    assert_eq!(session.hand().get(SlotId(4)), Some(card));
    assert_eq!(session.hand_number(), 1);
    assert_eq!(session.take_report(), None);
    // A release for another hand is stale and ignored; one for this hand drops the card.
    session.release_private(2, SlotId(4)).unwrap();
    assert_eq!(session.hand().get(SlotId(4)), Some(card));
    session.release_private(1, SlotId(4)).unwrap();
    assert!(session.hand().is_empty());

    let mut mental = Table::new(2, true);
    let session = mental.sessions.get_mut(&Seat(1)).unwrap();
    assert_eq!(
        session.receive_private(1, SlotId(4), card),
        Err(SessionError::UnexpectedPrivate)
    );
    assert_eq!(
        session.release_private(1, SlotId(4)),
        Err(SessionError::UnexpectedPrivate)
    );
    assert!(session.hand().is_empty());
}

#[test]
fn a_resync_with_a_replica_keeps_the_hand_and_refuses_another_room() {
    let mut table = Table::new(2, true);
    table.submit(Seat(0), &RoomInput::Start);
    table.deal();
    let plugins = [table.plugin.as_ref()];
    let host = table.host().replica();
    let replica = cipher_cards_protocol::Replica::replay(
        host.genesis().clone(),
        host.log().entries(),
        &plugins,
    )
    .unwrap();
    let other = cipher_cards_protocol::Replica::new(RoomGenesis::new(
        host.room().settings().clone(),
        test_key(0).verifying_key(),
        test_name(0),
        [8; 16],
    ))
    .unwrap();
    let session = table.sessions.get_mut(&Seat(1)).unwrap();
    let hand = session.hand().clone();
    assert!(matches!(
        session.resync_replica(other),
        Err(SessionError::Protocol(ProtocolError::WrongRoom))
    ));
    assert_eq!(session.replica().log().len(), replica.log().len());
    session.resync_replica(replica).unwrap();
    assert_eq!(session.hand(), &hand);
}

#[test]
fn debug_output_hides_keys_and_cards() {
    let mut table = Table::new(2, true);
    table.submit(Seat(0), &RoomInput::Start);
    table.deal();
    let session = &table.sessions[&Seat(0)];
    let shown = format!("{session:?}");
    assert!(shown.contains("cards: 26"), "{shown}");
    for (_, card) in session.hand().iter() {
        assert!(!shown.contains(&format!("{card:?}")), "{shown}");
    }
    assert!(!shown.contains("key"), "{shown}");
}

#[test]
fn timeouts_and_handovers_are_co_signed_on_each_sessions_own_view() {
    fn session(table: &mut Table, s: u8) -> &mut Session {
        table.sessions.get_mut(&Seat(s)).unwrap()
    }
    let mut table = Table::new(4, false);
    table.submit(Seat(0), &RoomInput::Start);
    table.submit(Seat(0), &RoomInput::Disconnect(Seat(3)));
    for s in 0..4 {
        session(&mut table, s).observe(secs(0));
    }
    let waits = session(&mut table, 1).rejoin_waits(secs(100));
    assert_eq!(waits.len(), 1);
    assert_eq!(
        (waits[0].seat, waits[0].waited, waits[0].deadline),
        (Seat(3), secs(100), secs(300))
    );
    assert!(!waits[0].overdue());

    // Before the rejoin deadline nobody proposes or endorses; a connected seat is never
    // timed out; the target itself never signs.
    assert!(matches!(
        session(&mut table, 0).propose_timeout(Seat(3), secs(299)),
        Err(SessionError::Refused {
            motion: "timeout",
            seat: Seat(3),
            ..
        })
    ));
    assert!(matches!(
        session(&mut table, 0).propose_timeout(Seat(1), secs(400)),
        Err(SessionError::Refused { .. })
    ));
    let mut motion = session(&mut table, 0)
        .propose_timeout(Seat(3), secs(300))
        .unwrap();
    assert!(matches!(
        session(&mut table, 1).endorse_timeout(&motion, secs(250)),
        Err(SessionError::Refused { .. })
    ));
    assert_eq!(
        session(&mut table, 3).endorse_timeout(&motion, secs(300)),
        Err(SessionError::NotEligible { seat: Seat(3) })
    );
    let sig = session(&mut table, 1)
        .endorse_timeout(&motion, secs(300))
        .unwrap();
    let host = table.host().replica();
    motion
        .add_signature(
            &host.room_id(),
            Seat(1),
            sig,
            host.keys(),
            &host.electorate(),
        )
        .unwrap();
    table.submit(Seat(0), &RoomInput::Timeout(motion));
    assert!(table.host().replica().room().removed().contains(Seat(3)));
    assert!(session(&mut table, 0).rejoin_waits(secs(301)).is_empty());
    // The removed seat is banned: everything it signs is rejected.
    let env = table
        .sessions
        .get_mut(&Seat(3))
        .unwrap()
        .sign(&RoomInput::Reconnect)
        .unwrap();
    assert_eq!(
        table.deliver(Seat(0), &env),
        Err(SessionError::Rejected(ProtocolError::Room(
            RoomError::Removed(Seat(3))
        )))
    );

    // The host drops; seat 1 is the new host and takes over with seat 2's signature.
    table.submit(Seat(0), &RoomInput::NextHand);
    table.submit(Seat(1), &RoomInput::Disconnect(Seat(0)));
    assert_eq!(table.host().replica().room().host(), Some(Seat(1)));
    assert!(matches!(
        session(&mut table, 2).propose_handover(),
        Err(SessionError::Refused {
            motion: "host handover",
            seat: Seat(2),
            ..
        })
    ));
    let mut handover = session(&mut table, 1).propose_handover().unwrap();
    assert_eq!(
        session(&mut table, 0).endorse_handover(&handover),
        Err(SessionError::NotEligible { seat: Seat(0) })
    );
    let mut stale = handover.clone();
    stale.body.last_seq -= 1;
    assert!(matches!(
        session(&mut table, 2).endorse_handover(&stale),
        Err(SessionError::Refused { .. })
    ));
    let sig = session(&mut table, 2).endorse_handover(&handover).unwrap();
    let replica = table.sessions[&Seat(1)].replica();
    handover
        .add_signature(
            &replica.room_id(),
            Seat(2),
            sig,
            replica.keys(),
            &replica.electorate(),
        )
        .unwrap();
    table.submit(Seat(1), &RoomInput::HostHandover(handover));
    assert_eq!(table.host().replica().room().host(), Some(Seat(1)));
}

#[test]
fn an_illegal_action_is_kept_as_evidence_and_kicks_its_signer() {
    fn session(table: &mut Table, s: u8) -> &mut Session {
        table.sessions.get_mut(&Seat(s)).unwrap()
    }
    let bluff = Bluff::plugin();
    let mut table = Table::new(3, true);
    table.submit(Seat(0), &RoomInput::Start);
    table.deal();
    let turn = (0..3)
        .map(Seat)
        .find(|s| !table.sessions[s].legal_actions().unwrap().is_empty())
        .unwrap();
    let action = table.sessions[&turn].legal_actions().unwrap().remove(0);
    let input = RoomInput::Act(action);
    // An honest session will not sign an action its rules refuse.
    let cheat = (1..3)
        .filter(|&s| Seat(s) != turn)
        .find(|&s| {
            matches!(
                session(&mut table, s).sign(&input),
                Err(SessionError::Rejected(ProtocolError::Room(_)))
            )
        })
        .unwrap();
    let other = (1..3).find(|&s| s != cheat).unwrap();
    let bad = session(&mut table, cheat).sign_unchecked(&input).unwrap();
    for s in [0, other] {
        assert!(matches!(
            table.deliver(Seat(s), &bad),
            Err(SessionError::Rejected(ProtocolError::Room(_)))
        ));
        assert!(table.sessions[&Seat(s)].holds_evidence(Seat(cheat)));
    }

    // The same action, legal for the seat on turn, is no evidence against it.
    let good = table.submit(turn, &input);
    let hand = table.host().replica().room().hand_number();
    let unfounded = KickMotion::kick(turn, hand, KickReason::IllegalAction(Box::new(good)));
    let voter = if turn == Seat(0) { other } else { 0 };
    assert!(matches!(
        session(&mut table, voter).endorse_kick(&unfounded, secs(0), &[&bluff]),
        Err(SessionError::Refused { motion: "kick", .. })
    ));

    // The illegal one still is, though the log moved on.
    let mut motion = session(&mut table, 0)
        .propose_kick(Seat(cheat), secs(0), &[&bluff])
        .unwrap();
    assert_eq!(motion.body.reason, KickReason::IllegalAction(Box::new(bad)));
    let sig = session(&mut table, other)
        .endorse_kick(&motion, secs(0), &[&bluff])
        .unwrap();
    let host = table.host().replica();
    motion
        .add_signature(
            &host.room_id(),
            Seat(other),
            sig,
            host.keys(),
            &host.electorate(),
        )
        .unwrap();
    table.submit(Seat(0), &RoomInput::Kick(motion.clone()));
    let removal = table.host().replica().removals().last().unwrap().clone();
    assert_eq!(removal.seat, Seat(cheat));
    assert_eq!(removal.cause, RemovalCause::Kicked(motion.body.reason));
}

/// Runs jobs in reverse order and counts them.
#[derive(Default)]
struct Counting(AtomicUsize);

impl Executor for Counting {
    fn run(&self, jobs: usize, job: &(dyn Fn(usize) + Sync)) {
        self.0.fetch_add(jobs, Ordering::Relaxed);
        (0..jobs).rev().for_each(job);
    }
}

#[test]
fn an_executor_runs_the_proof_rounds_without_changing_the_log() {
    let run = |with_executor: bool| {
        let mut table = Table::new(3, true);
        table.submit(Seat(0), &RoomInput::Start);
        table.join(Seat(3));
        let counters: Vec<Arc<Counting>> = (0..4).map(|_| Arc::default()).collect();
        if with_executor {
            for (session, counter) in table.sessions.values_mut().zip(&counters) {
                session.set_executor(counter.clone());
            }
        }
        table.deal();
        let jobs: Vec<usize> = counters
            .iter()
            .map(|c| c.0.load(Ordering::Relaxed))
            .collect();
        (table.host().replica().log().head(), jobs)
    };
    let (sequential, none) = run(false);
    let (parallel, jobs) = run(true);
    assert_eq!(parallel, sequential);
    assert!(none.iter().all(|&n| n == 0));
    // Three shuffles of 40 rounds: each seat proves one and checks two; the pending seat
    // checks all three on its public verifier.
    assert_eq!(jobs, [120, 120, 120, 120]);
}
