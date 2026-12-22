//! Shuffle-proof sizes and timings: `cargo run --release -p cipher-cards-dealer-mental --example
//! shuffle_bench [rounds...]`. Prints, per deck size and round count, the encoded
//! `MentalMsg::Shuffle` size, prove and verify times, and the 10-seat critical path
//! (`10 × (prove + verify)`: each seat verifies the previous shuffle, then shuffles).

#![allow(clippy::print_stdout, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use cipher_cards_core::{DeckSpec, Seat, SeatSet};
use cipher_cards_dealer_mental::{
    EncryptedDeck, JointKey, MentalMsg, SecretKey, ShuffleMsg, ShuffleProofConfig,
    ShuffleStatement, ShuffleWitness, DEFAULT_ROUNDS, MIN_ROUNDS,
};

const ROOM: [u8; 32] = [7; 32];
const SAMPLES: u32 = 3;

fn main() {
    let rounds: Vec<u16> = std::env::args()
        .skip(1)
        .map(|a| a.parse().expect("round count"))
        .collect();
    let rounds = if rounds.is_empty() {
        vec![MIN_ROUNDS, 64, DEFAULT_ROUNDS, 128]
    } else {
        rounds
    };
    let seats = SeatSet::first_n(10);
    let keys: BTreeMap<Seat, _> = seats
        .iter()
        .map(|s| {
            let secret = SecretKey::from_uniform_bytes(&[s.index() + 1; 64]).unwrap();
            (s, secret.public_key())
        })
        .collect();
    let joint = JointKey::aggregate(1, keys).unwrap();
    println!("| cards | rounds | message bytes | prove ms | verify ms | 10-seat path ms |");
    println!("|---|---|---|---|---|---|");
    for spec in [DeckSpec::SINGLE, DeckSpec::DOUBLE] {
        let input = EncryptedDeck::initial(ROOM, spec, &joint);
        for &k in &rounds {
            let config = ShuffleProofConfig::cut_and_choose(k).expect("rounds in range");
            let (mut prove, mut verify, mut bytes) = (Duration::ZERO, Duration::ZERO, 0);
            for sample in 0..SAMPLES {
                let witness = ShuffleWitness::from_seed(&[sample as u8; 32], input.len());
                let start = Instant::now();
                let output = witness.apply(joint.public(), &input);
                let statement = ShuffleStatement {
                    room: ROOM,
                    hand: 1,
                    seat: Seat(0),
                    seats: &seats,
                    key: joint.public(),
                    input: &input,
                    output: &output,
                };
                let proof = config.prove(&statement, &witness, &[0xAB; 32]);
                prove += start.elapsed();
                let start = Instant::now();
                config
                    .verify(&statement, &proof)
                    .expect("honest proof verifies");
                verify += start.elapsed();
                let msg = MentalMsg::Shuffle(ShuffleMsg {
                    input: input.commitment(),
                    output: output.ciphertexts().to_vec(),
                    proof,
                });
                bytes = postcard::to_allocvec(&msg).unwrap().len();
            }
            let ms = |d: Duration| d.as_secs_f64() * 1000.0 / f64::from(SAMPLES);
            println!(
                "| {} | {k} | {bytes} | {:.1} | {:.1} | {:.0} |",
                input.len(),
                ms(prove),
                ms(verify),
                10.0 * (ms(prove) + ms(verify)),
            );
        }
    }
}
