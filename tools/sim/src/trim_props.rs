//! Property test of log trimming over long games: 50 hands of high card with random seeds,
//! table sizes and a drop and rejoin. Every peer trims its log at each co-signed checkpoint
//! keeping one hand, so the entries it holds stay bounded however many hands are played,
//! and a twin room that never trims ends in exactly the same state.

use cipher_cards_core::testing::{HighCard, HighCardAction, HighCardOptions};
use cipher_cards_core::{Coins, ConnectionLimit, GameId, Phase, RoomSettings, Seat, StallTimeout};
use cipher_cards_protocol::Replica;
use proptest::prelude::*;
use proptest::sample::Index;

use crate::{Sim, SimConfig};

const HANDS: u32 = 50;

/// 8 cases keep CI fast; set `PROPTEST_CASES` for a deeper local run.
fn config() -> ProptestConfig {
    let default = ProptestConfig::default();
    let cases = match std::env::var_os("PROPTEST_CASES") {
        Some(_) => default.cases,
        None => 8,
    };
    ProptestConfig { cases, ..default }
}

fn high_card(seats: u8, seed: u64, trim: bool) -> Sim {
    let settings = RoomSettings {
        game: GameId::new("high-card").unwrap(),
        options: HighCardOptions {
            stake: Coins::new(10),
        }
        .to_bytes()
        .unwrap(),
        // Enough for every seat to lose every hand.
        starting_coins: Coins::new(100_000),
        rejoin_timeout_secs: 60,
        shuffle_rounds: None,
        stall_timeout: StallTimeout::DEFAULT,
        connection_limit: ConnectionLimit::DEFAULT,
    };
    let config = SimConfig {
        seats,
        settings,
        seed,
        mental: false,
    };
    let mut sim = Sim::new(config, Box::new(HighCard::plugin())).unwrap();
    sim.set_trim(trim);
    sim.start().unwrap();
    sim
}

/// Every seat shows in turn until the next hand is dealt.
fn play_hand(sim: &mut Sim, seats: u8) {
    let hand = sim.replica().unwrap().room().hand_number();
    let show = HighCardAction::Show.to_bytes().unwrap();
    while sim.replica().unwrap().room().hand_number() == hand {
        let turn = (0..seats)
            .map(Seat)
            .find(|&s| sim.legal_actions(s).is_ok_and(|a| a.contains(&show)))
            .unwrap();
        sim.act(turn, &show).unwrap();
    }
    assert_eq!(*sim.replica().unwrap().room().phase(), Phase::Playing);
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn trimmed_logs_stay_bounded_and_match_an_untrimmed_room(
        seed in any::<u64>(),
        seats in 2u8..=4,
        drop_at in 0..HANDS,
        dropped in any::<Index>(),
    ) {
        let mut trimmed = high_card(seats, seed, true);
        let mut full = high_card(seats, seed, false);
        let dropped = Seat(dropped.index(usize::from(seats)) as u8);
        let mut longest = 0;
        for hand in 0..HANDS {
            if hand == drop_at {
                // Rejoins from the sequencer's snapshot (the host's drop hands over).
                for sim in [&mut trimmed, &mut full] {
                    sim.drop_peer(dropped).unwrap();
                    sim.rejoin(dropped).unwrap();
                }
            }
            for sim in [&mut trimmed, &mut full] {
                play_hand(sim, seats);
            }
            let cps = full.checkpoints();
            let n = cps.len();
            if n >= 2 {
                longest = longest.max(cps[n - 1].checkpoint.seq - cps[n - 2].checkpoint.seq);
            }
            if n >= 2 {
                // The sequencer trims to the checkpoint before the last one.
                let base = trimmed.replica().unwrap().log().base();
                prop_assert_eq!(base, cps[n - 2].checkpoint.seq + 1);
            }
            // A peer holds at most a few hands: the snapshot's slack it rejoined with, the
            // two checkpoints it confirms before it trims again, and the current hand.
            for s in 0..seats {
                let held = trimmed.peer(Seat(s)).unwrap().replica().unwrap().log().entries().len();
                prop_assert!(n < 2 || held as u64 <= 5 * longest, "seat {} holds {} entries", s, held);
            }
            prop_assert_eq!(trimmed.agreement().unwrap(), full.agreement().unwrap());
        }
        prop_assert_eq!(trimmed.checkpoints(), full.checkpoints());
        let held = trimmed.replica().unwrap().log().entries().len();
        prop_assert!(held < full.replica().unwrap().log().entries().len() / 10);

        // A late joiner from the snapshot and one replaying the untrimmed log agree.
        let plugin = HighCard::plugin();
        let seq = trimmed.replica().unwrap();
        let joiner = Replica::replay_from(
            seq.genesis().clone(),
            seq.snapshot(),
            seq.log().entries(),
            &[&plugin],
        )
        .unwrap();
        let reference = full.replica().unwrap();
        let replayed =
            Replica::replay(reference.genesis().clone(), reference.log().entries(), &[&plugin])
                .unwrap();
        prop_assert_eq!(joiner.room().state_hash().unwrap(), replayed.room().state_hash().unwrap());
        prop_assert_eq!(joiner.log().head(), replayed.log().head());
        prop_assert_eq!(joiner.keys(), replayed.keys());
    }
}
