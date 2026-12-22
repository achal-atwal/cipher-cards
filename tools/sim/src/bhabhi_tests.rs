//! Simulator scenarios for Bhabhi: seeded games over the insecure test dealer and over mental
//! dealing, with every peer agreeing after every step, card conservation and privacy.

use cipher_cards_bhabhi::{Bhabhi, BhabhiOptions, LastCard};
use cipher_cards_core::{Coins, EndReason, GameId, Phase, RoomSettings, Seat, SeatSet};
use cipher_cards_dealer::{DealerMsg, HandSetup};
use cipher_cards_dealer_mental::{HandVerifier, OpenError};

use crate::bhabhi::{self, BhabhiBot, BhabhiSummary};
use crate::{Sim, SimConfig, SimError};

const MAX_MOVES: usize = 50_000;

fn sim(seats: u8, seed: u64, mental: bool, opts: BhabhiOptions) -> Sim {
    let settings = RoomSettings {
        game: GameId::new("bhabhi").unwrap(),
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
        Box::new(Bhabhi::plugin()),
    )
    .unwrap();
    sim.start().unwrap();
    sim
}

/// Every card is in a hand, the trick or the waste pile, and each seat's view differs from
/// the sequencer's only in its own hand.
fn conserved(sim: &Sim, seats: u8) -> Result<(), SimError> {
    let mut public = bhabhi::view(sim, sim.sequencer())?;
    public.hand.clear();
    let in_play = public.hand_sizes.values().sum::<u16>()
        + u16::try_from(public.trick.len()).unwrap()
        + public.waste;
    assert_eq!(in_play, 52);
    for seat in (0..seats).map(Seat) {
        let mut view = bhabhi::view(sim, seat)?;
        assert_eq!(usize::from(view.hand_sizes[&seat]), view.hand.len());
        view.hand.clear();
        assert_eq!(view, public);
    }
    Ok(())
}

/// The game is over everywhere with one loser, everyone else got away, and the room's only
/// hand was co-signed by every seat.
fn assert_finished(sim: &Sim, summary: &BhabhiSummary, seats: u8) {
    assert_eq!(
        *sim.replica().unwrap().room().phase(),
        Phase::Ended {
            reason: EndReason::GameOver
        }
    );
    sim.agreement().unwrap();
    assert_eq!(summary.away.len() + 1, usize::from(seats));
    assert!(!summary.away.contains(&summary.loser));
    assert_eq!(sim.checkpoints().len(), 1);
    assert_eq!(sim.checkpoints()[0].sigs.len(), usize::from(seats));
}

#[test]
fn seeded_bhabhi_games_agree_and_replay() {
    let cases = [
        (3, 1, BhabhiOptions::default()),
        (5, 2, BhabhiOptions::default()),
        (
            8,
            3,
            BhabhiOptions {
                last_card: LastCard::GetAway,
                ..Default::default()
            },
        ),
        (
            4,
            4,
            BhabhiOptions {
                last_card: LastCard::DrawNext,
                ..Default::default()
            },
        ),
    ];
    let (mut pickups, mut draws, mut waste_draws) = (0, 0, 0);
    for (seats, seed, opts) in cases {
        let mut s = sim(seats, seed, false, opts);
        let summary = bhabhi::play(&mut s, &mut BhabhiBot::new(seed), MAX_MOVES, |sim| {
            conserved(sim, seats)
        })
        .unwrap();
        assert_finished(&s, &summary, seats);
        assert!(summary.tricks > 1, "{summary:?}");
        pickups += summary.pickups;
        draws += summary.draws;
        waste_draws += summary.waste_draws;

        let mut again = sim(seats, seed, false, opts);
        let replay =
            bhabhi::play(&mut again, &mut BhabhiBot::new(seed), MAX_MOVES, |_| Ok(())).unwrap();
        assert_eq!(replay, summary);
        assert_eq!(
            again.replica().unwrap().log().head(),
            s.replica().unwrap().log().head()
        );
    }
    // A last card rarely wins a clean trick; these games draw from the waste pile (the
    // default; seeds found by search) and from the next player.
    let more = [29, 54].map(|seed| (seed, LastCard::Waste));
    let next = (10..20).map(|seed| (seed, LastCard::DrawNext));
    for (seed, last_card) in more.into_iter().chain(next) {
        let opts = BhabhiOptions {
            last_card,
            ..Default::default()
        };
        let mut s = sim(4, seed, false, opts);
        let summary =
            bhabhi::play(&mut s, &mut BhabhiBot::new(seed), MAX_MOVES, |_| Ok(())).unwrap();
        assert_finished(&s, &summary, 4);
        if opts.last_card == LastCard::DrawNext {
            assert_eq!(summary.waste_draws, 0);
        }
        pickups += summary.pickups;
        draws += summary.draws;
        waste_draws += summary.waste_draws;
    }
    assert!(
        pickups > 0 && draws > 0 && waste_draws > 0,
        "{pickups} pickups, {draws} draws, {waste_draws} waste draws"
    );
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

/// Cards reached only their holders: each seat's cards nobody has seen are exactly its own
/// private cards, and nobody can open them from the logged shares. A dealt card lacks
/// exactly its owner's share; a card from a taken hand lacks only its holder's share of the
/// handed-over ciphertext. Every other card it holds or held has since been turned up, and
/// can be opened.
fn assert_private_cards(sim: &Sim, seats: u8) -> Result<(), SimError> {
    assert_eq!(sim.network().stats().private, 0);
    let public = public_hand(sim);
    let all = SeatSet::first_n(seats);
    for seat in (0..seats).map(Seat) {
        let view = bhabhi::view(sim, seat)?;
        let own = sim.peer(seat)?.hand();
        let known = &view.known_held[&seat];
        for (slot, card) in view
            .hand
            .iter()
            .filter(|(slot, _)| !known.contains_key(slot))
        {
            assert_eq!(own.get(*slot), Some(*card));
            match public.holder(*slot) {
                Some(holder) => assert_eq!(holder, seat, "{slot}"),
                None => {
                    let others: SeatSet = all.iter().filter(|&o| o != seat).collect();
                    assert_eq!(public.sharers(*slot), others, "{slot}");
                }
            }
            assert!(matches!(
                public.open(*slot),
                Err(OpenError::MissingShares { seats, .. }) if seats == [seat].into_iter().collect()
            ));
        }
        for (slot, card) in own
            .iter()
            .filter(|(slot, _)| !view.hand.contains_key(slot) || known.contains_key(slot))
        {
            assert_eq!(public.open(slot), Ok(card), "{slot}");
        }
    }
    Ok(())
}

#[test]
fn mental_bhabhi_keeps_cards_private_and_conserves_the_pack() {
    // Seeds whose games draw from the waste pile (found by search), so the dealers' picks
    // are exercised and checked by every replica and from the log.
    for (seats, seed) in [(3, 10), (4, 2)] {
        let opts = BhabhiOptions::default();
        let mut s = sim(seats, seed, true, opts);
        let mut steps = 0;
        let summary = bhabhi::play(&mut s, &mut BhabhiBot::new(seed), MAX_MOVES, |sim| {
            if steps % 10 == 0 {
                assert_private_cards(sim, seats)?;
                conserved(sim, seats)?;
            }
            steps += 1;
            Ok(())
        })
        .unwrap();
        assert_finished(&s, &summary, seats);
        assert!(summary.waste_draws > 0, "{summary:?}");
        assert_private_cards(&s, seats).unwrap();
        assert_eq!(s.network().stats().private, 0);
    }
}

#[test]
fn taken_hands_move_privately_with_both_dealers() {
    let opts = BhabhiOptions {
        take_hand: true,
        ..Default::default()
    };
    let mut takes = 0;
    for (seats, seed) in [(4, 1), (6, 2), (10, 3)] {
        let mut s = sim(seats, seed, false, opts);
        let summary = bhabhi::play(&mut s, &mut BhabhiBot::new(seed), MAX_MOVES, |sim| {
            conserved(sim, seats)
        })
        .unwrap();
        assert_finished(&s, &summary, seats);
        takes += summary.takes;
        // The trusted dealer sent the deal plus one card for each face-down card taken.
        let stats = s.network().stats();
        assert_eq!(stats.private, 52 + stats.released);
        assert_eq!(summary.takes > 0, stats.released > 0, "{summary:?}");
    }
    assert!(takes > 0, "nobody took a hand");

    let (seats, seed) = (4, 4);
    let mut s = sim(seats, seed, true, opts);
    let mut steps = 0;
    let summary = bhabhi::play(&mut s, &mut BhabhiBot::new(seed), MAX_MOVES, |sim| {
        if steps % 5 == 0 {
            assert_private_cards(sim, seats)?;
            conserved(sim, seats)?;
        }
        steps += 1;
        Ok(())
    })
    .unwrap();
    assert_finished(&s, &summary, seats);
    assert!(summary.takes > 0, "{summary:?}");
    assert_private_cards(&s, seats).unwrap();
    assert_eq!(s.network().stats().private, 0);
}
