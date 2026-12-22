//! Dealer driven through a [`Room`] and through protocol [`Replica`]s with the high-card
//! test game.

use std::collections::BTreeMap;

use cipher_cards_core::testing::{HighCard, HighCardAction, HighCardOptions, HighCardView};
use cipher_cards_core::{
    Card, Coins, GameId, GameInstance, Phase, PrivateHand, Revealed, Room, RoomSettings, Seat,
    SlotId,
};
use cipher_cards_protocol::testing::{test_key, test_name};
use cipher_cards_protocol::{Replica, RoomGenesis, RoomInput, SignedEnvelope};

use crate::{Dealer, DealerInput, DealerOutput, HandSetup, InsecureTestDealer};

const SEED: [u8; 32] = [9; 32];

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

fn act(a: HighCardAction) -> Vec<u8> {
    a.to_bytes().unwrap()
}

/// What the session does around a dealer: shuffles at each new hand, passes the room's
/// front task, routes private cards to their seat's hand and returns the public cards.
struct Driver {
    dealer: Box<dyn Dealer>,
    shuffled: Option<u32>,
    hands: BTreeMap<Seat, PrivateHand>,
    /// Every card delivered privately, by recipient.
    delivered: Vec<(Seat, SlotId, Card)>,
}

impl Driver {
    fn new() -> Self {
        Driver {
            dealer: Box::new(InsecureTestDealer::new(SEED)),
            shuffled: None,
            hands: BTreeMap::new(),
            delivered: Vec::new(),
        }
    }

    /// Runs the room's front dealer task, if any, and returns its public cards.
    fn step(&mut self, room: &Room) -> Option<Revealed> {
        let task = room.dealer_task()?.clone();
        if self.shuffled != Some(room.hand_number()) {
            let setup = HandSetup::for_room(room).unwrap().unwrap();
            assert_eq!(Some(setup.shuffle_rounds), room.shuffle_rounds());
            assert!(self
                .dealer
                .handle(DealerInput::Shuffle(setup))
                .unwrap()
                .is_empty());
            self.shuffled = Some(room.hand_number());
            self.hands.clear();
        }
        let mut done = None;
        for out in self.dealer.handle(DealerInput::Task(task)).unwrap() {
            match out {
                DealerOutput::Private { seat, slot, card } => {
                    self.hands.entry(seat).or_default().insert(slot, card);
                    self.delivered.push((seat, slot, card));
                }
                DealerOutput::Released { seat, slot } => {
                    self.hands.entry(seat).or_default().remove(slot);
                }
                DealerOutput::Done(cards) => done = Some(cards),
                DealerOutput::Send(msg) => panic!("test dealer sent {msg:?}"),
            }
        }
        done
    }

    fn hand(&self, seat: Seat) -> PrivateHand {
        self.hands.get(&seat).cloned().unwrap_or_default()
    }
}

fn view(game: &dyn GameInstance, seat: Seat, own: &PrivateHand) -> HighCardView {
    postcard::from_bytes(&game.view(seat, own).unwrap()).unwrap()
}

#[test]
fn high_card_hand_through_room_and_dealer() {
    let plugin = HighCard::plugin();
    let mut room = Room::new(settings(), test_name(0));
    room.join(test_name(1)).unwrap();
    room.join(test_name(2)).unwrap();
    room.start(Seat(0), &plugin).unwrap();
    let mut driver = Driver::new();
    let mut public = Vec::new();
    let mut run_task = |room: &mut Room, driver: &mut Driver| {
        let cards = driver.step(room).unwrap();
        public.extend(cards.iter());
        room.dealer_done(&cards).unwrap();
    };

    run_task(&mut room, &mut driver);
    assert_eq!(*room.phase(), Phase::Playing);
    // Each seat holds exactly its own card, and only it sees it.
    let cards: Vec<Card> = (0..3)
        .map(|s| {
            let hand = driver.hand(Seat(s));
            assert_eq!(hand.len(), 1);
            let card = hand.iter().next().unwrap().1;
            let game = room.game().unwrap();
            assert_eq!(view(game, Seat(s), &hand).own_card, Some(card));
            card
        })
        .collect();
    assert_eq!(driver.delivered.len(), 3);
    assert!(driver
        .delivered
        .iter()
        .all(|&(seat, slot, _)| usize::from(slot.index()) == usize::from(seat.0)));

    // Seat 0 shows, seat 1 folds, seat 2 shows.
    room.act(Seat(0), &act(HighCardAction::Show)).unwrap();
    run_task(&mut room, &mut driver);
    room.act(Seat(1), &act(HighCardAction::Fold)).unwrap();
    room.act(Seat(2), &act(HighCardAction::Show)).unwrap();
    run_task(&mut room, &mut driver);
    let key = |c: Card| (c.rank, c.suit);
    let winner = if key(cards[0]) > key(cards[2]) { 0 } else { 2 };
    // Hand over: the room went on to hand 2, whose deal the dealer still has to do.
    assert_eq!(room.hand_number(), 2);
    assert_eq!(room.balances().get(Seat(winner)), Some(Coins::new(120)));
    assert_eq!(room.balances().get(Seat(1)), Some(Coins::new(90)));

    run_task(&mut room, &mut driver);
    assert_eq!(*room.phase(), Phase::Playing);
    // Only the shown cards ever became public; the folded card did not.
    assert_eq!(public, [(SlotId(0), cards[0]), (SlotId(2), cards[2])]);
    // Hand 2 is a fresh shuffle delivered to the same three seats.
    assert_eq!(driver.delivered.len(), 6);
    let hand2: Vec<Card> = driver.delivered[3..].iter().map(|d| d.2).collect();
    assert_ne!(hand2, cards);
}

/// The sequencer's session runs the dealer; every peer verifies the signed `DealerDone`.
#[test]
fn dealer_through_signed_envelopes_and_replicas() {
    let plugin = HighCard::plugin();
    let genesis = RoomGenesis::new(
        settings(),
        test_key(0).verifying_key(),
        test_name(0),
        [3; 16],
    );
    let mut peers: Vec<Replica> = (0..2)
        .map(|_| Replica::new(genesis.clone()).unwrap())
        .collect();
    let mut driver = Driver::new();
    let mut send = |peers: &mut Vec<Replica>, seat: u8, input: RoomInput| {
        let env = peers[0]
            .sign_next(&test_key(seat), Seat(seat), &input)
            .unwrap();
        let wire = SignedEnvelope::from_bytes(&env.to_bytes().unwrap()).unwrap();
        for peer in peers.iter_mut() {
            peer.receive(&wire, &[&plugin]).unwrap();
        }
    };
    let run_dealer = |peers: &mut Vec<Replica>,
                      driver: &mut Driver,
                      send: &mut dyn FnMut(&mut Vec<Replica>, u8, RoomInput)| {
        while let Some(cards) = driver.step(peers[0].room()) {
            send(peers, 0, RoomInput::DealerDone(cards));
        }
    };

    send(
        &mut peers,
        1,
        RoomInput::Join {
            key: test_key(1).verifying_key(),
            name: test_name(1),
        },
    );
    send(&mut peers, 0, RoomInput::Start);
    for _ in 0..2 {
        run_dealer(&mut peers, &mut driver, &mut send);
        send(&mut peers, 0, RoomInput::Act(act(HighCardAction::Fold)));
        send(&mut peers, 1, RoomInput::Act(act(HighCardAction::Show)));
    }
    run_dealer(&mut peers, &mut driver, &mut send);
    assert_eq!(peers[0].room().hand_number(), 3);
    assert_eq!(
        peers[1].room().balances().get(Seat(1)),
        Some(Coins::new(120))
    );
    assert_eq!(
        peers[0].room().state_hash().unwrap(),
        peers[1].room().state_hash().unwrap()
    );

    // No private card that was never shown appears in the log: every logged reveal is
    // exactly one of seat 1's shown slots.
    let mut logged = Vec::new();
    for entry in peers[0].log().entries() {
        let env = SignedEnvelope::from_entry(entry).unwrap();
        if let RoomInput::DealerDone(cards) = RoomInput::from_bytes(&env.payload).unwrap() {
            logged.extend(cards.iter());
        }
    }
    let shown: Vec<(SlotId, Card)> = driver
        .delivered
        .iter()
        .filter(|d| d.0 == Seat(1))
        .take(2)
        .map(|d| (d.1, d.2))
        .collect();
    assert_eq!(logged, shown);

    // A late peer rebuilds the same room from the log alone.
    let late = Replica::replay(genesis, peers[0].log().entries(), &[&plugin]).unwrap();
    assert_eq!(
        late.room().state_hash().unwrap(),
        peers[0].room().state_hash().unwrap()
    );
}
