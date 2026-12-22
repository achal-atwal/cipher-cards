//! Whole Bhabhi games driven through a [`Room`] and the insecure test dealer.

use std::collections::{BTreeMap, BTreeSet};

use cipher_cards_core::{
    Coins, DisplayName, EndReason, GameId, GameInstance, Phase, PrivateHand, Revealed, Room,
    RoomSettings, Seat, SlotId,
};
use cipher_cards_dealer::{Dealer, DealerInput, DealerOutput, HandSetup, InsecureTestDealer};

use crate::{Bhabhi, BhabhiAction, BhabhiOptions, BhabhiView, LastCard, Step, TrickEnd};

fn player() -> DisplayName {
    DisplayName::new("Player").unwrap()
}

/// The session's part: shuffle at the hand start, run the room's dealer tasks and route
/// private cards to their seat.
struct Table {
    room: Room,
    dealer: InsecureTestDealer,
    shuffled: bool,
    hands: BTreeMap<Seat, PrivateHand>,
    revealed: BTreeSet<SlotId>,
}

impl Table {
    fn new(seats: u8, opts: BhabhiOptions, seed: u8) -> Self {
        let mut room = Room::new(
            RoomSettings {
                game: GameId::new("bhabhi").unwrap(),
                options: opts.to_bytes().unwrap(),
                starting_coins: Coins::ZERO,
                rejoin_timeout_secs: 60,
                shuffle_rounds: None,
                stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
                connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
            },
            player(),
        );
        for _ in 1..seats {
            room.join(player()).unwrap();
        }
        room.start(Seat(0), &Bhabhi::plugin()).unwrap();
        let mut table = Table {
            room,
            dealer: InsecureTestDealer::new([seed; 32]),
            shuffled: false,
            hands: BTreeMap::new(),
            revealed: BTreeSet::new(),
        };
        table.run_dealer();
        table
    }

    fn run_dealer(&mut self) {
        while let Some(task) = self.room.dealer_task().cloned() {
            if !self.shuffled {
                let setup = HandSetup::for_room(&self.room).unwrap().unwrap();
                self.dealer.handle(DealerInput::Shuffle(setup)).unwrap();
                self.shuffled = true;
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

    fn view(&self, seat: Seat, own: &PrivateHand) -> BhabhiView {
        postcard::from_bytes(&self.game().view(seat, own).unwrap()).unwrap()
    }

    fn public(&self) -> BhabhiView {
        postcard::from_bytes(&self.game().public_view().unwrap().unwrap()).unwrap()
    }

    fn legal(&self, seat: Seat) -> Vec<BhabhiAction> {
        self.game()
            .legal_actions(seat, &self.hands[&seat])
            .unwrap()
            .iter()
            .map(|bytes| postcard::from_bytes(bytes).unwrap())
            .collect()
    }
}

/// A simple deterministic player: takes the next hand on every third step it may, leads its
/// lowest card, follows with the highest card of the led suit that does not take the lead
/// if it can, and throws its highest card as a thulla.
fn choose(view: &BhabhiView, legal: &[BhabhiAction], step: usize) -> BhabhiAction {
    if legal.contains(&BhabhiAction::Take) && step.is_multiple_of(3) {
        return BhabhiAction::Take;
    }
    let plays: Vec<BhabhiAction> = legal
        .iter()
        .filter(|a| **a != BhabhiAction::Take)
        .cloned()
        .collect();
    let legal = plays.as_slice();
    let card = |a: &BhabhiAction| match a {
        BhabhiAction::Play(slot) => view.hand.get(slot).copied(),
        BhabhiAction::Draw(_) | BhabhiAction::Take => None,
    };
    let value = |a: &BhabhiAction| card(a).map_or(0, |c| c.rank.value());
    match view.step {
        Step::Open | Step::Draw { .. } => legal[step % legal.len()].clone(),
        Step::Lead => legal.iter().min_by_key(|a| value(a)).unwrap().clone(),
        Step::Follow => {
            let led = view.led.unwrap();
            let top = view
                .trick
                .iter()
                .filter(|p| p.card.suit == led)
                .map(|p| p.card.rank.value())
                .max()
                .unwrap();
            let follows = legal
                .iter()
                .filter(|a| card(a).is_some_and(|c| c.suit == led));
            let under = follows
                .clone()
                .filter(|a| value(a) < top)
                .max_by_key(|a| value(a));
            under
                .or_else(|| follows.min_by_key(|a| value(a)))
                .or_else(|| legal.iter().max_by_key(|a| value(a)))
                .unwrap()
                .clone()
        }
        Step::Dealing | Step::Over => unreachable!("no seat acts"),
    }
}

/// What happened in a game.
#[derive(Debug, Default)]
struct Stats {
    pickups: usize,
    /// Leads drawn from another hand or the waste pile.
    draws: usize,
    /// Leads drawn from the waste pile.
    waste_draws: usize,
    /// Whole hands taken.
    takes: usize,
}

/// Plays a whole game and checks privacy and card conservation after every move.
fn play_game(seats: u8, opts: BhabhiOptions, seed: u8) -> Stats {
    let mut table = Table::new(seats, opts, seed);
    let total = 52;
    let all: Vec<Seat> = (0..seats).map(Seat).collect();
    // Every seat got only its own dealt cards, round robin, and nothing was turned up.
    for &seat in &all {
        assert!(table.hands[&seat]
            .slots()
            .all(|slot| slot.index() % u16::from(seats) == u16::from(seat.0)));
    }
    assert!(table.revealed.is_empty());
    let mut stats = Stats::default();
    let mut tricks = 0;
    let mut discarded = BTreeSet::new();
    for step in 0.. {
        assert!(step < 50_000, "game did not finish");
        if matches!(table.room.phase(), Phase::Ended { .. }) {
            break;
        }
        let public = table.public();
        assert!(public.hand.is_empty());
        let in_play = public.hand_sizes.values().sum::<u16>()
            + u16::try_from(public.trick.len()).unwrap()
            + public.waste;
        assert_eq!(in_play, total);
        if public.tricks != tricks {
            tricks = public.tricks;
            let last = public.last_trick.as_ref().unwrap();
            match last.end {
                TrickEnd::PickedUp { .. } => stats.pickups += 1,
                TrickEnd::Revoke { .. } => panic!("honest players never revoke"),
                TrickEnd::Opening | TrickEnd::Discarded => {
                    discarded.extend(last.cards.iter().map(|p| p.slot));
                }
            }
        }
        if public.drawn_lead && public.trick.len() == 1 {
            stats.draws += 1;
            stats.waste_draws += usize::from(discarded.contains(&public.trick[0].slot));
        }
        for &seat in &all {
            // Without its private hand a seat sees only cards everyone has seen.
            let blind = table.view(seat, &PrivateHand::new());
            assert_eq!(blind.hand, blind.known_held[&seat]);
            let mut own = table.view(seat, &table.hands[&seat].clone());
            assert_eq!(usize::from(own.hand_sizes[&seat]), own.hand.len());
            own.hand.clear();
            assert_eq!(own, public);
        }
        // Exactly one seat may act: the named one, or the A♠ holder at the opening.
        let movers: Vec<Seat> = all
            .iter()
            .copied()
            .filter(|&s| !table.legal(s).is_empty())
            .collect();
        assert!(movers.len() == 1, "{movers:?} may act at {:?}", public.step);
        let seat = movers[0];
        assert!(public.turn.is_none_or(|t| t == seat));
        let legal = table.legal(seat);
        let own = table.hands[&seat].clone();
        let action = choose(&table.view(seat, &own), &legal, step);
        let revealed = table.revealed.len();
        table.room.act(seat, &action.to_bytes().unwrap()).unwrap();
        table.run_dealer();
        if action == BhabhiAction::Take {
            // The taken hand changed holders without a card being turned up, and the player
            // it came from got away holding nothing.
            stats.takes += 1;
            let after = table.public();
            let take = after.last_take.unwrap();
            assert_eq!((take.by, take.trick), (seat, after.tricks));
            assert_eq!(table.revealed.len(), revealed);
            assert_eq!(after.hand_sizes[&take.from], 0);
            assert!(after.away.contains(&take.from));
            assert!(table.hands[&take.from]
                .slots()
                .all(|slot| !table.hands[&seat].contains(slot)));
        }
    }
    assert_eq!(
        *table.room.phase(),
        Phase::Ended {
            reason: EndReason::GameOver
        }
    );
    let end = table.public();
    let loser = end.loser.unwrap();
    assert_eq!(end.step, Step::Over);
    assert_eq!(end.away.len() + 1, all.len());
    assert!(!end.away.contains(&loser));
    // Cards discarded in clean tricks were turned up when played, never before; the cards
    // still in hands that nobody picked up were never turned up.
    let unseen = end.hand_sizes.values().sum::<u16>()
        - end.known_held.values().map(|k| k.len()).sum::<usize>() as u16;
    assert!(table.revealed.len() + usize::from(unseen) <= usize::from(total));
    stats
}

#[test]
fn three_players_one_pack() {
    let stats = play_game(3, BhabhiOptions::default(), 1);
    assert!(stats.pickups > 0, "{stats:?}");
}

#[test]
fn every_table_size_finishes() {
    for seats in 3..=10 {
        play_game(seats, BhabhiOptions::default(), seats);
    }
}

#[test]
fn every_last_card_rule_finishes() {
    for last_card in [LastCard::DrawNext, LastCard::GetAway] {
        for seats in [4, 7, 10] {
            play_game(
                seats,
                BhabhiOptions {
                    last_card,
                    ..Default::default()
                },
                20 + seats,
            );
        }
    }
}

#[test]
fn last_cards_draw_from_the_waste_pile_by_default() {
    let stats: Vec<Stats> = (0..8)
        .map(|seed| play_game(4, BhabhiOptions::default(), 40 + seed))
        .collect();
    let waste: usize = stats.iter().map(|s| s.waste_draws).sum();
    assert!(waste > 0, "{stats:?}");
    assert!(stats.iter().all(|s| s.waste_draws <= s.draws));
}

#[test]
fn the_next_player_draw_never_touches_the_waste_pile() {
    let opts = BhabhiOptions {
        last_card: LastCard::DrawNext,
        ..Default::default()
    };
    let stats: Vec<Stats> = (0..8).map(|seed| play_game(4, opts, 40 + seed)).collect();
    assert!(
        stats.iter().map(|s| s.draws).sum::<usize>() > 0,
        "{stats:?}"
    );
    assert!(stats.iter().all(|s| s.waste_draws == 0));
}

#[test]
fn the_leader_takes_the_next_hand_privately() {
    let opts = BhabhiOptions {
        take_hand: true,
        ..Default::default()
    };
    let stats: Vec<Stats> = [4, 6, 10]
        .into_iter()
        .map(|seats| play_game(seats, opts, 60 + seats))
        .collect();
    assert!(stats.iter().all(|s| s.takes > 0), "{stats:?}");
    // Without the option nobody may take.
    assert!((0..4).all(|seed| play_game(4, BhabhiOptions::default(), 70 + seed).takes == 0));
}
