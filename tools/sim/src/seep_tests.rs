//! Simulator scenarios for Seep: seeded games over the insecure test dealer and over mental
//! dealing, with every peer agreeing after every step, card conservation and privacy.

use cipher_cards_core::{
    Card, Coins, DeckSpec, EndReason, GameId, Phase, RoomSettings, Seat, SeatSet,
};
use cipher_cards_dealer::{DealerMsg, HandSetup};
use cipher_cards_dealer_mental::{HandVerifier, OpenError};
use cipher_cards_seep::{Seep, SeepOptions, Step};

use crate::seep::{self, SeepBot, SeepSummary};
use crate::{Sim, SimConfig, SimError};

const MAX_MOVES: usize = 50_000;

/// A short match for mental dealing: every scored deal decides a baazi, and two win.
const SHORT: SeepOptions = SeepOptions {
    target_lead: 1,
    minimum_points: true,
    scoring: cipher_cards_seep::Scoring::Standard,
    limited_houses: false,
    baazis: 2,
};

fn sim(seats: u8, seed: u64, mental: bool, opts: SeepOptions) -> Sim {
    let settings = RoomSettings {
        game: GameId::new("seep").unwrap(),
        options: opts.to_bytes().unwrap(),
        starting_coins: Coins::ZERO,
        rejoin_timeout_secs: 60,
        shuffle_rounds: None,
        stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
        connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
    };
    let mut sim = Sim::new(
        SimConfig {
            seats,
            settings,
            seed,
            mental,
        },
        Box::new(Seep::plugin()),
    )
    .unwrap();
    sim.start().unwrap();
    sim
}

/// The game is over everywhere, the match ran its course, and in every scored deal each
/// card of the pack ended in exactly one pile.
fn assert_finished(sim: &Sim, summary: &SeepSummary, opts: SeepOptions) {
    assert_eq!(
        *sim.replica().unwrap().room().phase(),
        Phase::Ended {
            reason: EndReason::GameOver
        }
    );
    sim.agreement().unwrap();
    let mut deck = DeckSpec::SINGLE.cards();
    deck.sort();
    for r in &summary.results {
        let mut cards: Vec<Card> = r
            .captured
            .iter()
            .flat_map(|pile| pile.values().copied())
            .chain(r.unclaimed.values().copied())
            .collect();
        cards.sort();
        assert_eq!(cards, deck);
        assert!(r.forfeited_houses.is_empty());
    }
    let last = summary.results.last().unwrap().after;
    assert_eq!(last.baazis.iter().max(), Some(&u16::from(opts.baazis)));
    // One co-signed checkpoint per hand: each redeal and each deal played.
    let hands = (summary.redeals + summary.deals) as usize;
    assert_eq!(sim.checkpoints().len(), hands);
}

#[test]
fn seeded_seep_games_agree_and_checkpoint() {
    let opts = SeepOptions::default();
    for (seats, seed) in [(4, 1), (4, 2), (2, 3)] {
        let mut s = sim(seats, seed, false, opts);
        let summary = seep::play(&mut s, &mut SeepBot::new(seed), MAX_MOVES, |_| Ok(())).unwrap();
        assert_finished(&s, &summary, opts);
        // Two actions per play (play a card, then resolve it), plus the bid.
        assert!(
            summary.moves > 2 * 48 * summary.deals as usize,
            "{summary:?}"
        );

        let mut again = sim(seats, seed, false, opts);
        let replay =
            seep::play(&mut again, &mut SeepBot::new(seed), MAX_MOVES, |_| Ok(())).unwrap();
        assert_eq!(replay, summary);
        assert_eq!(
            again.replica().unwrap().log().head(),
            s.replica().unwrap().log().head()
        );
    }
}

/// The current hand's dealer transcript checked from the log alone, as a spectator would.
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

/// Cards reached only their owners: each seat's private cards are exactly the face-down
/// cards its view shows in its hand, no other seat holds them, and nobody can open a held
/// card from the logged shares, which lack exactly the owner's.
fn assert_private_cards(sim: &Sim, seats: u8) -> Result<(), SimError> {
    assert_eq!(sim.network().stats().private, 0);
    let public = public_hand(sim);
    let all = SeatSet::first_n(seats);
    let mut held = Vec::new();
    for s in 0..seats {
        let seat = Seat(s);
        let view = seep::view(sim, seat)?;
        let own = sim.peer(seat)?.hand();
        for (slot, card) in view
            .hand
            .iter()
            .filter(|(slot, _)| !view.shown.contains_key(slot))
        {
            assert_eq!(own.get(*slot), Some(*card));
            let others: SeatSet = all.iter().filter(|&o| o != seat).collect();
            assert_eq!(public.sharers(*slot), others, "{slot}");
            assert!(matches!(
                public.open(*slot),
                Err(OpenError::MissingShares { seats, .. }) if seats == [seat].into_iter().collect()
            ));
            held.push(*slot);
        }
        // Whatever else the seat knows privately has since been played face up.
        for (slot, card) in own.iter().filter(|(slot, _)| !view.hand.contains_key(slot)) {
            assert_eq!(public.open(slot), Ok(card), "{slot}");
        }
    }
    let distinct: std::collections::BTreeSet<_> = held.iter().collect();
    assert_eq!(distinct.len(), held.len());
    Ok(())
}

#[test]
fn mental_seep_deals_keep_cards_private_and_conserve_the_pack() {
    for (seats, seed) in [(4, 41), (2, 42)] {
        let mut s = sim(seats, seed, true, SHORT);
        let mut checks = 0;
        let summary = seep::play(&mut s, &mut SeepBot::new(seed), MAX_MOVES, |sim| {
            let view = seep::view(sim, sim.sequencer())?;
            // Right after the full deal, and (with two players) after the second hands.
            let fresh = matches!(view.plays, 1 | 24 | 47) && view.step == Step::Play;
            if fresh {
                assert_private_cards(sim, seats)?;
                checks += 1;
            }
            Ok(())
        })
        .unwrap();
        assert_finished(&s, &summary, SHORT);
        assert!(summary.deals >= 2, "{summary:?}");
        assert!(checks >= 3 * summary.deals, "{checks} privacy checks");
        assert_eq!(s.network().stats().private, 0);
        // Every card of the last deal has been opened through the log by the end.
        let public = public_hand(&s);
        for slot in (0..52).map(cipher_cards_core::SlotId) {
            assert!(public.open(slot).is_ok(), "{slot}");
        }
        for cp in s.checkpoints() {
            assert_eq!(cp.sigs.len(), usize::from(seats));
        }
    }
}

/// Seats swapped in the lobby change the partnerships: after swapping seats 1 and 2 (and
/// then the host with seat 3), the players who joined first and second are partners.
/// Mental dealing, so every dealer deals as its new seat; the match plays to the end.
#[test]
fn seats_swapped_in_the_lobby_set_the_partnerships() {
    let settings = RoomSettings {
        game: GameId::new("seep").unwrap(),
        options: SHORT.to_bytes().unwrap(),
        starting_coins: Coins::ZERO,
        rejoin_timeout_secs: 60,
        shuffle_rounds: None,
        stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
        connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
    };
    let config = SimConfig {
        seats: 4,
        settings,
        seed: 43,
        mental: true,
    };
    let mut s = Sim::new(config, Box::new(Seep::plugin())).unwrap();
    s.swap_seats(Seat(1), Seat(2)).unwrap();
    s.swap_seats(Seat(0), Seat(3)).unwrap();
    assert_eq!(s.sequencer(), Seat(3));
    let key = |seat: u8| s.peer(Seat(seat)).unwrap().session().verifying_key();
    let joined = |i: u8| cipher_cards_protocol::testing::test_key(i).verifying_key();
    assert_eq!(
        [key(0), key(1), key(2), key(3)],
        [joined(3), joined(2), joined(1), joined(0)]
    );
    // Not the host, or not seated: refused everywhere, nothing changes.
    let refused = s.sequence(
        Seat(0),
        &cipher_cards_protocol::RoomInput::SwapSeats(Seat(1), Seat(2)),
    );
    assert!(
        matches!(refused, Err(SimError::Rejected { .. })),
        "{refused:?}"
    );
    assert!(s.swap_seats(Seat(3), Seat(9)).is_err());
    s.start().unwrap();
    let view = seep::view(&s, Seat(3)).unwrap();
    // Seats 3 and 1 hold the first two joiners' keys: one side.
    assert!(
        view.teams.iter().any(|t| t == &[Seat(1), Seat(3)]),
        "{:?}",
        view.teams
    );
    let summary = seep::play(&mut s, &mut SeepBot::new(43), MAX_MOVES, |_| Ok(())).unwrap();
    assert_finished(&s, &summary, SHORT);
    for cp in s.checkpoints() {
        assert_eq!(cp.sigs.len(), 4);
    }
}
