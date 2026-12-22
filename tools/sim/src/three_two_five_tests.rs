//! Simulator scenarios for 3-2-5: seeded matches over the insecure test dealer and over
//! mental dealing with the 30-card stripped pack, with every peer agreeing after every step,
//! card conservation and privacy.

use cipher_cards_core::{Coins, EndReason, GameId, Phase, RoomSettings, Seat, SeatSet};
use cipher_cards_dealer::{DealerMsg, HandSetup};
use cipher_cards_dealer_mental::{HandVerifier, OpenError};
use cipher_cards_three_two_five::{Exchange, Step, ThreeTwoFive, ThreeTwoFiveOptions, TRICKS};

use crate::three_two_five::{self, ThreeTwoFiveBot, ThreeTwoFiveSummary};
use crate::{Sim, SimConfig, SimError};

const MAX_MOVES: usize = 5_000;
const ALL: [Seat; 3] = [Seat(0), Seat(1), Seat(2)];

fn sim(seed: u64, mental: bool, opts: ThreeTwoFiveOptions) -> Sim {
    let settings = RoomSettings {
        game: GameId::new("three-two-five").unwrap(),
        options: opts.to_bytes().unwrap(),
        starting_coins: Coins::ZERO,
        rejoin_timeout_secs: 60,
        shuffle_rounds: None,
        stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
        connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
    };
    let mut sim = Sim::new(
        SimConfig {
            seats: 3,
            settings,
            seed,
            mental,
        },
        Box::new(ThreeTwoFive::plugin()),
    )
    .unwrap();
    sim.start().unwrap();
    sim
}

/// Every dealt card is in a hand, the trick or a finished trick, and each seat's view
/// differs from the sequencer's only in its own hand.
fn conserved(sim: &Sim) -> Result<(), SimError> {
    let mut public = three_two_five::view(sim, sim.sequencer())?;
    public.hand.clear();
    let held = usize::from(public.hand_sizes.values().sum::<u16>());
    let played = public.trick.len() + 3 * usize::from(public.tricks);
    let dealt = if public.step == Step::Trump { 15 } else { 30 };
    assert_eq!(held + played, dealt);
    for seat in ALL {
        let mut view = three_two_five::view(sim, seat)?;
        assert_eq!(usize::from(view.hand_sizes[&seat]), view.hand.len());
        view.hand.clear();
        assert_eq!(view, public);
    }
    Ok(())
}

/// The match is over everywhere after its deals, with ten points a deal, and every deal was
/// co-signed by every seat.
fn assert_finished(sim: &Sim, summary: &ThreeTwoFiveSummary, opts: ThreeTwoFiveOptions) {
    assert_eq!(
        *sim.replica().unwrap().room().phase(),
        Phase::Ended {
            reason: EndReason::GameOver
        }
    );
    sim.agreement().unwrap();
    assert_eq!(summary.score.deals, opts.deals);
    assert_eq!(
        summary.score.points.values().sum::<u16>(),
        u16::from(opts.deals) * u16::from(TRICKS)
    );
    assert_eq!(sim.checkpoints().len(), usize::from(opts.deals));
    assert!(sim.checkpoints().iter().all(|c| c.sigs.len() == 3));
    // A trump call and 30 cards a deal, and a pull and a card given back per card due.
    assert_eq!(summary.pulled, summary.due);
    assert_eq!(
        summary.moves,
        usize::from(opts.deals) * 31 + 2 * summary.pulled
    );
}

#[test]
fn seeded_three_two_five_matches_agree_and_replay() {
    let cases = [
        (1, ThreeTwoFiveOptions::default()),
        (
            2,
            ThreeTwoFiveOptions {
                deals: 3,
                exchange: Exchange::None,
            },
        ),
        (
            3,
            ThreeTwoFiveOptions {
                deals: 9,
                ..Default::default()
            },
        ),
    ];
    let mut pulled = 0;
    for (seed, opts) in cases {
        let mut s = sim(seed, false, opts);
        let summary = three_two_five::play(
            &mut s,
            &mut ThreeTwoFiveBot::new(seed),
            MAX_MOVES,
            conserved,
        )
        .unwrap();
        assert_finished(&s, &summary, opts);
        if opts.exchange == Exchange::None {
            assert_eq!(summary.pulled, 0);
        }
        pulled += summary.pulled;

        let mut again = sim(seed, false, opts);
        let replay = three_two_five::play(
            &mut again,
            &mut ThreeTwoFiveBot::new(seed),
            MAX_MOVES,
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(replay, summary);
        assert_eq!(
            again.replica().unwrap().log().head(),
            s.replica().unwrap().log().head()
        );
    }
    assert!(pulled > 0);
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

/// Cards reached only their holders: each seat's unplayed cards are exactly its own private
/// cards, and nobody can open them from the log. A dealt card lacks exactly its owner's
/// share; a pulled or given-back card lacks only its holder's share of the handed-over
/// ciphertext. Every card played this deal can be opened.
fn assert_private_cards(sim: &Sim) -> Result<(), SimError> {
    assert_eq!(sim.network().stats().private, 0);
    let public = public_hand(sim);
    let all = SeatSet::first_n(3);
    for seat in ALL {
        let view = three_two_five::view(sim, seat)?;
        let own = sim.peer(seat)?.hand();
        for (slot, card) in &view.hand {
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
        for (slot, card) in own.iter().filter(|(slot, _)| !view.hand.contains_key(slot)) {
            assert_eq!(public.open(slot), Ok(card), "{slot}");
        }
    }
    Ok(())
}

#[test]
fn mental_three_two_five_deals_the_stripped_pack_privately() {
    let opts = ThreeTwoFiveOptions {
        deals: 3,
        ..Default::default()
    };
    let seed = 5;
    let mut s = sim(seed, true, opts);
    let mut steps = 0;
    let summary = three_two_five::play(&mut s, &mut ThreeTwoFiveBot::new(seed), MAX_MOVES, |sim| {
        if steps % 7 == 0 {
            assert_private_cards(sim)?;
            conserved(sim)?;
        }
        steps += 1;
        Ok(())
    })
    .unwrap();
    assert_finished(&s, &summary, opts);
    assert!(summary.pulled > 0, "{summary:?}");
    assert_eq!(s.network().stats().private, 0);
}
