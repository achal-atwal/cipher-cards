//! Simulator scenarios for private card hand-overs ([`Effect::Transfer`]) over "pass", a
//! tiny test game: each seat is dealt two face-down cards; a holder may give one card or its
//! whole hand to another seat, or show a card; any seat may end the game. Run over the
//! insecure test dealer and over mental dealing, checking that a handed-over card reaches
//! only its new holder — no third seat and no spectator replaying the log learns it — and
//! that a bad hand-over is rejected by everyone and blames its sender.

use std::collections::BTreeMap;

use cipher_cards_core::{
    Card, CoinBalances, Coins, DealStep, DealerTask, DeckSpec, Effect, GameId, GameMeta, GameRules,
    Phase, PrivateHand, Revealed, RoomError, RoomSettings, RuleError, RulesPlugin, Seat, SeatSet,
    SlotId, Transfer,
};
use cipher_cards_dealer::{DealerMsg, HandSetup};
use cipher_cards_dealer_mental::{HandVerifier, MentalMsg, OpenError, TransferMsg};
use cipher_cards_protocol::{KickReason, ProtocolError, RoomInput};
use cipher_cards_session::SessionError;
use serde::{Deserialize, Serialize};

use crate::{Fault, Sim, SimConfig, SimError};

/// A pass move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum PassAction {
    /// Hand one held card to another seat.
    Give { slot: SlotId, to: Seat },
    /// Hand every held card to another seat.
    GiveAll { to: Seat },
    /// Turn a held card face up.
    Show(SlotId),
    /// End the game.
    End,
}

impl PassAction {
    fn to_bytes(self) -> Vec<u8> {
        postcard::to_allocvec(&self).unwrap()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PassState {
    seats: SeatSet,
    holders: BTreeMap<SlotId, Seat>,
    shown: BTreeMap<SlotId, Card>,
    awaiting: Option<SlotId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PassView {
    own: BTreeMap<SlotId, Card>,
    holders: BTreeMap<SlotId, Seat>,
    shown: BTreeMap<SlotId, Card>,
}

#[derive(Clone, Copy, Debug)]
struct Pass;

impl GameRules for Pass {
    type State = PassState;
    type Action = PassAction;
    type View = PassView;
    type Options = ();

    fn meta(&self) -> GameMeta {
        GameMeta::new(
            GameId::new("pass").unwrap(),
            "Pass",
            2,
            10,
            false,
            DeckSpec::SINGLE,
        )
        .unwrap()
    }

    fn new_hand(&self, _: &(), seats: &SeatSet, _: &CoinBalances) -> Result<PassState, RuleError> {
        let holders = seats
            .iter()
            .zip(0u16..)
            .flat_map(|(seat, i)| [(SlotId(2 * i), seat), (SlotId(2 * i + 1), seat)])
            .collect();
        Ok(PassState {
            seats: seats.clone(),
            holders,
            shown: BTreeMap::new(),
            awaiting: None,
        })
    }

    fn deal_plan(&self, s: &PassState) -> Vec<DealStep> {
        s.holders
            .iter()
            .map(|(&slot, &seat)| DealStep::private(slot, seat))
            .collect()
    }

    fn legal_actions(&self, _: &PassState, _: Seat, _: &PrivateHand) -> Vec<PassAction> {
        Vec::new()
    }

    fn apply(
        &self,
        s: &mut PassState,
        seat: Seat,
        a: &PassAction,
    ) -> Result<Vec<Effect>, RuleError> {
        let illegal = || RuleError::IllegalAction(format!("{a:?}"));
        if s.awaiting.is_some() {
            return Err(illegal());
        }
        let held =
            |slot: SlotId| s.holders.get(&slot) == Some(&seat) && !s.shown.contains_key(&slot);
        let valid_to = |to: Seat| to != seat && s.seats.contains(to);
        match *a {
            PassAction::Give { slot, to } if held(slot) && valid_to(to) => {
                s.holders.insert(slot, to);
                Ok(vec![Effect::Transfer(vec![Transfer::new(slot, seat, to)])])
            }
            PassAction::GiveAll { to } if valid_to(to) => {
                let slots: Vec<SlotId> = s
                    .holders
                    .keys()
                    .copied()
                    .filter(|&slot| held(slot))
                    .collect();
                let moves = slots
                    .iter()
                    .map(|&slot| Transfer::new(slot, seat, to))
                    .collect();
                for slot in slots {
                    s.holders.insert(slot, to);
                }
                Ok(vec![Effect::Transfer(moves)])
            }
            PassAction::Show(slot) if held(slot) => {
                s.awaiting = Some(slot);
                Ok(vec![Effect::Reveal(vec![slot])])
            }
            PassAction::End => Ok(vec![Effect::HandOver { game_over: true }]),
            _ => Err(illegal()),
        }
    }

    fn on_reveal(&self, s: &mut PassState, cards: &Revealed) -> Result<Vec<Effect>, RuleError> {
        let slot = s.awaiting.take().ok_or(RuleError::UnexpectedReveal)?;
        let card = cards.get(slot).ok_or(RuleError::MissingCard(slot))?;
        s.shown.insert(slot, card);
        Ok(Vec::new())
    }

    fn view(&self, s: &PassState, seat: Seat, own: &PrivateHand) -> PassView {
        PassView {
            own: s
                .holders
                .iter()
                .filter(|&(_, &holder)| holder == seat)
                .filter_map(|(&slot, _)| own.get(slot).map(|card| (slot, card)))
                .collect(),
            holders: s.holders.clone(),
            shown: s.shown.clone(),
        }
    }
}

fn sim(seats: u8, seed: u64, mental: bool) -> Sim {
    let settings = RoomSettings {
        game: GameId::new("pass").unwrap(),
        options: postcard::to_allocvec(&()).unwrap(),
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
    let mut sim = Sim::new(config, Box::new(RulesPlugin::new(Pass))).unwrap();
    sim.start().unwrap();
    sim
}

fn view(sim: &Sim, seat: Seat) -> PassView {
    postcard::from_bytes(&sim.view(seat).unwrap()).unwrap()
}

/// The hand's dealer transcript checked from the log alone, as a spectator would.
fn public_hand(sim: &Sim) -> HandVerifier {
    let replica = sim.replica().unwrap();
    let setup = HandSetup::for_room(replica.room()).unwrap().unwrap();
    let hand = setup.hand;
    let mut public = HandVerifier::new(replica.room_id().0, setup);
    for (from, body) in replica.dealer_messages(hand).unwrap() {
        public.receive(from, &DealerMsg { hand, body }).unwrap();
    }
    public
}

/// Every face-down card is in exactly its holder's private hand and in no other seat's;
/// every seat's view of the holders agrees. Returns the cards by slot.
fn assert_held_by_holders(sim: &Sim, seats: u8) -> BTreeMap<SlotId, Card> {
    let state = view(sim, Seat(0));
    let mut cards = BTreeMap::new();
    for seat in (0..seats).map(Seat) {
        let view = view(sim, seat);
        assert_eq!(view.holders, state.holders);
        let own = sim.peer(seat).unwrap().hand();
        for (&slot, &holder) in &state.holders {
            if state.shown.contains_key(&slot) {
                continue;
            }
            if holder == seat {
                let card = own
                    .get(slot)
                    .unwrap_or_else(|| panic!("{seat} lacks {slot}"));
                assert_eq!(view.own.get(&slot), Some(&card));
                cards.insert(slot, card);
            } else {
                assert_eq!(own.get(slot), None, "{seat} still has {slot}");
            }
        }
    }
    cards
}

/// With mental dealing nothing travels privately, and the logged transcript cannot open any
/// face-down card: each lacks exactly its holder's share (of the deck card, or of the
/// handed-over ciphertext). Shown cards open to what the game recorded.
fn assert_log_hides_held_cards(sim: &Sim) {
    assert_eq!(sim.network().stats().private, 0);
    let public = public_hand(sim);
    let state = view(sim, Seat(0));
    for (&slot, &holder) in &state.holders {
        match state.shown.get(&slot) {
            Some(&card) => assert_eq!(public.open(slot), Ok(card), "{slot}"),
            None => assert_eq!(
                public.open(slot),
                Err(OpenError::MissingShares {
                    slot,
                    seats: SeatSet::from_iter([holder]),
                }),
                "{slot}"
            ),
        }
    }
}

fn give(sim: &mut Sim, seat: Seat, slot: SlotId, to: Seat) {
    sim.act(seat, &PassAction::Give { slot, to }.to_bytes())
        .unwrap();
}

#[test]
fn handed_over_cards_reach_only_their_new_holder() {
    for mental in [false, true] {
        let mut s = sim(3, 7, mental);
        let dealt = assert_held_by_holders(&s, 3);
        let private_before = s.network().stats().private;

        // Seat 0 gives a card to seat 1, which passes it on to seat 2.
        give(&mut s, Seat(0), SlotId(0), Seat(1));
        let after = assert_held_by_holders(&s, 3);
        assert_eq!(after, dealt, "cards are only moved");
        assert_eq!(view(&s, Seat(1)).own.len(), 3);
        if mental {
            assert_log_hides_held_cards(&s);
            assert_eq!(public_hand(&s).holder(SlotId(0)), Some(Seat(1)));
        } else {
            // The trusted dealer sends the card to its new holder alone.
            assert_eq!(s.network().stats().private, private_before + 1);
        }
        give(&mut s, Seat(1), SlotId(0), Seat(2));
        assert_eq!(assert_held_by_holders(&s, 3), dealt);
        if mental {
            assert_log_hides_held_cards(&s);
        }

        // Seat 2 shows it: everyone learns the card it was dealt as.
        s.act(Seat(2), &PassAction::Show(SlotId(0)).to_bytes())
            .unwrap();
        for seat in (0..3).map(Seat) {
            assert_eq!(view(&s, seat).shown[&SlotId(0)], dealt[&SlotId(0)]);
        }
        if mental {
            assert_log_hides_held_cards(&s);
            assert!(public_hand(&s).held_share(SlotId(0)).is_some());
        }
        // A card handed over is still verified when it ends the game.
        s.act(Seat(1), &PassAction::End.to_bytes()).unwrap();
        s.agreement().unwrap();
        assert_eq!(s.checkpoints().len(), 1);
    }
}

#[test]
fn a_whole_hand_changes_holder_in_one_task() {
    for mental in [false, true] {
        let mut s = sim(4, 11, mental);
        let dealt = assert_held_by_holders(&s, 4);
        // Seat 3 takes seat 2's hand; then seat 0 and seat 3 trade single cards.
        s.act(Seat(2), &PassAction::GiveAll { to: Seat(3) }.to_bytes())
            .unwrap();
        assert!(view(&s, Seat(2)).own.is_empty());
        assert_eq!(view(&s, Seat(3)).own.len(), 4);
        give(&mut s, Seat(3), SlotId(4), Seat(0));
        give(&mut s, Seat(0), SlotId(1), Seat(3));
        assert_eq!(assert_held_by_holders(&s, 4), dealt);
        if mental {
            assert_log_hides_held_cards(&s);
        }
        for slot in [SlotId(4), SlotId(1)] {
            let holder = view(&s, Seat(0)).holders[&slot];
            s.act(holder, &PassAction::Show(slot).to_bytes()).unwrap();
            assert_eq!(view(&s, Seat(1)).shown[&slot], dealt[&slot]);
        }
        if mental {
            assert_log_hides_held_cards(&s);
        }
    }
}

fn transfer_of(seat: Seat, msg: &DealerMsg) -> TransferMsg {
    match MentalMsg::from_dealer_msg(seat, msg).unwrap() {
        MentalMsg::Transfer(transfer) => transfer,
        other => panic!("not a transfer: {other:?}"),
    }
}

#[test]
fn bad_hand_overs_are_rejected_by_everyone_and_blame_the_sender() {
    let mut s = sim(3, 13, true);
    let dealt = assert_held_by_holders(&s, 3);
    // Seat 1 gives slot 2 to seat 2, without running the dealer: the transfer is pending
    // and seat 1's hand-over is queued, not logged. Seat 0 (the sequencer) is a third party.
    let give = PassAction::Give {
        slot: SlotId(2),
        to: Seat(2),
    };
    s.sequence(Seat(1), &RoomInput::Act(give.to_bytes()))
        .unwrap();
    let task = DealerTask::Transfer(vec![Transfer::new(SlotId(2), Seat(1), Seat(2))]);
    assert_eq!(s.replica().unwrap().room().dealer_task(), Some(&task));
    let queued = s.peer(Seat(1)).unwrap().outbox().to_vec();
    let [queued] = queued.as_slice() else {
        panic!("seat 1's hand-over is due, got {queued:?}");
    };
    let honest = transfer_of(Seat(1), queued);
    assert_eq!(honest.handovers.len(), 1);
    let with = |change: &dyn Fn(&mut TransferMsg)| {
        let mut t = honest.clone();
        change(&mut t);
        MentalMsg::Transfer(t)
            .to_dealer_msg(Seat(1), 1)
            .unwrap()
            .body
    };
    let other_ciphertext = {
        let deck = s.peer(Seat(0)).unwrap().dealer().unwrap().deck().unwrap();
        *deck.get(SlotId(5)).unwrap()
    };
    let bad_proof = "slot 2: hand-over: decryption share proof does not verify";
    let cases: Vec<(u8, Vec<u8>, &str)> = vec![
        (
            1,
            with(&|t| t.handovers[0].proof.key_response[0] ^= 1),
            bad_proof,
        ),
        (
            1,
            with(&|t| t.handovers[0].ciphertext = other_ciphertext),
            bad_proof,
        ),
        // Bound to its receiver: the same hand-over redirected to seat 0.
        (1, with(&|t| t.handovers[0].to = Seat(0)), bad_proof),
        (
            1,
            with(&|t| t.handovers[0].to = Seat(1)),
            "slot 2 cannot go to seat 1",
        ),
        (1, with(&|t| t.handovers.clear()), "no hand-overs"),
        (
            1,
            with(&|t| t.handovers.push(t.handovers[0].clone())),
            "slot 2 appears twice",
        ),
        // A third party cannot hand over a card it does not hold.
        (
            0,
            queued.body.clone(),
            "seat 0 does not hold slot 2 face down",
        ),
    ];
    for (seat, body, reason) in cases {
        let report = s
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
        // Seat 1's dealer already applied its own hand-over when it made it, so it is a
        // step ahead of the log and may name another reason; it still rejects.
        assert!(matches!(
            report.peers[&Seat(1)],
            ProtocolError::Dealer { .. }
        ));
    }
    // Nothing moved; the honest hand-over completes the task.
    assert_eq!(s.peer(Seat(2)).unwrap().hand().get(SlotId(2)), None);
    s.run_dealer().unwrap();
    assert_eq!(s.replica().unwrap().room().dealer_task(), None);
    assert_eq!(assert_held_by_holders(&s, 3), dealt);
    assert_log_hides_held_cards(&s);
}

#[test]
fn a_held_back_hand_over_stalls_the_room_until_it_arrives() {
    let mut s = sim(3, 17, true);
    s.hold_dealer(Seat(1), true).unwrap();
    give(&mut s, Seat(1), SlotId(2), Seat(2));
    let task = DealerTask::Transfer(vec![Transfer::new(SlotId(2), Seat(1), Seat(2))]);
    assert_eq!(s.replica().unwrap().room().dealer_task(), Some(&task));
    let wait = s.dealer_wait(Seat(0)).unwrap().unwrap();
    assert_eq!(wait.seats, SeatSet::from_iter([Seat(1)]));
    // No action is accepted while the card is in flight (nor signed by an honest seat).
    let err = s
        .sequence(Seat(2), &RoomInput::Act(PassAction::End.to_bytes()))
        .unwrap_err();
    assert!(
        matches!(
            err,
            SimError::Session {
                error: SessionError::Rejected(ProtocolError::Room(RoomError::AwaitingDealer)),
                ..
            }
        ),
        "{err:?}"
    );
    s.hold_dealer(Seat(1), false).unwrap();
    s.run_dealer().unwrap();
    assert_eq!(s.replica().unwrap().room().dealer_task(), None);
    assert!(s.peer(Seat(2)).unwrap().hand().get(SlotId(2)).is_some());
    assert_log_hides_held_cards(&s);
}

#[test]
fn a_seat_withholding_or_faking_a_hand_over_is_kicked() {
    // Withheld past the stall deadline.
    let mut s = sim(3, 19, true);
    s.hold_dealer(Seat(1), true).unwrap();
    give(&mut s, Seat(1), SlotId(2), Seat(2));
    let deadline = s.dealer_wait(Seat(0)).unwrap().unwrap().deadline;
    s.advance(deadline);
    assert_eq!(s.kick(Seat(1)).unwrap().body.reason, KickReason::Stall);
    let room = s.replica().unwrap().room();
    assert_eq!(*room.phase(), Phase::HandAborted);
    assert!(room.removed().contains(Seat(1)));

    // Faked: the rejected, signed hand-over is evidence for an immediate kick.
    let mut s = sim(3, 23, true);
    s.hold_dealer(Seat(1), true).unwrap();
    give(&mut s, Seat(1), SlotId(2), Seat(2));
    let queued = s.peer(Seat(1)).unwrap().outbox()[0].clone();
    let mut fake = transfer_of(Seat(1), &queued);
    fake.handovers[0].proof.nonce_response[0] ^= 1;
    s.inject(Fault::DealerMessage {
        seat: Seat(1),
        hand: 1,
        body: MentalMsg::Transfer(fake)
            .to_dealer_msg(Seat(1), 1)
            .unwrap()
            .body,
    })
    .unwrap();
    let kicked = s.kick(Seat(1)).unwrap();
    assert!(matches!(
        kicked.body.reason,
        KickReason::BadDealerMessage(_)
    ));
    let room = s.replica().unwrap().room();
    assert_eq!(*room.phase(), Phase::HandAborted);
    assert!(room.removed().contains(Seat(1)));
    // The game goes on without it.
    s.next_hand().unwrap();
    let holders: SeatSet = view(&s, Seat(0)).holders.into_values().collect();
    assert_eq!(holders, SeatSet::from_iter([Seat(0), Seat(2)]));
    give(&mut s, Seat(2), SlotId(2), Seat(0));
    assert_eq!(view(&s, Seat(0)).own.len(), 3);
    assert_log_hides_held_cards(&s);
}
