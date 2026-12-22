//! Whole Seep deals driven through a [`Room`] and the insecure test dealer.

use std::collections::{BTreeMap, BTreeSet};

use cipher_cards_core::{
    Card, Coins, DeckSpec, DisplayName, EndReason, GameId, GameInstance, Phase, PrivateHand,
    Revealed, Room, RoomSettings, Seat, SlotId,
};
use cipher_cards_dealer::{Dealer, DealerInput, DealerOutput, HandSetup, InsecureTestDealer};

use crate::{DealResult, Scoring, Seep, SeepAction, SeepMatch, SeepOptions, SeepView, Step, PLAYS};

fn player() -> DisplayName {
    DisplayName::new("Player").unwrap()
}

/// The session's part: shuffle at every hand start, run the room's dealer tasks and route
/// private cards to their seat.
struct Table {
    room: Room,
    dealer: InsecureTestDealer,
    shuffled: u32,
    hands: BTreeMap<Seat, PrivateHand>,
    dealt: BTreeSet<SlotId>,
}

impl Table {
    fn new(seats: u8, opts: SeepOptions, seed: u8) -> Self {
        let mut room = Room::new(
            RoomSettings {
                game: GameId::new("seep").unwrap(),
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
        room.start(Seat(0), &Seep::plugin()).unwrap();
        let mut table = Table {
            room,
            dealer: InsecureTestDealer::new([seed; 32]),
            shuffled: 0,
            hands: BTreeMap::new(),
            dealt: BTreeSet::new(),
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
                self.dealt.clear();
            }
            let mut done = None;
            for out in self.dealer.handle(DealerInput::Task(task)).unwrap() {
                match out {
                    DealerOutput::Private { seat, slot, card } => {
                        self.hands.entry(seat).or_default().insert(slot, card);
                        self.dealt.insert(slot);
                    }
                    DealerOutput::Released { seat, slot } => {
                        self.hands.entry(seat).or_default().remove(slot);
                    }
                    DealerOutput::Done(cards) => done = Some(cards),
                    DealerOutput::Send(_) => panic!("the test dealer sends no messages"),
                }
            }
            let cards: Revealed = done.unwrap();
            self.dealt.extend(cards.slots());
            self.room.dealer_done(&cards).unwrap();
        }
    }

    fn game(&self) -> &dyn GameInstance {
        self.room.game().unwrap()
    }

    fn own(&self, seat: Seat) -> PrivateHand {
        self.hands.get(&seat).cloned().unwrap_or_default()
    }

    fn view(&self, seat: Seat, own: &PrivateHand) -> SeepView {
        postcard::from_bytes(&self.game().view(seat, own).unwrap()).unwrap()
    }

    fn legal(&self, seat: Seat) -> Vec<SeepAction> {
        self.game()
            .legal_actions(seat, &self.own(seat))
            .unwrap()
            .iter()
            .map(|bytes| postcard::from_bytes(bytes).unwrap())
            .collect()
    }

    fn act(&mut self, seat: Seat, action: &SeepAction) {
        assert!(self.legal(seat).contains(action), "{action:?} not offered");
        self.room.act(seat, &action.to_bytes().unwrap()).unwrap();
        self.run_dealer();
    }
}

/// A deterministic player: mostly captures when it can, otherwise picks any offered move.
fn choose(legal: &[SeepAction], step: u64) -> SeepAction {
    let pick = step
        .wrapping_mul(6_364_136_223_846_793_005)
        .rotate_right(29) as usize;
    let captures: Vec<&SeepAction> = legal
        .iter()
        .filter(|a| matches!(a, SeepAction::Capture { .. }))
        .collect();
    if !captures.is_empty() && !pick.is_multiple_of(3) {
        return captures[pick % captures.len()].clone();
    }
    legal[pick % legal.len()].clone()
}

/// What a deal looked like.
#[derive(Debug, Default)]
struct Stats {
    deals: usize,
    baazis: usize,
    redeals: u32,
    houses: bool,
    sweeps: usize,
}

/// Checks that every dealt card is in exactly one place, nobody sees another seat's cards,
/// and each seat's private cards are the slots it holds.
fn check_table(table: &Table, seats: u8) {
    let public = table.view(Seat(0), &PrivateHand::new());
    // The dealer runs to completion after every action, so the only card outside every
    // hand and pile is one played face up and not yet resolved.
    let in_flight = usize::from(matches!(public.step, Step::Resolve { .. }));
    let held: usize = public.hand_sizes.values().map(|&n| usize::from(n)).sum();
    let captured = usize::from(public.captured[0]) + usize::from(public.captured[1]);
    assert_eq!(
        held + public.floor.card_count() + captured + in_flight,
        table.dealt.len(),
        "{public:?}"
    );
    let mut places: BTreeSet<SlotId> = BTreeSet::new();
    for s in 0..seats {
        let seat = Seat(s);
        let blind = table.view(seat, &PrivateHand::new());
        assert!(blind
            .hand
            .keys()
            .all(|slot| public.shown.contains_key(slot)));
        let full = table.view(seat, &table.own(seat));
        assert_eq!(usize::from(public.hand_sizes[&seat]), full.hand.len());
        for slot in full.hand.keys() {
            assert!(places.insert(*slot), "{slot} held twice");
            assert!(
                table.own(seat).contains(*slot) || public.shown.contains_key(slot),
                "{slot} is not seat {s}'s"
            );
        }
    }
    let floor = public
        .floor
        .loose
        .keys()
        .chain(public.floor.houses.values().flat_map(|h| h.cards.keys()));
    for slot in floor {
        assert!(places.insert(*slot), "{slot} on the floor and elsewhere");
    }
}

/// Checks a scored deal: every card of the pack ended in exactly one pile, no house was
/// left, and the totals add up.
fn check_result(result: &DealResult, opts: SeepOptions) {
    let mut cards: Vec<Card> = result
        .captured
        .iter()
        .flat_map(|pile| pile.values().copied())
        .chain(result.unclaimed.values().copied())
        .collect();
    cards.sort();
    let mut deck = DeckSpec::SINGLE.cards();
    deck.sort();
    assert_eq!(cards, deck);
    // Honest players never leave a house on the floor.
    assert!(result.forfeited_houses.is_empty());
    let unclaimed: u16 = result
        .unclaimed
        .values()
        .map(|&c| opts.scoring.card_points(c))
        .sum();
    let majority = match opts.scoring {
        Scoring::Standard => 0,
        Scoring::CardMajority => 4,
    };
    assert!(result.card_points[0] + result.card_points[1] + unclaimed <= 100);
    assert!(result.card_points[0] + result.card_points[1] + unclaimed >= 100 - majority);
    for t in 0..2 {
        assert_eq!(
            result.totals[t],
            result.card_points[t] + result.sweep_points[t]
        );
    }
}

/// Sides that scored a sweep bonus in a deal.
fn swept(result: &DealResult) -> usize {
    result.sweep_points.iter().filter(|&&p| p > 0).count()
}

/// Checks that a new deal carries on the match after `scored`.
fn check_carried(view: &SeepView, scored: &DealResult, order: &[Seat]) {
    assert_eq!(view.last_deal.as_ref(), Some(scored));
    assert_eq!(view.score, scored.after);
    assert_eq!(view.dealer, scored.next_dealer);
    let at = order.iter().position(|&s| s == view.dealer).unwrap();
    assert_eq!(view.bidder, order[(at + 1) % order.len()]);
    assert_eq!(view.order[0], view.bidder);
    if scored.baazi.is_some() {
        assert_eq!(view.score.lead, 0);
    }
}

/// Plays one Seep game, a match of several deals (redeals included), to the end, checking
/// the table after every move and every deal's score.
fn play_game(seats: u8, opts: SeepOptions, seed: u8) -> Stats {
    let mut table = Table::new(seats, opts, seed);
    let order: Vec<Seat> = (0..seats).map(Seat).collect();
    let first = table.view(Seat(0), &PrivateHand::new());
    assert_eq!(first.score, SeepMatch::new(Seat(seats - 1)));
    assert_eq!(first.last_deal, None);
    let teams = first.teams.clone();
    let mut stats = Stats::default();
    let mut hand = table.room.hand_number();
    let mut last_deal = None;
    for step in 0u64.. {
        assert!(step < 50_000, "game did not finish");
        if matches!(table.room.phase(), Phase::Ended { .. }) {
            break;
        }
        let public = table.view(Seat(0), &PrivateHand::new());
        if table.room.hand_number() != hand {
            hand = table.room.hand_number();
            if public.last_deal != last_deal {
                let scored = public.last_deal.clone().unwrap();
                last_deal = Some(scored.clone());
                check_result(&scored, opts);
                check_carried(&public, &scored, &order);
                stats.deals += 1;
                stats.sweeps += swept(&scored);
                stats.baazis += usize::from(scored.baazi.is_some());
            } else {
                stats.redeals += 1;
            }
        }
        assert_eq!(public.teams, teams, "the sides never change");
        check_table(&table, seats);
        stats.houses |= !public.floor.houses.is_empty();
        let turn = public.turn.unwrap();
        for s in (0..seats).map(Seat).filter(|&s| s != turn) {
            assert!(table.legal(s).is_empty(), "{s} may act out of turn");
        }
        let action = choose(&table.legal(turn), step + u64::from(seed) * 1_000);
        table.act(turn, &action);
    }
    assert_eq!(
        *table.room.phase(),
        Phase::Ended {
            reason: EndReason::GameOver
        }
    );
    let end = table.view(Seat(0), &PrivateHand::new());
    assert_eq!(end.step, Step::Over);
    assert_eq!(end.plays, PLAYS);
    assert!(end.floor.is_empty());
    assert!(end.hand_sizes.values().all(|&n| n == 0));
    let result = end.result.unwrap();
    check_result(&result, opts);
    stats.deals += 1;
    stats.sweeps += swept(&result);
    stats.baazis += 1;
    let winner = result.baazi.unwrap();
    assert_eq!(result.after.baazis[winner.index()], u16::from(opts.baazis));
    assert!(result.after.baazis[winner.other().index()] < u16::from(opts.baazis));
    assert_eq!(
        result.after.baazis.iter().sum::<u16>() as usize,
        stats.baazis
    );
    stats
}

#[test]
fn four_players_play_whole_matches() {
    let mut any = Stats::default();
    for seed in 1..=6 {
        let stats = play_game(4, SeepOptions::default(), seed);
        any.redeals += stats.redeals;
        any.houses |= stats.houses;
        any.sweeps += stats.sweeps;
        any.deals += stats.deals;
    }
    assert!(any.houses && any.sweeps > 0, "{any:?}");
    assert!(any.deals > 6, "some match ran over several deals: {any:?}");
}

#[test]
fn two_players_play_whole_matches() {
    let mut deals = 0;
    for seed in 11..=14 {
        deals += play_game(2, SeepOptions::default(), seed).deals;
    }
    assert!(deals > 4, "{deals}");
}

#[test]
fn a_longer_match_runs_to_three_baazis() {
    let opts = SeepOptions {
        baazis: 3,
        ..SeepOptions::default()
    };
    let stats = play_game(4, opts, 31);
    assert!(stats.baazis >= 3 && stats.baazis <= 5, "{stats:?}");
}

#[test]
fn variants_play_whole_matches() {
    let opts = SeepOptions {
        scoring: Scoring::CardMajority,
        limited_houses: true,
        minimum_points: false,
        target_lead: 50,
        baazis: 2,
    };
    for seed in 21..=23 {
        play_game(4, opts, seed);
    }
}

/// A seed whose first four cards hold nothing above 8 is redealt with a fresh shuffle, by
/// the same dealer, with the match unchanged.
#[test]
fn a_bidder_without_a_high_card_is_redealt() {
    let redeals: u32 = (1..=40)
        .map(|seed| {
            let mut table = Table::new(4, SeepOptions::default(), seed);
            let legal = table.legal(Seat(0));
            if legal == [SeepAction::ThrowIn] {
                table.act(Seat(0), &SeepAction::ThrowIn);
                assert_eq!(table.room.hand_number(), 2);
                assert!(matches!(table.room.phase(), Phase::Playing));
                let v = table.view(Seat(0), &table.own(Seat(0)));
                assert_eq!((v.step, v.hand.len()), (Step::Bid, 4));
                assert_eq!((v.dealer, v.bidder), (Seat(3), Seat(0)));
                assert_eq!(v.score, SeepMatch::new(Seat(3)));
                assert!(v.shown.is_empty());
                1
            } else {
                assert!(legal.iter().all(|a| matches!(a, SeepAction::Bid(9..=13))));
                0
            }
        })
        .sum();
    assert!(redeals > 0);
}

/// A removed player aborts the deal; with three left the next deal cannot start.
#[test]
fn a_kick_aborts_the_deal_and_three_cannot_play_on() {
    let mut table = Table::new(4, SeepOptions::default(), 5);
    table.room.kick(Seat(2)).unwrap();
    assert_eq!(table.room.phase(), &Phase::HandAborted);
    table.room.next_hand().unwrap();
    assert!(matches!(
        table.room.phase(),
        Phase::Ended {
            reason: EndReason::HandStartFailed(_)
        }
    ));
}
