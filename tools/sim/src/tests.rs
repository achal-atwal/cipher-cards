//! Simulator scenarios: seeded and scripted Bluff games, faults, drop and rejoin, stalls
//! and kicks, co-signed timeouts and handovers, and size caps.

use std::collections::BTreeSet;
use std::time::Duration;

use cipher_cards_bluff::{Bluff, BluffAction, BluffOptions};
use cipher_cards_core::{
    Coins, DealerTask, DeckSpec, EndReason, GameId, Phase, Rank, Revealed, RoomError, RoomSettings,
    RuleError, Seat, SeatSet, ShuffleRounds, SlotId,
};
use cipher_cards_dealer::{Dealer, DealerInput, DealerMsg, DealerOutput, HandSetup};
use cipher_cards_dealer_mental::{
    CutAndChooseProof, DecryptionShare, EncryptedDeck, HandVerifier, JointKey, MentalDealer,
    MentalMsg, OpenError, Opening, SecretKey, SharesMsg, ShuffleMsg, ShuffleProof,
    ShuffleProofConfig, ShuffleStatement, ShuffleWitness, DEFAULT_ROUNDS, MAX_ROUNDS,
};
use cipher_cards_protocol::testing::test_key;
use cipher_cards_protocol::{
    HandoverMotion, KickMotion, KickReason, ProtocolError, Quorum, Replica, RoomId, RoomInput,
    SignedEnvelope, TimeoutMotion, MAX_DEALER_BODY, MAX_ENVELOPE_BYTES,
};
use cipher_cards_session::SessionError;

use crate::bluff::{self, BluffBot};
use crate::{Fault, Sim, SimConfig, SimError};

const MAX_MOVES: usize = 5_000;

fn sim(seats: u8, decks: u8, seed: u64) -> Sim {
    build(seats, decks, seed, false)
}

/// A started game whose peers also run mental-poker key setup every hand.
fn mental_sim(seats: u8, decks: u8, seed: u64) -> Sim {
    build(seats, decks, seed, true)
}

fn build(seats: u8, decks: u8, seed: u64, mental: bool) -> Sim {
    let mut sim = configure(seats, decks, seed, mental);
    sim.start().unwrap();
    sim
}

/// A Bluff room with `seats` peers, not started.
fn configure(seats: u8, decks: u8, seed: u64, mental: bool) -> Sim {
    let settings = RoomSettings {
        game: GameId::new("bluff").unwrap(),
        options: BluffOptions { decks }.to_bytes().unwrap(),
        starting_coins: Coins::ZERO,
        rejoin_timeout_secs: 60,
        shuffle_rounds: None,
        stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
        connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
    };
    Sim::new(
        SimConfig {
            seats,
            settings,
            seed,
            mental,
        },
        Box::new(Bluff::plugin()),
    )
    .unwrap()
}

/// Plays up to `n` bot moves (fewer if the game ends).
fn moves(sim: &mut Sim, bot: &mut BluffBot, n: usize) {
    for _ in 0..n {
        if matches!(sim.replica().unwrap().room().phase(), Phase::Ended { .. }) {
            return;
        }
        let turn = bluff::view(sim, sim.sequencer()).unwrap().turn.unwrap();
        let action = bot.choose(&bluff::view(sim, turn).unwrap());
        bluff::act(sim, turn, &action).unwrap();
    }
}

fn assert_game_over(sim: &Sim) {
    assert_eq!(
        *sim.replica().unwrap().room().phase(),
        Phase::Ended {
            reason: EndReason::GameOver
        }
    );
    sim.agreement().unwrap();
}

fn lead(slot: SlotId, rank: Rank) -> RoomInput {
    RoomInput::Act(
        BluffAction::Lead {
            rank,
            slots: vec![slot],
        }
        .to_bytes()
        .unwrap(),
    )
}

fn first_slot(sim: &Sim, seat: u8) -> SlotId {
    *bluff::view(sim, Seat(seat))
        .unwrap()
        .hand
        .keys()
        .next()
        .unwrap()
}

#[test]
fn seeded_games_agree_and_checkpoint() {
    let mut handed_over = 0;
    for (seats, decks, seed) in [(2, 1, 1), (3, 1, 2), (4, 1, 3), (6, 2, 4), (10, 2, 5)] {
        let mut sim = sim(seats, decks, seed);
        let summary = bluff::play(&mut sim, &mut BluffBot::new(seed, decks), MAX_MOVES).unwrap();
        assert_game_over(&sim);
        // Private cards went only to their owner: the round-robin deal of the whole deck, then
        // one card for each card of a pile handed over face down to the challenge's loser.
        let stats = sim.network().stats();
        assert_eq!(stats.private, 52 * u64::from(decks) + stats.released);
        handed_over += stats.released;
        // A card is in one seat's private hand at a time.
        let mut held = BTreeSet::new();
        for s in 0..seats {
            let peer = sim.peer(Seat(s)).unwrap();
            assert!(peer.hand().slots().all(|slot| held.insert(slot)));
        }
        // One hand: one checkpoint after the last entry, co-signed by every seat.
        let cps = sim.checkpoints();
        assert_eq!(cps.len(), 1, "{seats} seats");
        assert_eq!(cps[0].sigs.len(), usize::from(seats));
        assert_eq!(cps[0].checkpoint.seq + 1, summary.entries);
        let end = bluff::view(&sim, Seat(0)).unwrap();
        assert_eq!(end.winner, Some(summary.winner));
        assert_eq!(end.hand_sizes[&summary.winner], 0);
    }
    assert!(handed_over > 0, "no pile was handed over");
}

#[test]
fn same_seed_same_game() {
    let run = |seed: u64| {
        let mut sim = sim(4, 1, seed);
        let summary = bluff::play(&mut sim, &mut BluffBot::new(seed, 1), MAX_MOVES).unwrap();
        (summary, sim.replica().unwrap().log().head())
    };
    assert_eq!(run(7), run(7));
    assert_ne!(run(7).1, run(8).1);
}

#[test]
fn scripted_lie_and_challenges() {
    let mut sim = sim(3, 1, 11);
    let hand0 = bluff::view(&sim, Seat(0)).unwrap().hand;
    let (&slot, &card) = hand0.iter().next().unwrap();
    let lie = Rank::ALL.into_iter().find(|&r| r != card.rank).unwrap();
    sim.sequence(Seat(0), &lead(slot, lie)).unwrap();
    bluff::act(&mut sim, Seat(1), &BluffAction::Challenge).unwrap();
    // Every peer sees the same outcome: seat 0 lied and took its card back.
    for s in 0..3 {
        let v = bluff::view(&sim, Seat(s)).unwrap();
        let outcome = v.last_challenge.unwrap();
        assert!(!outcome.truthful);
        assert_eq!(outcome.shown.get(&slot), Some(&card));
        assert_eq!(v.hand_sizes[&Seat(0)], 18);
        assert_eq!(v.turn, Some(Seat(1)));
        assert!(v.leading);
    }
    // Seat 1 leads the truth and seat 2 challenges wrongly.
    let hand1 = bluff::view(&sim, Seat(1)).unwrap().hand;
    let (&slot1, card1) = hand1.iter().next().unwrap();
    sim.sequence(Seat(1), &lead(slot1, card1.rank)).unwrap();
    bluff::act(&mut sim, Seat(2), &BluffAction::Challenge).unwrap();
    let v = bluff::view(&sim, Seat(0)).unwrap();
    assert!(v.last_challenge.unwrap().truthful);
    assert_eq!(v.hand_sizes[&Seat(2)], 18);
    assert_eq!(v.turn, Some(Seat(1)));
    bluff::play(&mut sim, &mut BluffBot::new(11, 1), MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

#[test]
fn faults_are_rejected_by_everyone() {
    let mut sim = sim(3, 1, 21);
    let (slot0, slot1, slot2) = (
        first_slot(&sim, 0),
        first_slot(&sim, 1),
        first_slot(&sim, 2),
    );
    let bad_sig = ProtocolError::BadSignature { seat: Seat(0) };
    let ace = |slot| {
        BluffAction::Lead {
            rank: Rank::Ace,
            slots: vec![slot],
        }
        .to_bytes()
        .unwrap()
    };

    // Out of turn: seat 1 leads during seat 0's lead.
    let report = sim
        .inject(Fault::IllegalAction {
            seat: Seat(1),
            action: ace(slot1),
        })
        .unwrap();
    let not_your_turn = ProtocolError::Room(RoomError::Rules(RuleError::NotYourTurn(Seat(1))));
    assert_eq!(report.sequencer, not_your_turn);
    assert_eq!(report.peers.len(), 3);
    assert!(report.peers.values().all(|e| *e == not_your_turn));
    // Playing a card the seat does not hold, and undecodable bytes.
    for action in [ace(slot1), vec![0xff, 0xff]] {
        let report = sim
            .inject(Fault::IllegalAction {
                seat: Seat(0),
                action,
            })
            .unwrap();
        assert!(matches!(
            report.sequencer,
            ProtocolError::Room(RoomError::Rules(_))
        ));
    }
    // Tampered payload, forged signer, corrupt signature.
    for fault in [
        Fault::TamperedPayload {
            seat: Seat(0),
            input: lead(slot0, Rank::Two),
            replacement: Box::new(lead(slot0, Rank::Three)),
        },
        Fault::ForgedSigner {
            seat: Seat(0),
            impostor: Seat(1),
            input: lead(slot0, Rank::Two),
        },
        Fault::CorruptSignature {
            seat: Seat(0),
            input: lead(slot0, Rank::Two),
        },
    ] {
        let report = sim.inject(fault).unwrap();
        assert_eq!(report.sequencer, bad_sig);
        assert!(report.peers.values().all(|e| *e == bad_sig));
    }
    // A dealer report with no task pending.
    let report = sim
        .inject(Fault::DealerReport {
            seat: Seat(1),
            cards: Revealed::new(),
        })
        .unwrap();
    assert_eq!(
        report.sequencer,
        ProtocolError::Room(RoomError::NoDealerTask)
    );

    // Leave a reveal pending: seat 0 leads, seat 1 challenges, the dealer has not run.
    sim.sequence(Seat(0), &lead(slot0, Rank::Two)).unwrap();
    let challenge = RoomInput::Act(BluffAction::Challenge.to_bytes().unwrap());
    sim.sequence(Seat(1), &challenge).unwrap();
    // Leaking seat 2's private card, or reporting it instead of the challenged one, is a
    // mismatch. (The values are not checked: the M1 test dealer is trusted.)
    let card = |slot| DeckSpec::SINGLE.card_at(slot).unwrap();
    for cards in [
        [(slot0, card(slot0)), (slot2, card(slot2))]
            .into_iter()
            .collect::<Revealed>(),
        [(slot2, card(slot2))].into_iter().collect(),
    ] {
        let report = sim
            .inject(Fault::DealerReport {
                seat: Seat(0),
                cards,
            })
            .unwrap();
        assert_eq!(
            report.sequencer,
            ProtocolError::Room(RoomError::RevealMismatch)
        );
    }
    // A dropped seat may not report for the dealer.
    sim.drop_peer(Seat(2)).unwrap();
    let report = sim
        .inject(Fault::DealerReport {
            seat: Seat(2),
            cards: [(slot0, card(slot0))].into_iter().collect(),
        })
        .unwrap();
    assert!(matches!(
        report.sequencer,
        ProtocolError::NotAuthorized { seat: Seat(2), .. }
    ));
    assert_eq!(report.peers.len(), 2);

    // The honest game goes on after every fault.
    sim.rejoin(Seat(2)).unwrap();
    let v = bluff::view(&sim, Seat(0)).unwrap();
    assert_eq!(v.last_challenge.unwrap().challenger, Seat(1));
    bluff::play(&mut sim, &mut BluffBot::new(21, 1), MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

#[test]
fn a_dropped_peer_rejoins_by_replaying_the_log() {
    let mut sim = sim(3, 1, 31);
    let mut bot = BluffBot::new(31, 1);
    moves(&mut sim, &mut bot, 12);
    let hand_before = sim.peer(Seat(1)).unwrap().hand().clone();
    sim.drop_peer(Seat(1)).unwrap();
    assert!(sim.peer(Seat(1)).unwrap().replica().is_none());
    assert!(matches!(
        sim.replica().unwrap().room().phase(),
        Phase::Paused { .. }
    ));
    // Nobody can act while the room is paused: the seat's own session will not sign it.
    let turn = bluff::view(&sim, Seat(0)).unwrap().turn.unwrap();
    if turn != Seat(1) {
        assert!(matches!(
            bluff::act(&mut sim, turn, &BluffAction::Pass),
            Err(SimError::Session {
                error: SessionError::Rejected(_),
                ..
            })
        ));
    }
    sim.rejoin(Seat(1)).unwrap();
    assert_eq!(sim.peer(Seat(1)).unwrap().hand(), &hand_before);
    assert_eq!(*sim.replica().unwrap().room().phase(), Phase::Playing);
    bluff::play(&mut sim, &mut bot, MAX_MOVES).unwrap();
    assert_game_over(&sim);
    assert_eq!(sim.checkpoints()[0].sigs.len(), 3);
}

#[test]
fn the_host_drops_and_hands_over() {
    let mut sim = sim(3, 1, 41);
    let mut bot = BluffBot::new(41, 1);
    moves(&mut sim, &mut bot, 5);
    sim.drop_peer(Seat(0)).unwrap();
    assert_eq!(sim.sequencer(), Seat(1));
    assert_eq!(sim.replica().unwrap().room().host(), Some(Seat(1)));
    sim.rejoin(Seat(0)).unwrap();
    assert_eq!(sim.replica().unwrap().room().host(), Some(Seat(1)));
    bluff::play(&mut sim, &mut bot, MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

#[test]
fn a_timeout_aborts_the_hand_and_the_next_hand_is_redealt() {
    let mut sim = sim(3, 1, 51);
    let mut bot = BluffBot::new(51, 1);
    moves(&mut sim, &mut bot, 6);
    sim.drop_peer(Seat(2)).unwrap();
    sim.advance(Duration::from_secs(60));
    sim.timeout(Seat(2)).unwrap();
    let room = sim.replica().unwrap().room();
    assert_eq!(*room.phase(), Phase::HandAborted);
    assert!(room.removed().contains(Seat(2)));
    // The abort is a hand end: checkpointed by the two remaining seats.
    assert_eq!(sim.checkpoints().len(), 1);
    assert_eq!(sim.checkpoints()[0].sigs.len(), 2);
    sim.next_hand().unwrap();
    assert_eq!(sim.replica().unwrap().room().hand_number(), 2);
    let stats = sim.network().stats();
    assert_eq!(stats.private, 104 + stats.released);
    assert_eq!(sim.peer(Seat(0)).unwrap().hand().len(), 26);
    bluff::play(&mut sim, &mut bot, MAX_MOVES).unwrap();
    assert_game_over(&sim);
    assert_eq!(sim.checkpoints().len(), 2);
}

/// The hand's dealer transcript checked from `sim`'s log alone, as a spectator would.
fn public_hand(sim: &Sim, hand: u32) -> HandVerifier {
    let replica = sim.replica().unwrap();
    let setup = HandSetup::for_room(replica.room()).unwrap().unwrap();
    let mut public = HandVerifier::new(replica.room_id().0, setup);
    for (from, body) in replica.dealer_messages(hand).unwrap() {
        public.receive(from, &DealerMsg { hand, body }).unwrap();
    }
    public
}

/// Every seat's dealer holds the joint key, initial deck and fully shuffled deck that a
/// spectator rebuilds from the log, and the same decryption shares.
fn assert_dealers_agree(sim: &Sim, seats: u8, hand: u32) {
    let public = public_hand(sim, hand);
    assert!(public.is_shuffled());
    for s in 0..seats {
        let dealer = sim.peer(Seat(s)).unwrap().dealer().unwrap();
        assert_eq!(dealer.hand(), Some(hand));
        assert_eq!(dealer.joint_key(), public.joint_key(), "seat {s}");
        assert_eq!(dealer.initial_deck(), public.initial_deck(), "seat {s}");
        assert_eq!(dealer.deck(), public.deck(), "seat {s}");
        let verifier = dealer.verifier().unwrap();
        assert!(verifier.is_shuffled());
        for slot in public.shared_slots() {
            assert_eq!(
                verifier.sharers(slot),
                public.sharers(slot),
                "seat {s}, {slot}"
            );
        }
    }
}

/// Cards reached only their owners: no private packet crossed the network; each peer holds
/// the round-robin slots of the deal (from its own dealer), all hands together are exactly
/// the deck, and nobody can open a held card from the logged shares, which lack exactly the
/// owner's.
fn assert_private_cards(sim: &Sim, seats: u8, decks: u8) {
    assert_eq!(sim.network().stats().private, 0);
    let public = public_hand(sim, 1);
    let all = SeatSet::first_n(seats);
    let mut cards = Vec::new();
    for s in 0..seats {
        let seat = Seat(s);
        let hand = sim.peer(seat).unwrap().hand();
        for (slot, card) in hand.iter() {
            assert_eq!(slot.index() % u16::from(seats), u16::from(s));
            let others: SeatSet = all.iter().filter(|&o| o != seat).collect();
            assert_eq!(public.sharers(slot), others, "{slot}");
            assert!(matches!(
                public.open(slot),
                Err(OpenError::MissingShares { seats, .. }) if seats == [seat].into_iter().collect()
            ));
            cards.push(card);
        }
    }
    cards.sort();
    let mut deck = DeckSpec::standard(decks).unwrap().cards();
    deck.sort();
    assert_eq!(cards, deck);
}

/// Every `DealerDone` of hand `hand` holds the cards its logged decryption shares open to.
fn assert_reports_match_shares(sim: &Sim, hand: u32) -> usize {
    let public = public_hand(sim, hand);
    let mut reports = 0;
    let mut in_hand = false;
    for entry in sim.replica().unwrap().log().entries() {
        let env = SignedEnvelope::from_entry(entry).unwrap();
        match RoomInput::from_bytes(&env.payload).unwrap() {
            RoomInput::Dealer { hand: h, .. } => in_hand = h == hand,
            RoomInput::DealerDone(cards) if in_hand => {
                for (slot, card) in cards.iter() {
                    assert_eq!(public.open(slot), Ok(card), "{slot}");
                }
                reports += 1;
            }
            _ => {}
        }
    }
    reports
}

fn senders(sim: &Sim, hand: u32) -> Vec<Seat> {
    sim.replica()
        .unwrap()
        .dealer_messages(hand)
        .unwrap()
        .into_iter()
        .map(|(s, _)| s)
        .collect()
}

#[test]
fn mental_dealing_runs_through_the_log_and_cards_reach_only_their_owners() {
    let mut handed_over = 0;
    for (seats, decks, seed) in [(2, 1, 61), (4, 2, 62), (10, 1, 64)] {
        let mut sim = mental_sim(seats, decks, seed);
        // Each seat published one key share, then each seat one shuffle, in seat order,
        // then one batch of decryption shares for the deal.
        let order: Vec<Seat> = (0..seats)
            .chain(0..seats)
            .chain(0..seats)
            .map(Seat)
            .collect();
        assert_eq!(senders(&sim, 1), order);
        assert_dealers_agree(&sim, seats, 1);
        let dealer = sim.peer(Seat(0)).unwrap().dealer().unwrap();
        assert_eq!(dealer.deck().unwrap().len(), 52 * usize::from(decks));
        assert_ne!(dealer.deck(), dealer.initial_deck());
        assert_eq!(dealer.task(), None);
        assert_private_cards(&sim, seats, decks);

        let summary = bluff::play(&mut sim, &mut BluffBot::new(seed, decks), MAX_MOVES).unwrap();
        assert_game_over(&sim);
        assert_eq!(sim.network().stats().private, 0);
        // The deal and every challenge's reveal, each checked by every peer and again here
        // from the log alone.
        let reports = sim
            .replica()
            .unwrap()
            .log()
            .entries()
            .iter()
            .filter(|e| {
                let env = SignedEnvelope::from_entry(e).unwrap();
                matches!(
                    RoomInput::from_bytes(&env.payload).unwrap(),
                    RoomInput::DealerDone(_)
                )
            })
            .count();
        assert!(summary.challenges > 0 && reports > 1);
        assert_eq!(assert_reports_match_shares(&sim, 1), reports);
        handed_over += assert_held_cards_stay_private(&sim, seats);
        assert_dealers_agree(&sim, seats, 1);
        let msgs = sim.replica().unwrap().dealer_messages(1).unwrap();
        let cps = sim.checkpoints();
        assert_eq!(cps.len(), 1);
        assert_eq!(cps[0].sigs.len(), usize::from(seats));
        // A late joiner replays the same dealer transcript (the checkpoint covers it).
        let replica = sim.replica().unwrap();
        let plugin = Bluff::plugin();
        let late = Replica::replay(
            replica.genesis().clone(),
            replica.log().entries(),
            &[&plugin],
        )
        .unwrap();
        assert_eq!(late.dealer_messages(1).unwrap(), msgs);
        assert_eq!(late.log().head(), replica.log().head());
    }
    assert!(handed_over > 0, "no pile was handed over");
}

/// Every card a seat holds that was not shown in a challenge is in its own private hand and
/// cannot be opened from the log: a dealt card lacks its owner's share, a card picked up
/// face down lacks only its holder's share of the handed-over ciphertext. Returns how many
/// held cards were handed over.
fn assert_held_cards_stay_private(sim: &Sim, seats: u8) -> usize {
    let public = public_hand(sim, 1);
    let mut handed_over = 0;
    for s in 0..seats {
        let seat = Seat(s);
        let view = bluff::view(sim, seat).unwrap();
        let own = sim.peer(seat).unwrap().hand();
        let known = &view.known_held[&seat];
        for (slot, card) in view
            .hand
            .iter()
            .filter(|(slot, _)| !known.contains_key(slot))
        {
            assert_eq!(own.get(*slot), Some(*card), "{slot}");
            if let Some(holder) = public.holder(*slot) {
                assert_eq!(holder, seat, "{slot}");
                handed_over += 1;
            }
            assert!(matches!(
                public.open(*slot),
                Err(OpenError::MissingShares { seats, .. }) if seats == [seat].into_iter().collect()
            ));
        }
    }
    handed_over
}

/// The rounds of every logged shuffle of hand `hand`, in log order.
fn logged_rounds(sim: &Sim, hand: u32) -> Vec<u16> {
    sim.replica()
        .unwrap()
        .dealer_messages(hand)
        .unwrap()
        .into_iter()
        .filter_map(|(from, body)| {
            match MentalMsg::from_dealer_msg(from, &DealerMsg { hand, body }).unwrap() {
                MentalMsg::Shuffle(s) => {
                    let ShuffleProof::CutAndChoose(p) = s.proof;
                    Some(p.rounds)
                }
                _ => None,
            }
        })
        .collect()
}

fn assert_every_dealer_uses(sim: &Sim, seats: u8, rounds: ShuffleRounds) {
    for s in 0..seats {
        let peer = sim.peer(Seat(s)).unwrap();
        assert_eq!(
            peer.replica().unwrap().room().shuffle_rounds(),
            Some(rounds)
        );
        let verifier = peer.dealer().unwrap().verifier().unwrap();
        assert_eq!(verifier.setup().shuffle_rounds, rounds, "seat {s}");
        assert_eq!(verifier.proof_config(), rounds.into(), "seat {s}");
    }
}

#[test]
fn shuffle_rounds_come_from_the_room_and_reach_every_dealer() {
    // Bluff's default: the 40-round floor.
    let sim = mental_sim(3, 1, 31);
    assert_eq!(logged_rounds(&sim, 1), [40, 40, 40]);
    assert_every_dealer_uses(&sim, 3, ShuffleRounds::MIN);

    // The host overrides it in the lobby; nobody else may.
    let mut sim = configure(3, 1, 31, true);
    let rounds = ShuffleRounds::new(44).unwrap();
    let mut settings = sim.replica().unwrap().room().settings().clone();
    settings.shuffle_rounds = Some(rounds);
    let set = RoomInput::SetSettings(settings);
    assert!(matches!(
        sim.sequence(Seat(1), &set),
        Err(SimError::Rejected {
            error: ProtocolError::Room(RoomError::NotHost(Seat(1))),
            ..
        })
    ));
    sim.sequence(Seat(0), &set).unwrap();
    sim.start().unwrap();
    assert_eq!(logged_rounds(&sim, 1), [44, 44, 44]);
    assert_every_dealer_uses(&sim, 3, rounds);
    assert_dealers_agree(&sim, 3, 1);
    // Fixed once the game has started.
    assert!(matches!(
        sim.sequence(Seat(0), &set),
        Err(SimError::Rejected {
            error: ProtocolError::Room(RoomError::InvalidTransition { .. }),
            ..
        })
    ));
    bluff::play(&mut sim, &mut BluffBot::new(31, 1), MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

#[test]
fn mental_games_are_reproducible() {
    let run = |seed: u64| {
        let mut sim = mental_sim(3, 1, seed);
        bluff::play(&mut sim, &mut BluffBot::new(seed, 1), MAX_MOVES).unwrap();
        let joint = sim
            .peer(Seat(1))
            .unwrap()
            .dealer()
            .unwrap()
            .joint_key()
            .cloned();
        (sim.replica().unwrap().log().head(), joint)
    };
    assert_eq!(run(71), run(71));
    assert_ne!(run(71).1, run(72).1);
    // Mental key setup adds entries, so the log differs from the same game without it.
    let mut plain = sim(3, 1, 71);
    bluff::play(&mut plain, &mut BluffBot::new(71, 1), MAX_MOVES).unwrap();
    assert_ne!(plain.replica().unwrap().log().head(), run(71).0);
}

#[test]
fn mental_key_setup_survives_drops_rejoins_and_a_new_hand() {
    let mut sim = mental_sim(3, 1, 81);
    let mut bot = BluffBot::new(81, 1);
    moves(&mut sim, &mut bot, 5);
    // The host drops and rejoins: its dealer keeps the hand's keys.
    let before = sim
        .peer(Seat(0))
        .unwrap()
        .dealer()
        .unwrap()
        .joint_key()
        .cloned();
    sim.drop_peer(Seat(0)).unwrap();
    sim.rejoin(Seat(0)).unwrap();
    assert_eq!(
        sim.peer(Seat(0))
            .unwrap()
            .dealer()
            .unwrap()
            .joint_key()
            .cloned(),
        before
    );
    assert_dealers_agree(&sim, 3, 1);

    // Seat 2 times out: hand 2 runs key setup among the two remaining seats.
    sim.drop_peer(Seat(2)).unwrap();
    sim.advance(Duration::from_secs(60));
    sim.timeout(Seat(2)).unwrap();
    sim.next_hand().unwrap();
    assert_eq!(sim.replica().unwrap().room().hand_number(), 2);
    assert_eq!(
        senders(&sim, 2),
        [Seat(0), Seat(1), Seat(0), Seat(1), Seat(0), Seat(1)]
    );
    assert_dealers_agree(&sim, 2, 2);
    let public = public_hand(&sim, 2);
    assert_eq!(
        public.joint_key().unwrap().seats(),
        [Seat(0), Seat(1)].into_iter().collect()
    );
    // The removed seat's dealer never joined hand 2.
    assert_eq!(sim.peer(Seat(2)).unwrap().dealer().unwrap().hand(), Some(1));
    bluff::play(&mut sim, &mut bot, MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

/// The public dealer state `seat`'s session keeps for a hand its dealer is not in.
fn public_state(sim: &Sim, seat: u8) -> HandVerifier {
    let session = sim.peer(Seat(seat)).unwrap().session();
    session.public_verifier().unwrap().clone()
}

#[test]
fn a_late_joiner_checks_the_hand_publicly_and_plays_from_the_next_hand() {
    let mut sim = mental_sim(3, 1, 101);
    // Seat 3 joins mid-hand: pending, no dealer state of its own for hand 1, but its
    // session rebuilt the hand's public dealer state from the log.
    sim.join(Seat(3)).unwrap();
    let room = sim.replica().unwrap().room();
    assert!(room.pending().contains(Seat(3)) && !room.seats().contains(Seat(3)));
    let late = sim.peer(Seat(3)).unwrap();
    assert_eq!(late.dealer().unwrap().hand(), None);
    assert!(late.hand().is_empty() && late.outbox().is_empty());
    let public = public_state(&sim, 3);
    assert!(public.is_shuffled());
    assert_eq!(public.joint_key(), public_hand(&sim, 1).joint_key());

    // A lie and a challenge: the reveal's shares and `DealerDone` reach the pending seat,
    // which checks them with its public state (else agreement would break here).
    let (&slot, &card) = bluff::view(&sim, Seat(0))
        .unwrap()
        .hand
        .iter()
        .next()
        .unwrap();
    let lie = Rank::ALL.into_iter().find(|&r| r != card.rank).unwrap();
    sim.sequence(Seat(0), &lead(slot, lie)).unwrap();
    bluff::act(&mut sim, Seat(1), &BluffAction::Challenge).unwrap();
    assert_eq!(public_state(&sim, 3).open(slot), Ok(card));
    let shown = bluff::view(&sim, Seat(3)).unwrap().last_challenge.unwrap();
    assert!(!shown.truthful);
    // A false report is rejected by the pending seat too.
    let report = sim
        .inject(Fault::DealerReport {
            seat: Seat(0),
            cards: Revealed::new(),
        })
        .unwrap();
    assert!(report.peers.contains_key(&Seat(3)));

    // Seat 2 sends a bad dealer message and is kicked with it as evidence; it is
    // disconnected and may not come back. The pending seat checked the evidence too but is
    // no voter, so only seats 0 and 1 sign.
    sim.inject(Fault::DealerMessage {
        seat: Seat(2),
        hand: 1,
        body: vec![0xff],
    })
    .unwrap();
    let motion = sim.kick(Seat(2)).unwrap();
    assert!(matches!(
        motion.body.reason,
        KickReason::BadDealerMessage(_)
    ));
    assert_eq!(
        motion.sigs.keys().copied().collect::<SeatSet>(),
        SeatSet::first_n(2)
    );
    let room = sim.replica().unwrap().room();
    assert_eq!(*room.phase(), Phase::HandAborted);
    assert!(room.removed().contains(Seat(2)));
    assert_eq!(sim.checkpoints().len(), 1);
    assert!(sim.peer(Seat(2)).unwrap().replica().is_none());
    assert!(!sim.network().connected().contains(Seat(2)));
    assert_eq!(
        sim.rejoin(Seat(2)).unwrap_err(),
        SimError::Rejected {
            seat: Seat(2),
            error: ProtocolError::Room(RoomError::Removed(Seat(2)))
        }
    );
    assert!(sim.peer(Seat(2)).unwrap().replica().is_none());

    // Hand 2 seats the pending seat: key setup, shuffles and the deal among {0, 1, 3}.
    sim.next_hand().unwrap();
    let room = sim.replica().unwrap().room();
    let seats: SeatSet = [Seat(0), Seat(1), Seat(3)].into_iter().collect();
    assert_eq!((room.hand_number(), room.seats()), (2, &seats));
    let order: Vec<Seat> = (0..3).flat_map(|_| seats.iter()).collect();
    assert_eq!(senders(&sim, 2), order);
    let public = public_hand(&sim, 2);
    assert_eq!(public.joint_key().unwrap().seats(), seats);
    let joiner = sim.peer(Seat(3)).unwrap();
    assert_eq!(joiner.dealer().unwrap().hand(), Some(2));
    assert_eq!(joiner.dealer().unwrap().joint_key(), public.joint_key());
    assert!(joiner.session().public_verifier().is_none());
    // Cards reached only their owners, and together they are the deck.
    assert_eq!(sim.network().stats().private, 0);
    let mut cards = Vec::new();
    for seat in seats.iter() {
        let peer = sim.peer(seat).unwrap();
        assert_eq!(peer.session().hand_number(), 2);
        assert!(!peer.hand().is_empty());
        for (slot, card) in peer.hand().iter() {
            assert!(matches!(
                public.open(slot),
                Err(OpenError::MissingShares { seats, .. }) if seats == [seat].into_iter().collect()
            ));
            cards.push(card);
        }
    }
    cards.sort();
    let mut deck = DeckSpec::standard(1).unwrap().cards();
    deck.sort();
    assert_eq!(cards, deck);
    // The kicked seat is gone: its dealer and cards stay on hand 1.
    let kicked = sim.peer(Seat(2)).unwrap();
    assert_eq!(kicked.dealer().unwrap().hand(), Some(1));
    assert_eq!(kicked.session().hand_number(), 1);

    let summary = bluff::play(&mut sim, &mut BluffBot::new(101, 1), MAX_MOVES).unwrap();
    assert_game_over(&sim);
    // Every report of hand 2 (the deal and each challenge's reveal) opens to its logged
    // shares.
    assert!(summary.challenges > 0);
    assert!(assert_reports_match_shares(&sim, 2) > 1);
    let cps = sim.checkpoints();
    assert_eq!(cps.len(), 2);
    assert_eq!(cps[1].sigs.keys().copied().collect::<SeatSet>(), seats);
}

#[test]
fn bad_dealer_messages_are_rejected_by_everyone() {
    let mut sim = mental_sim(3, 1, 91);
    let logged = sim.replica().unwrap().dealer_messages(1).unwrap();
    let share1 = logged[1].1.clone();
    let rejected = |sim: &mut Sim, seat: u8, hand: u32, body: Vec<u8>| {
        let report = sim
            .inject(Fault::DealerMessage {
                seat: Seat(seat),
                hand,
                body,
            })
            .unwrap();
        assert_eq!(report.peers.len(), 3);
        assert!(report.peers.values().all(|e| *e == report.sequencer));
        report.sequencer
    };
    let dealer_error = |seat: u8, reason: &str| ProtocolError::Dealer {
        seat: Seat(seat),
        reason: reason.into(),
    };

    // A corrupted share (accepted shares are final, so a changed one conflicts), seat 1's
    // share replayed by seat 2, and an undecodable body.
    let mut flipped = share1.clone();
    flipped[40] ^= 1;
    assert_eq!(
        rejected(&mut sim, 1, 1, flipped),
        dealer_error(
            1,
            "invalid dealer message from seat 1: proof of knowledge does not verify"
        )
    );
    assert_eq!(
        rejected(&mut sim, 2, 1, share1.clone()),
        dealer_error(
            2,
            "invalid dealer message from seat 2: proof of knowledge does not verify"
        )
    );
    assert!(matches!(
        rejected(&mut sim, 0, 1, vec![9, 9]),
        ProtocolError::Dealer { seat: Seat(0), .. }
    ));
    // Equivocation: a second, well-formed share from seat 1 for the same hand.
    let mut twin = MentalDealer::new(Seat(1), sim.replica().unwrap().room_id().0, [7; 32]);
    let setup = HandSetup::for_room(sim.replica().unwrap().room())
        .unwrap()
        .unwrap();
    let out = twin.handle(DealerInput::Shuffle(setup)).unwrap();
    let [DealerOutput::Send(second)] = out.as_slice() else {
        panic!("expected one Send, got {out:?}");
    };
    let second = second.clone();
    assert_eq!(
        rejected(&mut sim, 1, 1, second.body),
        dealer_error(
            1,
            "invalid dealer message from seat 1: conflicting key share"
        )
    );
    // Another hand is refused by the protocol before any dealer sees it.
    assert_eq!(
        rejected(&mut sim, 1, 2, share1.clone()),
        ProtocolError::DealerHand {
            expected: 1,
            got: 2
        }
    );
    // An identical resend is harmless: logged, nothing else changes.
    let state = sim.agreement().unwrap();
    sim.sequence(
        Seat(1),
        &RoomInput::Dealer {
            hand: 1,
            body: share1,
        },
    )
    .unwrap();
    assert_eq!(sim.agreement().unwrap(), state);
    assert_dealers_agree(&sim, 3, 1);
    bluff::play(&mut sim, &mut BluffBot::new(91, 1), MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

fn shuffle_of(msg: &DealerMsg) -> ShuffleMsg {
    match MentalMsg::from_dealer_msg(Seat(0), msg).unwrap() {
        MentalMsg::Shuffle(shuffle) => shuffle,
        _ => panic!("not a shuffle"),
    }
}

#[test]
fn bad_shuffles_are_rejected_by_everyone() {
    // Seat 1 holds its shuffle back, so the faults arrive while it is due.
    let mut sim = configure(3, 1, 95, true);
    sim.hold_dealer(Seat(1), true).unwrap();
    sim.start().unwrap();
    let logged = sim.replica().unwrap().dealer_messages(1).unwrap();
    assert_eq!(senders(&sim, 1), [Seat(0), Seat(1), Seat(2), Seat(0)]);
    let pending = sim.peer(Seat(1)).unwrap().outbox().to_vec();
    let [pending] = pending.as_slice() else {
        panic!("seat 1's shuffle is due, got {pending:?}");
    };
    let honest = shuffle_of(pending);
    let shuffle0 = shuffle_of(&DealerMsg {
        hand: 1,
        body: logged[3].1.clone(),
    });
    let initial = sim
        .peer(Seat(2))
        .unwrap()
        .dealer()
        .unwrap()
        .initial_deck()
        .unwrap()
        .commitment();
    let with = |change: &dyn Fn(&mut ShuffleMsg)| {
        let mut s = honest.clone();
        change(&mut s);
        MentalMsg::Shuffle(s)
            .to_dealer_msg(Seat(1), 1)
            .unwrap()
            .body
    };
    let proof = |change: &dyn Fn(&mut Vec<Opening>, &mut u16)| {
        with(&|s| {
            let ShuffleProof::CutAndChoose(p) = &mut s.proof;
            change(&mut p.openings, &mut p.rounds);
        })
    };
    let mut bad_point = pending.body.clone();
    // Tag, input commitment, output length, then the first ciphertext's c1.
    bad_point[34..66].copy_from_slice(&[0xff; 32]);
    let cases: Vec<(u8, Vec<u8>, &str)> = vec![
        // Tampered ciphertexts: two cards swapped, one card duplicated, one slot carried over
        // from the input deck.
        (
            1,
            with(&|s| s.output.swap(0, 1)),
            "shuffle proof does not verify",
        ),
        (
            1,
            with(&|s| s.output[3] = s.output[4]),
            "shuffle proof does not verify",
        ),
        (
            1,
            with(&|s| s.output[0] = shuffle0.output[0]),
            "shuffle proof does not verify",
        ),
        (1, bad_point, "undecodable message"),
        (
            1,
            with(&|s| {
                s.output.pop();
            }),
            "output deck has 51 cards, expected 52",
        ),
        // Invalid proofs: a forged seed, rounds out of order, the wrong round count.
        (
            1,
            proof(&|openings, _| {
                if let Some(Opening::Seed(seed)) =
                    openings.iter_mut().find(|o| matches!(o, Opening::Seed(_)))
                {
                    seed[0] ^= 1;
                }
            }),
            "shuffle proof does not verify",
        ),
        (
            1,
            proof(&|openings, _| openings.reverse()),
            "shuffle proof does not verify",
        ),
        (
            1,
            proof(&|_, rounds| *rounds = DEFAULT_ROUNDS),
            "proof has 80 rounds, the room uses 40",
        ),
        // Wrong input: the initial deck instead of seat 0's output.
        (1, with(&|s| s.input = initial), "shuffle of another deck"),
        // Wrong turn order: seat 2 jumps the queue; seat 0 shuffles twice.
        (2, pending.body.clone(), "shuffle out of turn"),
        (0, pending.body.clone(), "conflicting shuffle"),
    ];
    for (seat, body, reason) in cases {
        let report = sim
            .inject(Fault::DealerMessage {
                seat: Seat(seat),
                hand: 1,
                body,
            })
            .unwrap();
        let expected = ProtocolError::Dealer {
            seat: Seat(seat),
            reason: format!("invalid dealer message from seat {seat}: {reason}"),
        };
        assert_eq!(report.sequencer, expected, "{reason}");
        assert_eq!(report.peers.len(), 3);
        assert_eq!(report.peers[&Seat(0)], expected, "{reason}");
        assert_eq!(report.peers[&Seat(2)], expected, "{reason}");
        // Seat 1's dealer already applied its own shuffle when it made it, so it is a step
        // ahead of the log and may name another reason; it still rejects.
        assert!(matches!(
            report.peers[&Seat(1)],
            ProtocolError::Dealer { .. }
        ));
    }
    assert_eq!(senders(&sim, 1).len(), 4);

    // Seat 1 drops while its shuffle is due and comes back; then it publishes the shuffle
    // and seat 2 follows.
    sim.drop_peer(Seat(1)).unwrap();
    sim.rejoin(Seat(1)).unwrap();
    assert_eq!(senders(&sim, 1).len(), 4);
    sim.hold_dealer(Seat(1), false).unwrap();
    sim.run_dealer().unwrap();
    let order: Vec<Seat> = (0..3).cycle().take(9).map(Seat).collect();
    assert_eq!(senders(&sim, 1), order);
    assert_dealers_agree(&sim, 3, 1);
    bluff::play(&mut sim, &mut BluffBot::new(95, 1), MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

fn try_shares(body: &[u8]) -> Option<SharesMsg> {
    let msg = DealerMsg {
        hand: 1,
        body: body.to_vec(),
    };
    match MentalMsg::from_dealer_msg(Seat(0), &msg) {
        Ok(MentalMsg::Shares(shares)) => Some(shares),
        _ => None,
    }
}

fn shares_of(body: &[u8]) -> SharesMsg {
    try_shares(body).expect("not shares")
}

fn shares_body(shares: Vec<DecryptionShare>) -> Vec<u8> {
    MentalMsg::Shares(SharesMsg { shares })
        .to_dealer_msg(Seat(0), 1)
        .unwrap()
        .body
}

#[test]
fn bad_shares_and_false_reports_are_rejected_by_everyone() {
    let mut sim = mental_sim(3, 1, 97);
    // Seat 0 lies and seat 1 challenges rightly, so seat 1 leads next.
    let hand0 = bluff::view(&sim, Seat(0)).unwrap().hand;
    let (&slot0, card0) = hand0.iter().next().unwrap();
    let lie = Rank::ALL.into_iter().find(|&r| r != card0.rank).unwrap();
    sim.sequence(Seat(0), &lead(slot0, lie)).unwrap();
    bluff::act(&mut sim, Seat(1), &BluffAction::Challenge).unwrap();
    let hand1 = bluff::view(&sim, Seat(1)).unwrap().hand;
    let (&slot1, &card1) = hand1.iter().find(|(s, _)| s.index() % 3 == 1).unwrap();
    // Seat 1 leads and seat 2 challenges, without running the dealer: the reveal of seat
    // 1's card is pending and seat 1's share of it is queued, not logged.
    sim.sequence(Seat(1), &lead(slot1, card1.rank)).unwrap();
    let challenge = RoomInput::Act(BluffAction::Challenge.to_bytes().unwrap());
    sim.sequence(Seat(2), &challenge).unwrap();
    let room = sim.replica().unwrap().room();
    assert_eq!(room.dealer_task(), Some(&DealerTask::Reveal(vec![slot1])));
    let queued = sim.peer(Seat(1)).unwrap().outbox().to_vec();
    let [queued] = queued.as_slice() else {
        panic!("seat 1's share is due, got {queued:?}");
    };
    let honest = shares_of(&queued.body).shares[0].clone();
    assert_eq!(honest.slot, slot1);

    let inject = |sim: &mut Sim, fault: Fault| {
        let report = sim.inject(fault).unwrap();
        assert_eq!(report.peers.len(), 3);
        report
    };
    let invalid = |reason: &str| ProtocolError::Dealer {
        seat: Seat(1),
        reason: format!("invalid dealer message from seat 1: {reason}"),
    };

    // A report before the owner's share is logged, even with the right card.
    let early = [(slot1, card1)].into_iter().collect::<Revealed>();
    let report = inject(
        &mut sim,
        Fault::DealerReport {
            seat: Seat(0),
            cards: early.clone(),
        },
    );
    let not_dealt = ProtocolError::Dealer {
        seat: Seat(0),
        reason: format!("dealer report rejected: task not dealt yet: {slot1} lacks decryption shares from seat 1"),
    };
    assert_eq!(report.sequencer, not_dealt);
    assert_eq!(report.peers[&Seat(2)], not_dealt);
    assert_eq!(
        report.peers[&Seat(1)],
        ProtocolError::Dealer {
            seat: Seat(0),
            reason: "dealer report rejected: task not dealt yet: own decryption shares not logged"
                .into(),
        }
    );

    // Bad shares in seat 1's name. Seat 1's dealer already holds its own share, so it
    // rejects them too, possibly for another reason.
    let logged = sim.replica().unwrap().dealer_messages(1).unwrap();
    let seat2_deal = logged
        .iter()
        .rev()
        .find(|(s, b)| *s == Seat(2) && try_shares(b).is_some())
        .map(|(_, b)| b.clone())
        .unwrap();
    let mut tampered = honest.clone();
    tampered.proof.response[0] ^= 1;
    let cases: Vec<(Vec<u8>, String)> = vec![
        (
            shares_body(vec![tampered]),
            format!("{slot1}: decryption share proof does not verify"),
        ),
        (
            shares_body(vec![DecryptionShare {
                slot: SlotId(slot1.0 + 3),
                ..honest.clone()
            }]),
            format!(
                "{}: decryption share proof does not verify",
                SlotId(slot1.0 + 3)
            ),
        ),
        (
            shares_body(vec![honest.clone(), honest.clone()]),
            format!("{slot1} appears twice"),
        ),
        (
            shares_body(vec![DecryptionShare {
                slot: SlotId(52),
                ..honest.clone()
            }]),
            "slot 52 is not in the deck".into(),
        ),
        (shares_body(vec![]), "no decryption shares".into()),
        // Seat 2's deal shares replayed as seat 1's: seat 1 already shared slot 0.
        (seat2_deal, "conflicting decryption share for slot 0".into()),
    ];
    for (body, reason) in cases {
        let report = inject(
            &mut sim,
            Fault::DealerMessage {
                seat: Seat(1),
                hand: 1,
                body,
            },
        );
        assert_eq!(report.sequencer, invalid(&reason), "{reason}");
        assert_eq!(report.peers[&Seat(2)], invalid(&reason), "{reason}");
        assert!(matches!(
            report.peers[&Seat(1)],
            ProtocolError::Dealer { seat: Seat(1), .. }
        ));
    }

    // Seat 1's share is logged; a report with the wrong card is now caught by everyone
    // (the M1 limitation: the room alone cannot check card values).
    sim.flush_dealer().unwrap();
    let wrong = Rank::ALL.into_iter().find(|&r| r != card1.rank).unwrap();
    let wrong_card = cipher_cards_core::Card::new(wrong, card1.suit);
    let report = inject(
        &mut sim,
        Fault::DealerReport {
            seat: Seat(2),
            cards: [(slot1, wrong_card)].into_iter().collect(),
        },
    );
    let differ = ProtocolError::Dealer {
        seat: Seat(2),
        reason: "dealer report rejected: reported cards differ from the decryption shares".into(),
    };
    assert_eq!(report.sequencer, differ);
    assert!(report.peers.values().all(|e| *e == differ));

    // The honest report goes through and the game finishes.
    sim.run_dealer().unwrap();
    let v = bluff::view(&sim, Seat(0)).unwrap();
    assert_eq!(v.last_challenge.unwrap().shown.get(&slot1), Some(&card1));
    assert_dealers_agree(&sim, 3, 1);
    bluff::play(&mut sim, &mut BluffBot::new(97, 1), MAX_MOVES).unwrap();
    assert_game_over(&sim);
    assert_reports_match_shares(&sim, 1);
}

/// The largest table with the most cards: 10 seats, 104 cards, through a challenge, false
/// reports, a host handover and to the end of the game.
#[test]
fn mental_dealing_holds_at_a_full_table_with_two_decks() {
    let (seats, decks, seed) = (10, 2, 101);
    let mut sim = mental_sim(seats, decks, seed);
    let order: Vec<Seat> = (0..seats)
        .chain(0..seats)
        .chain(0..seats)
        .map(Seat)
        .collect();
    assert_eq!(senders(&sim, 1), order);
    assert_eq!(logged_rounds(&sim, 1), [40; 10]);
    assert_dealers_agree(&sim, seats, 1);
    assert_private_cards(&sim, seats, decks);

    // Seat 0 lies and seat 1 challenges; the reveal is pending and seat 0's share unlogged.
    let hand0 = bluff::view(&sim, Seat(0)).unwrap().hand;
    let (&slot0, &card0) = hand0.iter().next().unwrap();
    let lie = Rank::ALL.into_iter().find(|&r| r != card0.rank).unwrap();
    sim.sequence(Seat(0), &lead(slot0, lie)).unwrap();
    let challenge = RoomInput::Act(BluffAction::Challenge.to_bytes().unwrap());
    sim.sequence(Seat(1), &challenge).unwrap();
    let early = [(slot0, card0)].into_iter().collect::<Revealed>();
    let report = sim
        .inject(Fault::DealerReport {
            seat: Seat(3),
            cards: early,
        })
        .unwrap();
    assert_eq!(report.peers.len(), usize::from(seats));
    let rejected = |reason: String| ProtocolError::Dealer {
        seat: Seat(3),
        reason: format!("dealer report rejected: {reason}"),
    };
    for (seat, error) in &report.peers {
        let reason = if *seat == Seat(0) {
            "task not dealt yet: own decryption shares not logged".to_string()
        } else {
            format!("task not dealt yet: {slot0} lacks decryption shares from seat 0")
        };
        assert_eq!(*error, rejected(reason), "{seat}");
    }
    sim.flush_dealer().unwrap();
    let wrong = Rank::ALL.into_iter().find(|&r| r != card0.rank).unwrap();
    let report = sim
        .inject(Fault::DealerReport {
            seat: Seat(3),
            cards: [(slot0, cipher_cards_core::Card::new(wrong, card0.suit))]
                .into_iter()
                .collect(),
        })
        .unwrap();
    let differ = rejected("reported cards differ from the decryption shares".into());
    assert_eq!(report.sequencer, differ);
    assert!(report.peers.values().all(|e| *e == differ));
    sim.run_dealer().unwrap();
    for s in 0..seats {
        let outcome = bluff::view(&sim, Seat(s)).unwrap().last_challenge.unwrap();
        assert!(!outcome.truthful);
        assert_eq!(outcome.shown.get(&slot0), Some(&card0));
    }

    // The host drops: seat 1 takes over, and seat 0 rejoins with its hand and dealer.
    let mut bot = BluffBot::new(seed, decks);
    moves(&mut sim, &mut bot, 10);
    let hand = sim.peer(Seat(0)).unwrap().hand().clone();
    sim.drop_peer(Seat(0)).unwrap();
    assert_eq!(sim.sequencer(), Seat(1));
    sim.rejoin(Seat(0)).unwrap();
    assert_eq!(sim.peer(Seat(0)).unwrap().hand(), &hand);
    assert_dealers_agree(&sim, seats, 1);

    bluff::play(&mut sim, &mut bot, MAX_MOVES).unwrap();
    assert_game_over(&sim);
    assert_eq!(sim.network().stats().private, 0);
    assert!(assert_reports_match_shares(&sim, 1) > 2);
    let cps = sim.checkpoints();
    assert_eq!(cps.len(), 1);
    assert_eq!(cps[0].sigs.len(), usize::from(seats));
    let replica = sim.replica().unwrap();
    let plugin = Bluff::plugin();
    let late = Replica::replay(
        replica.genesis().clone(),
        replica.log().entries(),
        &[&plugin],
    )
    .unwrap();
    assert_eq!(late.log().head(), replica.log().head());
    assert_eq!(
        late.dealer_messages(1).unwrap(),
        replica.dealer_messages(1).unwrap()
    );
}

#[test]
fn a_peer_that_drops_during_a_reveal_catches_up_from_the_log() {
    let mut sim = mental_sim(3, 1, 99);
    let hand0 = bluff::view(&sim, Seat(0)).unwrap().hand;
    let (&slot0, card0) = hand0.iter().next().unwrap();
    // Seat 0 lies about its card and seat 1 challenges; the reveal is pending.
    let lie = Rank::ALL.into_iter().find(|&r| r != card0.rank).unwrap();
    sim.sequence(Seat(0), &lead(slot0, lie)).unwrap();
    let challenge = RoomInput::Act(BluffAction::Challenge.to_bytes().unwrap());
    sim.sequence(Seat(1), &challenge).unwrap();
    // Seat 2 drops; seat 0's share is logged while the room is paused.
    let hand2 = sim.peer(Seat(2)).unwrap().hand().clone();
    sim.drop_peer(Seat(2)).unwrap();
    sim.flush_dealer().unwrap();
    assert!(matches!(
        sim.replica().unwrap().room().phase(),
        Phase::Paused { .. }
    ));
    // Seat 2's dealer missed the share; it catches up from the log on rejoin, and the
    // reveal is reported once everyone is back.
    assert!(sim
        .peer(Seat(2))
        .unwrap()
        .dealer()
        .unwrap()
        .task()
        .is_some());
    sim.rejoin(Seat(2)).unwrap();
    assert_eq!(sim.peer(Seat(2)).unwrap().hand(), &hand2);
    assert_eq!(sim.peer(Seat(2)).unwrap().dealer().unwrap().task(), None);
    for s in 0..3 {
        let v = bluff::view(&sim, Seat(s)).unwrap();
        let outcome = v.last_challenge.unwrap();
        assert!(!outcome.truthful);
        assert_eq!(outcome.shown.get(&slot0), Some(card0));
    }
    assert_dealers_agree(&sim, 3, 1);
    bluff::play(&mut sim, &mut BluffBot::new(99, 1), MAX_MOVES).unwrap();
    assert_game_over(&sim);
    assert_reports_match_shares(&sim, 1);
}

/// A motion against `target` in the room's current hand, signed by `signers` (test keys).
fn motion(sim: &Sim, target: u8, reason: KickReason, signers: &[u8]) -> KickMotion {
    let replica = sim.replica().unwrap();
    let hand = replica.room().hand_number();
    let mut motion = KickMotion::kick(Seat(target), hand, reason);
    for &s in signers {
        motion
            .sign(&replica.room_id(), Seat(s), &test_key(s))
            .unwrap();
    }
    motion
}

/// Every peer must reject seat 0 submitting a [`motion`]; returns the common error.
fn kick_rejected(sim: &mut Sim, target: u8, reason: KickReason, signers: &[u8]) -> ProtocolError {
    let (seat, motion) = (0, motion(sim, target, reason, signers));
    let report = sim
        .inject(Fault::Kick {
            seat: Seat(seat),
            motion,
        })
        .unwrap();
    assert!(report.peers.values().all(|e| *e == report.sequencer));
    report.sequencer
}

fn refused<T>(result: Result<T, SimError>, target: u8) -> bool {
    matches!(
        result,
        Err(SimError::Session {
            error: SessionError::Refused { seat, .. },
            ..
        }) if seat == Seat(target)
    )
}

#[test]
fn a_seat_withholding_its_shuffle_is_kicked_after_the_deadline() {
    let mut sim = configure(3, 1, 107, true);
    sim.hold_dealer(Seat(1), true).unwrap();
    sim.start().unwrap();
    // Seat 3 joins and waits as a pending seat; it never votes on hand 1.
    sim.join(Seat(3)).unwrap();
    let waiting = |sim: &mut Sim, seat: u8| sim.dealer_wait(Seat(seat)).unwrap().unwrap();
    let wait = waiting(&mut sim, 0);
    let one = SeatSet::from_iter([Seat(1)]);
    assert_eq!((wait.hand, &wait.seats), (1, &one));
    assert_eq!(wait.deadline, Duration::from_secs(60));
    assert!(!wait.overdue());

    // Too early: nobody proposes, at the start or halfway.
    assert!(refused(sim.kick(Seat(1)), 1));
    sim.advance(Duration::from_secs(30));
    assert_eq!(waiting(&mut sim, 2).waited, Duration::from_secs(30));
    assert!(refused(sim.kick(Seat(1)), 1));
    // The target sees the same wait on itself, and the pending seat from its public state.
    assert_eq!(waiting(&mut sim, 1).seats, one);
    assert_eq!(waiting(&mut sim, 3).seats, one);
    sim.advance(Duration::from_secs(30));
    assert!(waiting(&mut sim, 0).overdue());

    // Voters are seats 0 and 2; one signature is short, and nobody else counts.
    let stall = || KickReason::Stall;
    assert_eq!(
        kick_rejected(&mut sim, 1, stall(), &[0]),
        ProtocolError::NoQuorum {
            signed: 1,
            needed: 2
        }
    );
    for extra in [1, 3, 9] {
        assert_eq!(
            kick_rejected(&mut sim, 1, stall(), &[0, 2, extra]),
            ProtocolError::NotEligible { seat: Seat(extra) },
            "signature of seat {extra}"
        );
    }

    let kicked = sim.kick(Seat(1)).unwrap();
    assert_eq!(kicked.body.reason, KickReason::Stall);
    assert_eq!(
        kicked.sigs.keys().copied().collect::<SeatSet>(),
        SeatSet::from_iter([Seat(0), Seat(2)])
    );
    let room = sim.replica().unwrap().room();
    assert_eq!(*room.phase(), Phase::HandAborted);
    assert!(room.removed().contains(Seat(1)));
    assert!(sim.dealer_wait(Seat(0)).unwrap().is_none());
    // The abort's checkpoint is signed by the voters only.
    let cp = sim.checkpoints().last().unwrap().clone();
    let voters = SeatSet::from_iter([Seat(0), Seat(2)]);
    assert_eq!(cp.sigs.keys().copied().collect::<SeatSet>(), voters);

    // Out for good: the kicked peer is disconnected and refused if it tries to rejoin.
    assert!(sim.peer(Seat(1)).unwrap().replica().is_none());
    assert!(matches!(
        sim.rejoin(Seat(1)),
        Err(SimError::Rejected {
            seat: Seat(1),
            error: ProtocolError::Room(RoomError::Removed(Seat(1)))
        })
    ));
    assert!(!sim.network().connected().contains(Seat(1)));
    // Whatever it signs is rejected, and its checkpoint and kick signatures are ignored
    // (never counted, never failing them); a spectator (no seat) cannot sign a move and
    // its signatures are refused.
    sim.next_hand().unwrap();
    let room = sim.replica().unwrap().room();
    let seats = SeatSet::from_iter([Seat(0), Seat(2), Seat(3)]);
    assert_eq!((room.hand_number(), room.seats()), (2, &seats));
    let challenge = BluffAction::Challenge.to_bytes().unwrap();
    for seat in [1, 9] {
        let report = sim
            .inject(Fault::IllegalAction {
                seat: Seat(seat),
                action: challenge.clone(),
            })
            .unwrap();
        let expected = if seat == 1 {
            ProtocolError::Room(RoomError::Removed(Seat(1)))
        } else {
            ProtocolError::UnknownSeat(Seat(9))
        };
        assert_eq!(report.sequencer, expected);
    }
    let report = sim
        .inject(Fault::DealerMessage {
            seat: Seat(1),
            hand: 2,
            body: vec![0],
        })
        .unwrap();
    assert_eq!(
        report.sequencer,
        ProtocolError::Room(RoomError::Removed(Seat(1)))
    );
    let replica = sim.replica().unwrap();
    let (keys, electorate) = (replica.keys().clone(), replica.electorate());
    assert_eq!(electorate.voters, seats);
    assert_eq!(electorate.ignored, one);
    let mut kicked_sig = cp.clone();
    let sig = kicked_sig.sign(Seat(1), &test_key(1)).unwrap();
    let mut added = cp.clone();
    added
        .add_signature(Seat(1), sig, &keys, &electorate)
        .unwrap();
    assert_eq!(added, cp, "dropped, not stored");
    assert_eq!(
        kicked_sig.check_quorum(&keys, &electorate, Quorum::Majority),
        Ok(())
    );
    let mut forged = cp.clone();
    let sig = forged.sign(Seat(9), &test_key(9)).unwrap();
    assert_eq!(
        cp.clone().add_signature(Seat(9), sig, &keys, &electorate),
        Err(ProtocolError::NotEligible { seat: Seat(9) })
    );
    assert_eq!(
        forged.check_quorum(&keys, &electorate, Quorum::Majority),
        Err(ProtocolError::NotEligible { seat: Seat(9) })
    );
    // Kicking seat 2 needs seats 0 and 3; seat 1's signature does not stand in for one.
    assert_eq!(
        kick_rejected(&mut sim, 2, stall(), &[0, 1]),
        ProtocolError::NoQuorum {
            signed: 1,
            needed: 2
        }
    );

    bluff::play(&mut sim, &mut BluffBot::new(107, 1), MAX_MOVES).unwrap();
    assert_game_over(&sim);
    for cp in &sim.checkpoints()[1..] {
        assert!(!cp.sigs.contains_key(&Seat(1)));
    }
}

#[test]
fn a_rejected_dealer_message_is_evidence_for_an_immediate_kick() {
    let mut sim = mental_sim(3, 1, 109);
    // Nothing to kick for: the deal is done and seat 2 sent nothing bad.
    assert!(sim.dealer_wait(Seat(0)).unwrap().is_none());
    assert!(refused(sim.kick(Seat(2)), 2));

    // Evidence must be seat 2's own message that the dealers reject: not a valid (logged)
    // one, and not one forged by another seat.
    let replica = sim.replica().unwrap();
    let (room_id, log) = (replica.room_id(), replica.log().clone());
    let own = replica.dealer_messages(1).unwrap()[2].clone();
    assert_eq!(own.0, Seat(2));
    let envelope = |key: u8, body: Vec<u8>| {
        let input = RoomInput::Dealer { hand: 1, body };
        let env = SignedEnvelope::sign_next(&test_key(key), room_id, &log, Seat(2), &input);
        KickReason::BadDealerMessage(Box::new(env.unwrap()))
    };
    let valid = kick_rejected(&mut sim, 2, envelope(2, own.1), &[0, 1]);
    assert!(matches!(
        valid,
        ProtocolError::BadEvidence { seat: Seat(2), ref reason } if reason == "the dealer message is valid"
    ));
    let forged = kick_rejected(&mut sim, 2, envelope(1, vec![0xff]), &[0, 1]);
    assert!(matches!(
        forged,
        ProtocolError::BadEvidence { seat: Seat(2), .. }
    ));

    // Seat 2 cheats: every peer rejects the message and keeps it; the kick needs no wait.
    sim.inject(Fault::DealerMessage {
        seat: Seat(2),
        hand: 1,
        body: vec![0xff],
    })
    .unwrap();
    let kicked = sim.kick(Seat(2)).unwrap();
    assert!(matches!(
        kicked.body.reason,
        KickReason::BadDealerMessage(_)
    ));
    assert_eq!(sim.now(), Duration::ZERO);
    assert!(sim.replica().unwrap().room().removed().contains(Seat(2)));
    sim.next_hand().unwrap();
    bluff::play(&mut sim, &mut BluffBot::new(109, 1), MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

#[test]
fn an_illegal_move_is_evidence_for_an_immediate_kick() {
    let mut sim = sim(3, 1, 127);
    let mut bot = BluffBot::new(127, 1);
    moves(&mut sim, &mut bot, 3);
    let before = sim.replica().unwrap().log().len();
    moves(&mut sim, &mut bot, 1);
    // Nothing to kick for yet.
    assert!(refused(sim.kick(Seat(2)), 2));

    // The move just logged, resent, is legal at its own position: no evidence.
    let entries = sim.replica().unwrap().log().entries();
    let logged =
        SignedEnvelope::from_bytes(&entries[usize::try_from(before).unwrap()].payload).unwrap();
    let mover = logged.seat.index();
    let others: Vec<u8> = (0..3).filter(|&s| s != mover).collect();
    let resend = KickReason::IllegalAction(Box::new(logged));
    let legal = kick_rejected(&mut sim, mover, resend, &others);
    assert!(matches!(
        legal,
        ProtocolError::BadEvidence { ref reason, .. } if reason == "the action is legal at its log position"
    ));

    // A cheating bot sends moves the rules refuse: every peer keeps one, and the kick
    // needs no wait.
    for action in [vec![0xff, 0xff], BluffAction::Challenge.to_bytes().unwrap()] {
        let report = sim
            .inject(Fault::IllegalAction {
                seat: Seat(2),
                action,
            })
            .unwrap();
        assert!(matches!(report.sequencer, ProtocolError::Room(_)));
    }
    let kicked = sim.kick(Seat(2)).unwrap();
    assert!(matches!(kicked.body.reason, KickReason::IllegalAction(_)));
    assert_eq!(sim.now(), Duration::ZERO);
    assert!(sim.replica().unwrap().room().removed().contains(Seat(2)));
    sim.next_hand().unwrap();
    bluff::play(&mut sim, &mut bot, MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

#[test]
fn a_trusted_dealer_room_has_no_stall_or_evidence_to_kick_for() {
    let mut sim = sim(3, 1, 113);
    assert!(sim.dealer_wait(Seat(0)).unwrap().is_none());
    sim.advance(Duration::from_secs(600));
    assert!(refused(sim.kick(Seat(1)), 1));
}

/// Every peer must reject `seat` signing `input`; returns the common error.
fn signed_rejected(sim: &mut Sim, seat: u8, input: RoomInput) -> ProtocolError {
    let report = sim
        .inject(Fault::Signed {
            seat: Seat(seat),
            input,
        })
        .unwrap();
    assert!(report.peers.values().all(|e| *e == report.sequencer));
    report.sequencer
}

#[test]
fn a_dropped_seat_is_timed_out_by_a_majority_only_after_the_rejoin_deadline() {
    let mut sim = sim(4, 1, 131);
    let mut bot = BluffBot::new(131, 1);
    moves(&mut sim, &mut bot, 4);
    sim.drop_peer(Seat(3)).unwrap();
    // Nobody proposes before the 60 s rejoin deadline by its own clock.
    assert!(refused(sim.timeout(Seat(3)), 3));
    sim.advance(Duration::from_secs(59));
    assert!(refused(sim.timeout(Seat(3)), 3));
    sim.advance(Duration::from_secs(1));

    // Voters are seats 0–2: two signatures are needed, and the target or a spectator may
    // not sign.
    let hand = sim.replica().unwrap().room().hand_number();
    let room_id = sim.replica().unwrap().room_id();
    let timeout = |signers: &[u8]| {
        let mut motion = TimeoutMotion::timeout(Seat(3), hand);
        for &s in signers {
            motion.sign(&room_id, Seat(s), &test_key(s)).unwrap();
        }
        RoomInput::Timeout(motion)
    };
    assert_eq!(
        signed_rejected(&mut sim, 0, timeout(&[0])),
        ProtocolError::NoQuorum {
            signed: 1,
            needed: 2
        }
    );
    for extra in [3, 9] {
        assert_eq!(
            signed_rejected(&mut sim, 0, timeout(&[0, 1, extra])),
            ProtocolError::NotEligible { seat: Seat(extra) }
        );
    }

    let motion = sim.timeout(Seat(3)).unwrap();
    assert_eq!(
        motion.sigs.keys().copied().collect::<SeatSet>(),
        SeatSet::first_n(3)
    );
    let room = sim.replica().unwrap().room();
    assert_eq!(*room.phase(), Phase::HandAborted);
    assert!(room.removed().contains(Seat(3)));
    // A timed-out seat is removed for the rest of the game, like a kicked one.
    assert!(matches!(
        sim.rejoin(Seat(3)),
        Err(SimError::Rejected {
            seat: Seat(3),
            error: ProtocolError::Room(RoomError::Removed(Seat(3)))
        })
    ));
    sim.next_hand().unwrap();
    bluff::play(&mut sim, &mut bot, MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

/// The last logged input.
fn last_input(sim: &Sim) -> RoomInput {
    let entry = sim
        .replica()
        .unwrap()
        .log()
        .entries()
        .last()
        .unwrap()
        .clone();
    let env = SignedEnvelope::from_entry(&entry).unwrap();
    RoomInput::from_bytes(&env.payload).unwrap()
}

#[test]
fn a_new_host_takes_over_by_a_co_signed_handover() {
    let mut sim = sim(4, 1, 137);
    let mut bot = BluffBot::new(137, 1);
    moves(&mut sim, &mut bot, 3);
    sim.drop_peer(Seat(0)).unwrap();
    assert_eq!(sim.sequencer(), Seat(1));
    // Seat 1 proposed and seats 2 and 3 checked it against their own logs and co-signed.
    let RoomInput::HostHandover(motion) = last_input(&sim) else {
        panic!("expected a handover");
    };
    assert_eq!(motion.body.new_host, Seat(1));
    assert_eq!(
        motion.sigs.keys().copied().collect::<SeatSet>(),
        SeatSet::from_iter([Seat(1), Seat(2), Seat(3)])
    );

    // Crafted handovers: a majority of the voters (seats 1–3) must sign, the dropped host
    // may not, and only the room's host may take over.
    let replica = sim.replica().unwrap();
    let (room_id, len, head) = (replica.room_id(), replica.log().len(), replica.log().head());
    let handover = |new_host: u8, signers: &[u8]| {
        let mut motion = HandoverMotion::handover(Seat(new_host), len - 1, head);
        for &s in signers {
            motion.sign(&room_id, Seat(s), &test_key(s)).unwrap();
        }
        RoomInput::HostHandover(motion)
    };
    assert_eq!(
        signed_rejected(&mut sim, 1, handover(1, &[1])),
        ProtocolError::NoQuorum {
            signed: 1,
            needed: 2
        }
    );
    assert_eq!(
        signed_rejected(&mut sim, 1, handover(1, &[0, 1, 2])),
        ProtocolError::NotEligible { seat: Seat(0) }
    );
    assert_eq!(
        signed_rejected(&mut sim, 2, handover(2, &[1, 2, 3])),
        ProtocolError::HandoverMismatch
    );

    sim.rejoin(Seat(0)).unwrap();
    assert_eq!(sim.replica().unwrap().room().host(), Some(Seat(1)));
    bluff::play(&mut sim, &mut bot, MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

#[test]
fn oversized_messages_are_rejected_before_decoding() {
    let mut sim = mental_sim(3, 1, 139);
    // A 2 MB action: the envelope is refused by size before anyone decodes it.
    let error = signed_rejected(&mut sim, 1, RoomInput::Act(vec![0; 2 << 20]));
    assert!(matches!(
        error,
        ProtocolError::TooLarge {
            what: "envelope",
            max: MAX_ENVELOPE_BYTES,
            ..
        }
    ));
    // A dealer body one byte over its cap, in an envelope under the envelope cap.
    let report = sim
        .inject(Fault::DealerMessage {
            seat: Seat(1),
            hand: 1,
            body: vec![0; MAX_DEALER_BODY + 1],
        })
        .unwrap();
    let too_big = ProtocolError::TooLarge {
        what: "dealer message body",
        size: MAX_DEALER_BODY + 1,
        max: MAX_DEALER_BODY,
    };
    assert_eq!(report.sequencer, too_big);
    assert!(report.peers.values().all(|e| *e == too_big));
    bluff::play(&mut sim, &mut BluffBot::new(139, 1), MAX_MOVES).unwrap();
    assert_game_over(&sim);
}

#[test]
fn the_largest_shuffle_fits_under_the_size_caps() {
    // Two decks at the maximum rounds among 10 seats: a real proof, and the worst case
    // where every round opens as a link.
    let room = [3; 32];
    let seats = SeatSet::first_n(10);
    let keys = seats.iter().map(|s| {
        let secret = SecretKey::from_uniform_bytes(&[s.index() + 1; 64]).unwrap();
        (s, secret.public_key())
    });
    let joint = JointKey::aggregate(1, keys.collect()).unwrap();
    let input = EncryptedDeck::initial(room, DeckSpec::DOUBLE, &joint);
    let witness = ShuffleWitness::from_seed(&[1; 32], input.len());
    let output = witness.apply(joint.public(), &input);
    let statement = ShuffleStatement {
        room,
        hand: 1,
        seat: Seat(0),
        seats: &seats,
        key: joint.public(),
        input: &input,
        output: &output,
    };
    let config = ShuffleProofConfig::cut_and_choose(MAX_ROUNDS).unwrap();
    let proof = config.prove(&statement, &witness, &[2; 32]);
    let body = |proof: ShuffleProof| {
        postcard::to_allocvec(&MentalMsg::Shuffle(ShuffleMsg {
            input: input.commitment(),
            output: output.ciphertexts().to_vec(),
            proof,
        }))
        .unwrap()
    };
    let real = body(proof);
    let worst = body(ShuffleProof::CutAndChoose(CutAndChooseProof {
        rounds: MAX_ROUNDS,
        openings: vec![
            Opening::Link {
                permutation: (0..104).collect(),
                rerandomizers: vec![[0; 32]; 104],
            };
            usize::from(MAX_ROUNDS)
        ],
    }));
    assert!(real.len() < worst.len());
    assert!(worst.len() < MAX_DEALER_BODY, "{} bytes", worst.len());

    // A maximal dealer body fits in an envelope, and so does a kick carrying that envelope
    // as evidence with every other seat's signature.
    let room_id = RoomId(room);
    let log = cipher_cards_core::ActionLog::new();
    let dealer = RoomInput::Dealer {
        hand: 1,
        body: vec![0; MAX_DEALER_BODY],
    };
    let evidence =
        SignedEnvelope::sign_next(&test_key(9), room_id, &log, Seat(9), &dealer).unwrap();
    let mut kick = KickMotion::kick(Seat(9), 1, KickReason::BadDealerMessage(Box::new(evidence)));
    for s in 0..9 {
        kick.sign(&room_id, Seat(s), &test_key(s)).unwrap();
    }
    let env =
        SignedEnvelope::sign_next(&test_key(0), room_id, &log, Seat(0), &RoomInput::Kick(kick))
            .unwrap();
    let bytes = env.to_bytes().unwrap();
    assert!(bytes.len() < MAX_ENVELOPE_BYTES, "{} bytes", bytes.len());
    assert_eq!(SignedEnvelope::from_bytes(&bytes).unwrap(), env);
}
