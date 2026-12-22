//! Property tests for key setup and the shuffle: random table sizes, seeds, rooms and hands
//! always give every dealer the same joint key `Σ pk_i` and initial deck, a corrupted share
//! is rejected by every receiver without changing it, the shuffled deck is the same on
//! every dealer and still holds exactly the hand's cards, and a random deal followed by
//! opening random owned cards gives each seat exactly its own cards and every seat the same
//! public cards.

use std::collections::VecDeque;

use cipher_cards_core::{
    Card, DealStep, DealTarget, DealerTask, DeckSpec, Revealed, Seat, SeatSet, ShuffleRounds,
    SlotId,
};
use cipher_cards_dealer::{Dealer, DealerInput, DealerMsg, DealerOutput, HandSetup};
use curve25519_dalek::ristretto::RistrettoPoint;
use curve25519_dalek::scalar::Scalar;
use proptest::prelude::*;
use proptest::sample::Index;

use crate::{CardPoints, MentalDealer, MentalMsg};

/// 32 cases keep CI fast; set `PROPTEST_CASES` for a deeper local run.
fn config() -> ProptestConfig {
    let default = ProptestConfig::default();
    let cases = match std::env::var_os("PROPTEST_CASES") {
        Some(_) => default.cases,
        None => 32,
    };
    ProptestConfig { cases, ..default }
}

fn start(
    seats: u8,
    room: [u8; 32],
    seeds: &[[u8; 32]],
    hand: u32,
) -> (Vec<MentalDealer>, Vec<DealerMsg>) {
    let setup = HandSetup {
        hand,
        deck: DeckSpec::SINGLE,
        seats: SeatSet::first_n(seats),
        shuffle_rounds: ShuffleRounds::MIN,
    };
    let mut dealers: Vec<MentalDealer> = (0..seats)
        .map(|s| MentalDealer::new(Seat(s), room, seeds[usize::from(s)]))
        .collect();
    let msgs = dealers
        .iter_mut()
        .map(|d| match d.handle(DealerInput::Shuffle(setup.clone())) {
            Ok(out) => match out.as_slice() {
                [DealerOutput::Send(msg)] => msg.clone(),
                other => panic!("expected one Send, got {other:?}"),
            },
            Err(e) => panic!("shuffle failed: {e}"),
        })
        .collect();
    (dealers, msgs)
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn every_table_agrees_on_the_sum_of_keys(
        seats in 2..=10u8,
        room in any::<[u8; 32]>(),
        seeds in prop::collection::vec(any::<[u8; 32]>(), 10),
        hand in 1..1_000u32,
    ) {
        let (mut dealers, msgs) = start(seats, room, &seeds, hand);
        let mut replies = Vec::new();
        for (from, msg) in msgs.iter().enumerate() {
            for d in dealers.iter_mut().filter(|d| usize::from(d.seat().index()) != from) {
                let input = DealerInput::Message { from: Seat(from as u8), msg: msg.clone() };
                let out = d.handle(input);
                prop_assert!(out.is_ok());
                replies.extend(out.unwrap_or_default().into_iter().map(|o| (d.seat(), o)));
            }
        }
        // Completing the key makes exactly seat 0's shuffle due.
        prop_assert_eq!(replies.len(), 1);
        let (Seat(0), DealerOutput::Send(shuffle)) = &replies[0] else {
            return Err(TestCaseError::fail(format!("unexpected reply {replies:?}")));
        };
        prop_assert!(matches!(
            MentalMsg::from_dealer_msg(Seat(0), shuffle),
            Ok(MentalMsg::Shuffle(_))
        ));
        let joint = dealers[0].joint_key().unwrap().clone();
        let sum: RistrettoPoint = dealers
            .iter()
            .map(|d| *joint.keys()[&d.seat()].point())
            .sum();
        prop_assert_eq!(*joint.public().point(), sum);
        for d in &dealers {
            prop_assert_eq!(d.joint_key(), Some(&joint));
            prop_assert_eq!(&joint.keys()[&d.seat()].to_bytes(), &d.key_share().unwrap().public);
        }
        // Same initial deck everywhere, recomputable from public data alone.
        let deck = dealers[0].initial_deck().unwrap();
        prop_assert!(deck.is_initial(room, DeckSpec::SINGLE, &joint));
        for d in &dealers {
            prop_assert_eq!(d.initial_deck(), Some(deck));
        }
    }

    #[test]
    fn a_corrupted_share_is_rejected_by_everyone(
        seats in 2..=6u8,
        room in any::<[u8; 32]>(),
        seeds in prop::collection::vec(any::<[u8; 32]>(), 6),
        sender in any::<Index>(),
        byte in any::<Index>(),
        mask in 1..=u8::MAX,
    ) {
        let (mut dealers, msgs) = start(seats, room, &seeds, 1);
        let from = sender.index(usize::from(seats));
        let mut bad = msgs[from].clone();
        let i = byte.index(bad.body.len());
        bad.body[i] ^= mask;
        for d in dealers.iter_mut().filter(|d| usize::from(d.seat().index()) != from) {
            let pending = d.pending();
            prop_assert!(d.verify(Seat(from as u8), &bad).is_err());
            let input = DealerInput::Message { from: Seat(from as u8), msg: bad.clone() };
            prop_assert!(d.handle(input).is_err());
            prop_assert_eq!(d.pending(), pending);
            // The genuine share is still accepted afterwards.
            let input = DealerInput::Message { from: Seat(from as u8), msg: msgs[from].clone() };
            prop_assert!(d.handle(input).is_ok());
        }
    }

}

/// Whole shuffles are costly (every dealer verifies every seat's proof): 8 cases unless
/// `PROPTEST_CASES` is set.
fn shuffle_config() -> ProptestConfig {
    let config = config();
    match std::env::var_os("PROPTEST_CASES") {
        Some(_) => config,
        None => ProptestConfig { cases: 8, ..config },
    }
}

proptest! {
    #![proptest_config(shuffle_config())]

    #[test]
    fn every_dealer_agrees_on_a_shuffle_of_the_same_cards(
        seats in 2..=4u8,
        room in any::<[u8; 32]>(),
        seeds in prop::collection::vec(any::<[u8; 32]>(), 4),
        hand in 1..1_000u32,
        double in any::<bool>(),
    ) {
        let deck = if double { DeckSpec::DOUBLE } else { DeckSpec::SINGLE };
        let setup = HandSetup { hand, deck, seats: SeatSet::first_n(seats), shuffle_rounds: ShuffleRounds::MIN };
        let mut dealers: Vec<MentalDealer> = (0..seats)
            .map(|s| MentalDealer::new(Seat(s), room, seeds[usize::from(s)]))
            .collect();
        // FIFO, like the room log.
        let mut queue: VecDeque<(Seat, DealerMsg)> = VecDeque::new();
        for d in &mut dealers {
            for out in d.handle(DealerInput::Shuffle(setup.clone())).unwrap_or_default() {
                if let DealerOutput::Send(msg) = out {
                    queue.push_back((d.seat(), msg));
                }
            }
        }
        while let Some((from, msg)) = queue.pop_front() {
            for d in dealers.iter_mut().filter(|d| d.seat() != from) {
                let out = d.handle(DealerInput::Message { from, msg: msg.clone() });
                prop_assert!(out.is_ok(), "{out:?}");
                for o in out.unwrap_or_default() {
                    if let DealerOutput::Send(reply) = o {
                        queue.push_back((d.seat(), reply));
                    }
                }
            }
        }
        let shuffled = dealers[0].deck().unwrap();
        prop_assert!(dealers[0].verifier().unwrap().is_shuffled());
        for d in &dealers {
            prop_assert_eq!(d.deck(), Some(shuffled));
        }
        let secret: Scalar = dealers.iter().map(|d| d.secret().unwrap().scalar()).sum();
        let points = CardPoints::new();
        let mut cards: Vec<_> = shuffled
            .ciphertexts()
            .iter()
            .map(|c| points.card(&(c.c2() - secret * c.c1())))
            .collect();
        cards.sort();
        let mut expected: Vec<_> = deck.cards().into_iter().map(Some).collect();
        expected.sort();
        prop_assert_eq!(cards, expected);
    }
}

proptest! {
    #![proptest_config(shuffle_config())]

    #[test]
    fn random_deals_and_opens_give_each_card_to_the_right_seats(
        seats in 2..=4u8,
        room in any::<[u8; 32]>(),
        seeds in prop::collection::vec(any::<[u8; 32]>(), 4),
        hand in 1..1_000u32,
        // Per dealt slot: 0 = face up, otherwise private to seat `target % seats`.
        targets in prop::collection::vec(0..5u8, 1..12),
        opens in prop::collection::vec(any::<bool>(), 12),
        early in any::<bool>(),
    ) {
        let setup = HandSetup { hand, deck: DeckSpec::SINGLE, seats: SeatSet::first_n(seats), shuffle_rounds: ShuffleRounds::MIN };
        let mut dealers: Vec<MentalDealer> = (0..seats)
            .map(|s| MentalDealer::new(Seat(s), room, seeds[usize::from(s)]))
            .collect();
        let steps: Vec<DealStep> = targets
            .iter()
            .zip(0u16..)
            .map(|(&t, i)| match t {
                0 => DealStep::public(SlotId(i)),
                t => DealStep::private(SlotId(i), Seat(t % seats)),
            })
            .collect();
        let deal = DealerTask::Deal(steps.clone());
        let owned: Vec<SlotId> = steps
            .iter()
            .filter(|s| s.to != DealTarget::Public)
            .map(|s| s.slot)
            .filter(|s| opens[usize::from(s.0)])
            .collect();

        let mut outputs: Vec<(Seat, DealerOutput)> = Vec::new();
        let mut queue: VecDeque<(Seat, DealerMsg)> = VecDeque::new();
        let mut route = |seat: Seat, out: Vec<DealerOutput>, queue: &mut VecDeque<(Seat, DealerMsg)>| {
            for o in out {
                match o {
                    DealerOutput::Send(msg) => queue.push_back((seat, msg)),
                    other => outputs.push((seat, other)),
                }
            }
        };
        for d in &mut dealers {
            let out = d.handle(DealerInput::Shuffle(setup.clone())).unwrap_or_default();
            route(d.seat(), out, &mut queue);
            if early {
                let out = d.handle(DealerInput::Task(deal.clone())).unwrap_or_default();
                route(d.seat(), out, &mut queue);
            }
        }
        let mut tasks = vec![];
        if !early {
            tasks.push(deal.clone());
        }
        if !owned.is_empty() {
            tasks.push(DealerTask::Reveal(owned.clone()));
        }
        let mut tasks = tasks.into_iter();
        loop {
            while let Some((from, msg)) = queue.pop_front() {
                for d in dealers.iter_mut().filter(|d| d.seat() != from) {
                    let out = d.handle(DealerInput::Message { from, msg: msg.clone() });
                    prop_assert!(out.is_ok(), "{out:?}");
                    route(d.seat(), out.unwrap_or_default(), &mut queue);
                }
            }
            let Some(task) = tasks.next() else { break };
            for d in &mut dealers {
                prop_assert_eq!(d.task(), None);
                let out = d.handle(DealerInput::Task(task.clone()));
                prop_assert!(out.is_ok(), "{out:?}");
                route(d.seat(), out.unwrap_or_default(), &mut queue);
            }
        }

        let secret: Scalar = dealers.iter().map(|d| d.secret().unwrap().scalar()).sum();
        let points = CardPoints::new();
        let truth = |slot: SlotId| {
            let c = dealers[0].deck().unwrap().get(slot).unwrap();
            points.card(&(c.c2() - secret * c.c1())).unwrap()
        };
        let mut dealt_public = Revealed::new();
        for step in &steps {
            if step.to == DealTarget::Public {
                dealt_public.insert(step.slot, truth(step.slot));
            }
        }
        let mut opened = Revealed::new();
        for &slot in &owned {
            opened.insert(slot, truth(slot));
        }
        for d in &dealers {
            let seat = d.seat();
            let mine: Vec<(SlotId, Seat, Card)> = outputs
                .iter()
                .filter(|(s, _)| *s == seat)
                .filter_map(|(_, o)| match *o {
                    DealerOutput::Private { seat, slot, card } => Some((slot, seat, card)),
                    _ => None,
                })
                .collect();
            let expected: Vec<(SlotId, Seat, Card)> = steps
                .iter()
                .filter(|s| s.to == DealTarget::Seat(seat))
                .map(|s| (s.slot, seat, truth(s.slot)))
                .collect();
            prop_assert_eq!(mine, expected);
            let done: Vec<Revealed> = outputs
                .iter()
                .filter(|(s, _)| *s == seat)
                .filter_map(|(_, o)| match o {
                    DealerOutput::Done(cards) => Some(cards.clone()),
                    _ => None,
                })
                .collect();
            let mut want = vec![dealt_public.clone()];
            if !owned.is_empty() {
                want.push(opened.clone());
            }
            prop_assert_eq!(done, want);
        }
    }
}
