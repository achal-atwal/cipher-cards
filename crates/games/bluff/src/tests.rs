//! Whole Bluff games driven through a [`Room`] and the insecure test dealer.

use std::collections::{BTreeMap, BTreeSet};

use cipher_cards_core::{
    Coins, DisplayName, EndReason, GameId, GameInstance, Phase, PrivateHand, Rank, Revealed, Room,
    RoomSettings, Seat, SlotId,
};
use cipher_cards_dealer::{Dealer, DealerInput, DealerOutput, HandSetup, InsecureTestDealer};

use crate::{Bluff, BluffAction, BluffOptions, BluffView};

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
    fn new(seats: u8, decks: u8, seed: u8) -> Self {
        let mut room = Room::new(
            RoomSettings {
                game: GameId::new("bluff").unwrap(),
                options: BluffOptions { decks }.to_bytes().unwrap(),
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
        room.start(Seat(0), &Bluff::plugin()).unwrap();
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

    fn view(&self, seat: Seat, own: &PrivateHand) -> BluffView {
        postcard::from_bytes(&self.game().view(seat, own).unwrap()).unwrap()
    }

    fn act(&mut self, seat: Seat, action: &BluffAction) {
        let legal: Vec<BluffAction> = self
            .game()
            .legal_actions(seat, &self.hands[&seat])
            .unwrap()
            .iter()
            .map(|bytes| postcard::from_bytes(bytes).unwrap())
            .collect();
        if let BluffAction::Lead { slots, .. } | BluffAction::Play { slots } = action {
            // Multi-card plays are legal when each single card is.
            for &slot in slots {
                let single = match action {
                    BluffAction::Lead { rank, .. } => BluffAction::Lead {
                        rank: *rank,
                        slots: vec![slot],
                    },
                    _ => BluffAction::Play { slots: vec![slot] },
                };
                assert!(legal.contains(&single), "{single:?} not offered");
            }
        } else {
            assert!(legal.contains(action), "{action:?} not offered");
        }
        self.room.act(seat, &action.to_bytes().unwrap()).unwrap();
        self.run_dealer();
    }
}

/// A simple deterministic player: leads its most common rank truthfully, follows with
/// matching cards, otherwise sometimes bluffs, challenges or passes.
fn choose(view: &BluffView, step: usize) -> BluffAction {
    let by_rank = |rank: Rank| -> Vec<SlotId> {
        view.hand
            .iter()
            .filter(|(_, c)| c.rank == rank)
            .map(|(&s, _)| s)
            .take(4)
            .collect()
    };
    if view.leading {
        let rank = Rank::ALL
            .into_iter()
            .max_by_key(|&r| by_rank(r).len())
            .unwrap();
        return BluffAction::Lead {
            rank,
            slots: by_rank(rank),
        };
    }
    if view.final_play {
        return BluffAction::Challenge;
    }
    let claim = view.claim.unwrap();
    let matching = by_rank(claim);
    if !matching.is_empty() {
        BluffAction::Play { slots: matching }
    } else if step.is_multiple_of(4) {
        BluffAction::Challenge
    } else if step.is_multiple_of(3) {
        let lie = *view.hand.keys().next().unwrap();
        BluffAction::Play { slots: vec![lie] }
    } else {
        BluffAction::Pass
    }
}

/// How many challenges and passed-out rounds a game had.
#[derive(Debug)]
struct Stats {
    challenges: usize,
    discards: bool,
}

/// Plays a whole game and checks privacy and card conservation after every move: a
/// challenge reveals only the challenged play, and the loser gets the rest of the pile
/// privately, so every holder knows each card in its hand.
fn play_game(seats: u8, decks: u8, seed: u8) -> Stats {
    let mut table = Table::new(seats, decks, seed);
    let total = 52 * u16::from(decks);
    let all: Vec<Seat> = (0..seats).map(Seat).collect();
    // Every seat got only its own dealt cards, round robin.
    for &seat in &all {
        let hand = &table.hands[&seat];
        assert!(hand
            .slots()
            .all(|slot| slot.index() % u16::from(seats) == u16::from(seat.0)));
    }
    let (mut challenges, mut discards) = (0, false);
    let mut last_outcome = None;
    let mut shown: BTreeSet<SlotId> = BTreeSet::new();
    for step in 0.. {
        assert!(step < 20_000, "game did not finish");
        if matches!(table.room.phase(), Phase::Ended { .. }) {
            break;
        }
        let public = table.view(Seat(0), &PrivateHand::new());
        let in_play = public.hand_sizes.values().sum::<u16>()
            + public.pile.iter().map(|p| p.1).sum::<u16>()
            + public.discarded;
        assert_eq!(in_play, total);
        discards |= public.discarded > 0;
        if public.last_challenge != last_outcome {
            challenges += 1;
            last_outcome = public.last_challenge.clone();
            if let Some(outcome) = &last_outcome {
                shown.extend(outcome.shown.keys());
            }
        }
        assert!(
            table.revealed.is_subset(&shown),
            "a card outside a challenged play was revealed"
        );
        for &seat in &all {
            // Without its private hand a seat sees only cards everyone has seen.
            let blind = table.view(seat, &PrivateHand::new());
            assert_eq!(blind.hand, blind.known_held[&seat]);
            let sighted = table.view(seat, &table.hands[&seat]);
            assert_eq!(sighted.hand.len(), usize::from(sighted.hand_sizes[&seat]));
        }
        let turn = public.turn.unwrap();
        let own = table.hands[&turn].clone();
        let action = choose(&table.view(turn, &own), step);
        table.act(turn, &action);
    }
    assert_eq!(
        *table.room.phase(),
        Phase::Ended {
            reason: EndReason::GameOver
        }
    );
    let end = table.view(Seat(0), &PrivateHand::new());
    let winner = end.winner.unwrap();
    assert_eq!(end.hand_sizes[&winner], 0);
    if discards {
        // Cards discarded unseen were never revealed.
        assert!(table.revealed.len() < usize::from(total));
    }
    Stats {
        challenges,
        discards,
    }
}

#[test]
fn three_players_one_pack() {
    let stats = play_game(3, 1, 1);
    assert!(stats.challenges > 0 && stats.discards, "{stats:?}");
}

#[test]
fn five_players_two_packs() {
    let stats = play_game(5, 2, 2);
    assert!(stats.challenges > 0, "{stats:?}");
}

#[test]
fn two_players() {
    play_game(2, 1, 3);
}
