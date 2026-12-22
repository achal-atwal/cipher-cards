//! Whole 3-2-5 matches driven through a [`Room`] and the insecure test dealer.

use std::collections::{BTreeMap, BTreeSet};

use cipher_cards_core::{
    Coins, DisplayName, EndReason, GameId, GameInstance, Phase, PrivateHand, Revealed, Room,
    RoomSettings, Seat, SlotId, Suit,
};
use cipher_cards_dealer::{Dealer, DealerInput, DealerOutput, HandSetup, InsecureTestDealer};

use crate::{
    Exchange, Step, ThreeTwoFive, ThreeTwoFiveAction, ThreeTwoFiveOptions, ThreeTwoFiveView, TRICKS,
};

fn player() -> DisplayName {
    DisplayName::new("Player").unwrap()
}

/// The session's part: shuffle at each hand start, run the room's dealer tasks and route
/// private cards to their seat.
struct Table {
    room: Room,
    dealer: InsecureTestDealer,
    shuffled: u32,
    hands: BTreeMap<Seat, PrivateHand>,
    revealed: BTreeSet<SlotId>,
}

impl Table {
    fn new(opts: ThreeTwoFiveOptions, seed: u8) -> Self {
        let mut room = Room::new(
            RoomSettings {
                game: GameId::new("three-two-five").unwrap(),
                options: opts.to_bytes().unwrap(),
                starting_coins: Coins::ZERO,
                rejoin_timeout_secs: 60,
                shuffle_rounds: None,
                stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
                connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
            },
            player(),
        );
        for _ in 1..3 {
            room.join(player()).unwrap();
        }
        room.start(Seat(0), &ThreeTwoFive::plugin()).unwrap();
        let mut table = Table {
            room,
            dealer: InsecureTestDealer::new([seed; 32]),
            shuffled: 0,
            hands: BTreeMap::new(),
            revealed: BTreeSet::new(),
        };
        table.run_dealer();
        table
    }

    fn run_dealer(&mut self) {
        while let Some(task) = self.room.dealer_task().cloned() {
            if self.shuffled != self.room.hand_number() {
                let setup = HandSetup::for_room(&self.room).unwrap().unwrap();
                self.dealer.handle(DealerInput::Shuffle(setup)).unwrap();
                self.shuffled = self.room.hand_number();
                self.hands.clear();
                self.revealed.clear();
            }
            let mut done = None;
            for out in self.dealer.handle(DealerInput::Task(task)).unwrap() {
                match out {
                    DealerOutput::Private { seat, slot, card } => {
                        self.hands.entry(seat).or_default().insert(slot, card);
                    }
                    DealerOutput::Released { seat, slot } => {
                        self.hands.entry(seat).or_default().remove(slot);
                    }
                    DealerOutput::Done(cards) => done = Some(cards),
                    DealerOutput::Send(_) => panic!("the test dealer sends no messages"),
                }
            }
            let cards: Revealed = done.unwrap();
            self.revealed.extend(cards.slots());
            self.room.dealer_done(&cards).unwrap();
        }
    }

    fn game(&self) -> &dyn GameInstance {
        self.room.game().unwrap()
    }

    fn own(&self, seat: Seat) -> PrivateHand {
        self.hands.get(&seat).cloned().unwrap_or_default()
    }

    fn view(&self, seat: Seat, own: &PrivateHand) -> ThreeTwoFiveView {
        postcard::from_bytes(&self.game().view(seat, own).unwrap()).unwrap()
    }

    fn public(&self) -> ThreeTwoFiveView {
        postcard::from_bytes(&self.game().public_view().unwrap().unwrap()).unwrap()
    }

    fn legal(&self, seat: Seat) -> Vec<ThreeTwoFiveAction> {
        self.game()
            .legal_actions(seat, &self.own(seat))
            .unwrap()
            .iter()
            .map(|bytes| postcard::from_bytes(bytes).unwrap())
            .collect()
    }
}

/// A simple deterministic player: names its longest suit, pulls the middle card offered,
/// gives back its lowest card outside trump, leads its highest card, and follows with the
/// cheapest card that wins the trick, or else its lowest card.
fn choose(view: &ThreeTwoFiveView, legal: &[ThreeTwoFiveAction]) -> ThreeTwoFiveAction {
    match view.step {
        Step::Trump => {
            let longest = Suit::ALL
                .into_iter()
                .max_by_key(|&s| view.hand.values().filter(|c| c.suit == s).count())
                .unwrap();
            return ThreeTwoFiveAction::Trump(longest);
        }
        Step::Pull => return legal[legal.len() / 2].clone(),
        _ => {}
    }
    let card = |a: &ThreeTwoFiveAction| match a {
        ThreeTwoFiveAction::Play(slot) | ThreeTwoFiveAction::Give(slot) => view.hand[slot],
        _ => unreachable!(),
    };
    if view.step == Step::Give {
        return legal
            .iter()
            .min_by_key(|a| (Some(card(a).suit) == view.trump, card(a).rank.value()))
            .unwrap()
            .clone();
    }
    let strength = |c: cipher_cards_core::Card| match c.suit {
        s if Some(s) == view.trump => 20 + c.rank.value(),
        s if Some(s) == view.led => c.rank.value(),
        _ => 0,
    };
    let Some(best) = view.trick.iter().map(|p| strength(p.card)).max() else {
        return legal
            .iter()
            .max_by_key(|a| card(a).rank.value())
            .unwrap()
            .clone();
    };
    legal
        .iter()
        .filter(|a| strength(card(a)) > best)
        .min_by_key(|a| strength(card(a)))
        .or_else(|| legal.iter().min_by_key(|a| card(a).rank.value()))
        .unwrap()
        .clone()
}

/// What happened in a match.
#[derive(Debug, Default)]
struct Stats {
    deals: u8,
    /// Pulls due at the start of a deal (cards).
    due: usize,
    /// Cards pulled (each followed by one given back).
    pulled: usize,
}

/// Plays a whole match and checks privacy and card conservation after every move.
fn play_match(opts: ThreeTwoFiveOptions, seed: u8) -> Stats {
    let mut table = Table::new(opts, seed);
    let all = [Seat(0), Seat(1), Seat(2)];
    let mut stats = Stats::default();
    let mut hand = table.room.hand_number();
    for step in 0.. {
        assert!(step < 10_000, "match did not finish");
        if matches!(table.room.phase(), Phase::Ended { .. }) {
            break;
        }
        let public = table.public();
        assert!(public.hand.is_empty());
        if table.room.hand_number() != hand || step == 0 {
            hand = table.room.hand_number();
            stats.due += public
                .pulls
                .iter()
                .map(|p| usize::from(p.cards))
                .sum::<usize>();
            if let Some(last) = &public.last_deal {
                assert_eq!(last.tricks.values().sum::<u8>(), TRICKS);
                assert_eq!(public.score, last.after);
                stats.deals += 1;
            }
            assert_eq!(public.pulls, public.score.pulls);
            assert_eq!(
                public.score.points.values().sum::<u16>(),
                u16::from(public.score.deals) * u16::from(TRICKS)
            );
        }
        // Cards in hands, on the table and in finished tricks make the dealt part of the
        // pack, and only played cards were ever turned up.
        let held = public.hand_sizes.values().sum::<u16>();
        let played = public.trick.len() + 3 * usize::from(public.tricks);
        if public.step == Step::Trump {
            assert_eq!((held, played), (15, 0));
        } else if matches!(public.step, Step::Pull | Step::Give) {
            assert_eq!((held, played), (30, 0));
        } else {
            assert_eq!(usize::from(held) + played, 30);
        }
        assert_eq!(table.revealed.len(), played);
        assert_eq!(public.taken.values().sum::<u8>(), public.tricks);
        for seat in all {
            let blind = table.view(seat, &PrivateHand::new());
            assert!(blind.hand.is_empty());
            let mut own = table.view(seat, &table.own(seat));
            assert_eq!(usize::from(own.hand_sizes[&seat]), own.hand.len());
            own.hand.clear();
            assert_eq!(own, public);
        }
        let movers: Vec<Seat> = all
            .into_iter()
            .filter(|&s| !table.legal(s).is_empty())
            .collect();
        assert_eq!(movers.len(), 1, "{movers:?} may act at {:?}", public.step);
        let seat = movers[0];
        assert_eq!(public.turn, Some(seat));
        let legal = table.legal(seat);
        let action = choose(&table.view(seat, &table.own(seat)), &legal);
        let moving = match (&action, public.pulls.first()) {
            (ThreeTwoFiveAction::Pull(slot), Some(p)) => Some((*slot, p.from, seat)),
            (ThreeTwoFiveAction::Give(slot), Some(p)) => Some((*slot, seat, p.from)),
            _ => None,
        };
        let card = moving.and_then(|(slot, from, _)| table.own(from).get(slot));
        table.room.act(seat, &action.to_bytes().unwrap()).unwrap();
        table.run_dealer();
        // A card handed over is in its new holder's hand only, and stays face down.
        if let Some((slot, from, to)) = moving {
            assert!(card.is_some());
            assert_eq!(table.own(to).get(slot), card);
            for other in all.into_iter().filter(|&s| s != to) {
                assert_eq!(table.own(other).get(slot), None, "{other} holds {slot}");
            }
            assert!(!table.revealed.contains(&slot));
            if from != seat {
                stats.pulled += 1;
            }
        }
    }
    assert_eq!(
        *table.room.phase(),
        Phase::Ended {
            reason: EndReason::GameOver
        }
    );
    let end = table.public();
    let result = end.result.unwrap();
    stats.deals += 1;
    assert_eq!(stats.deals, opts.deals);
    assert_eq!(result.after.deals, opts.deals);
    assert!(result.after.pulls.is_empty());
    assert!(result.bad_returns.is_empty());
    assert_eq!(
        result.after.points.values().sum::<u16>(),
        u16::from(opts.deals) * u16::from(TRICKS)
    );
    assert!(!result.after.leaders().is_empty());
    stats
}

#[test]
fn a_six_deal_match_pulls_every_card_due() {
    let stats: Vec<Stats> = (0..4)
        .map(|seed| play_match(ThreeTwoFiveOptions::default(), seed))
        .collect();
    assert!(
        stats.iter().map(|s| s.pulled).sum::<usize>() > 0,
        "{stats:?}"
    );
    for s in &stats {
        assert_eq!(s.pulled, s.due, "{s:?}");
    }
}

#[test]
fn every_match_length_finishes() {
    for deals in [3, 9] {
        play_match(
            ThreeTwoFiveOptions {
                deals,
                ..Default::default()
            },
            deals,
        );
    }
}

#[test]
fn without_the_exchange_nothing_is_pulled() {
    let opts = ThreeTwoFiveOptions {
        exchange: Exchange::None,
        ..Default::default()
    };
    for seed in 10..13 {
        let stats = play_match(opts, seed);
        assert_eq!((stats.due, stats.pulled), (0, 0));
    }
}

#[test]
fn the_deal_rotates_so_the_five_seat_deals_next() {
    let mut table = Table::new(ThreeTwoFiveOptions::default(), 7);
    let mut dealers = vec![table.public().chairs.dealer];
    while dealers.len() < 4 {
        let public = table.public();
        if public.chairs.dealer != *dealers.last().unwrap() {
            dealers.push(public.chairs.dealer);
        }
        let seat = public.turn.unwrap();
        let action = choose(&table.view(seat, &table.own(seat)), &table.legal(seat));
        table.room.act(seat, &action.to_bytes().unwrap()).unwrap();
        table.run_dealer();
    }
    assert_eq!(dealers, [Seat(2), Seat(0), Seat(1), Seat(2)]);
}
