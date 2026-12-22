//! Shuffle tests: honest shuffles keep the cards and verify, the proof is bound to its
//! statement, every malformed opening is rejected, few rounds fall to grinding, the
//! documented formats are pinned, and dealers shuffle in turn and reject bad shuffles.

use std::collections::BTreeMap;

use cipher_cards_core::{Card, DeckSpec, Seat, SeatSet, ShuffleRounds};
use cipher_cards_dealer::{DealError, Dealer, DealerInput, DealerMsg, DealerOutput, HandSetup};
use curve25519_dalek::ristretto::{RistrettoBasepointTable, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;

use crate::executor::testing::Threads;
use crate::shuffle::{absorb_round, challenge_bits, expand, rerandomize, statement_transcript};
use crate::tests::{dealer, deliver_all, hex, run_hand, setup, shuffle_all, ROOM};
use crate::{
    CardPoints, Ciphertext, CutAndChoose, CutAndChooseProof, EncryptedDeck, Executor, HandVerifier,
    JointKey, MentalDealer, MentalMsg, Opening, SecretKey, Sequential, ShuffleError, ShuffleMsg,
    ShuffleProof, ShuffleProofConfig, ShuffleProofSystem, ShuffleStatement, ShuffleWitness,
    DEFAULT_ROUNDS, MAX_ROUNDS, MIN_ROUNDS,
};

/// A joint key of three known secrets, its sum (to decrypt) and the initial deck.
struct Fixture {
    joint: JointKey,
    secret: Scalar,
    seats: SeatSet,
    input: EncryptedDeck,
}

fn fixture(spec: DeckSpec) -> Fixture {
    let seats = SeatSet::first_n(3);
    let secrets: Vec<SecretKey> = (1..=3u8)
        .map(|i| SecretKey::from_uniform_bytes(&[i; 64]).unwrap())
        .collect();
    let keys = seats
        .iter()
        .zip(&secrets)
        .map(|(s, sk)| (s, sk.public_key()))
        .collect();
    let joint = JointKey::aggregate(1, keys).unwrap();
    let input = EncryptedDeck::initial(ROOM, spec, &joint);
    Fixture {
        secret: secrets.iter().map(SecretKey::scalar).sum(),
        joint,
        seats,
        input,
    }
}

impl Fixture {
    fn statement<'a>(&'a self, output: &'a EncryptedDeck) -> ShuffleStatement<'a> {
        ShuffleStatement {
            room: ROOM,
            hand: 1,
            seat: Seat(1),
            seats: &self.seats,
            key: self.joint.public(),
            input: &self.input,
            output,
        }
    }

    fn open(&self, deck: &EncryptedDeck) -> Vec<Option<Card>> {
        open(self.secret, deck)
    }

    fn table(&self) -> RistrettoBasepointTable {
        RistrettoBasepointTable::create(self.joint.public().point())
    }
}

fn open(secret: Scalar, deck: &EncryptedDeck) -> Vec<Option<Card>> {
    let points = CardPoints::new();
    deck.ciphertexts()
        .iter()
        .map(|c| points.card(&(c.c2() - secret * c.c1())))
        .collect()
}

fn sorted(mut cards: Vec<Option<Card>>) -> Vec<Option<Card>> {
    cards.sort();
    cards
}

fn rounds(k: u16) -> CutAndChoose {
    CutAndChoose::new(k).unwrap()
}

#[test]
fn an_honest_shuffle_keeps_the_cards_hides_the_order_and_verifies() {
    for spec in [DeckSpec::SINGLE, DeckSpec::DOUBLE] {
        let f = fixture(spec);
        let witness = ShuffleWitness::from_seed(&[3; 32], f.input.len());
        let output = witness.apply(f.joint.public(), &f.input);
        let (before, after) = (f.open(&f.input), f.open(&output));
        assert!(after.iter().all(Option::is_some));
        for (i, &p) in witness.permutation().iter().enumerate() {
            assert_eq!(after[i], before[usize::from(p)]);
        }
        assert_eq!(sorted(after.clone()), sorted(before.clone()));
        assert_ne!(after, before);
        // Every ciphertext is fresh: none can be matched to its input.
        assert!(output
            .ciphertexts()
            .iter()
            .all(|c| !f.input.ciphertexts().contains(c)));

        let system = rounds(MIN_ROUNDS);
        let proof = system.prove(&f.statement(&output), &witness, &[4; 32]);
        assert_eq!(proof.rounds, MIN_ROUNDS);
        assert_eq!(proof.openings.len(), usize::from(MIN_ROUNDS));
        let links = proof
            .openings
            .iter()
            .filter(|o| matches!(o, Opening::Link { .. }))
            .count();
        assert!(links > 0 && links < usize::from(MIN_ROUNDS));
        assert_eq!(system.verify(&f.statement(&output), &proof), Ok(()));
        // Other proof randomness gives another proof of the same shuffle.
        let again = system.prove(&f.statement(&output), &witness, &[5; 32]);
        assert_ne!(again, proof);
        assert_eq!(system.verify(&f.statement(&output), &again), Ok(()));
    }
}

#[test]
fn proofs_and_verdicts_are_the_same_with_any_number_of_workers() {
    let executors: [&dyn Executor; 4] = [&Sequential, &Threads(1), &Threads(2), &Threads(8)];
    for spec in [DeckSpec::SINGLE, DeckSpec::DOUBLE] {
        let f = fixture(spec);
        let witness = ShuffleWitness::from_seed(&[3; 32], f.input.len());
        let output = witness.apply(f.joint.public(), &f.input);
        let statement = f.statement(&output);
        let system = rounds(MIN_ROUNDS);
        let proof = system.prove(&statement, &witness, &[4; 32]);
        let bytes = postcard::to_allocvec(&proof).unwrap();
        for &executor in &executors {
            let again = system.prove_with(&statement, &witness, &[4; 32], executor);
            assert_eq!(postcard::to_allocvec(&again).unwrap(), bytes);
            assert_eq!(system.verify_with(&statement, &proof, executor), Ok(()));
        }

        // A proof broken in two rounds fails with the first round's error everywhere.
        let link_at = |from: usize| {
            (from..proof.openings.len())
                .find(|&j| matches!(proof.openings[j], Opening::Link { .. }))
                .unwrap()
        };
        let (first, second) = (link_at(0), link_at(link_at(0) + 1));
        let mut broken = proof.clone();
        link_of(&mut broken, first).0.pop();
        link_of(&mut broken, second).1[0] = [0xff; 32];
        let mut late = proof.clone();
        link_of(&mut late, second).1[0] = [0xff; 32];
        for &executor in &executors {
            assert_eq!(
                system.verify_with(&statement, &broken, executor),
                Err(ShuffleError::MalformedOpening)
            );
            assert_eq!(
                system.verify_with(&statement, &late, executor),
                Err(ShuffleError::NonCanonicalScalar)
            );
        }
    }
}

#[test]
fn the_proof_is_bound_to_the_whole_statement() {
    let f = fixture(DeckSpec::SINGLE);
    let witness = ShuffleWitness::from_seed(&[3; 32], f.input.len());
    let output = witness.apply(f.joint.public(), &f.input);
    let system = rounds(MIN_ROUNDS);
    let proof = system.prove(&f.statement(&output), &witness, &[4; 32]);
    let statement = f.statement(&output);
    let other_joint = fixture_with_hand(2).joint;
    let more_seats = SeatSet::first_n(4);
    let other_input = f.input.with_cards({
        let mut cards = f.input.ciphertexts().to_vec();
        cards[7] = rerandomize(&cards[7], &Scalar::ONE, &f.table());
        cards
    });
    let mut swapped = output.ciphertexts().to_vec();
    swapped.swap(0, 1);
    let swapped = output.with_cards(swapped);
    let mut rerandomized = output.ciphertexts().to_vec();
    rerandomized[5] = rerandomize(&rerandomized[5], &Scalar::ONE, &f.table());
    let rerandomized = output.with_cards(rerandomized);
    let mut replaced = output.ciphertexts().to_vec();
    let card = CardPoints::new().point(Card::from_index(0).unwrap());
    replaced[9] = Ciphertext::encrypt(&card, f.joint.public().point(), &Scalar::ONE);
    let replaced = output.with_cards(replaced);
    let others = [
        ShuffleStatement {
            room: [0x22; 32],
            ..statement
        },
        ShuffleStatement {
            hand: 2,
            ..statement
        },
        ShuffleStatement {
            seat: Seat(2),
            ..statement
        },
        ShuffleStatement {
            seats: &more_seats,
            ..statement
        },
        ShuffleStatement {
            key: other_joint.public(),
            ..statement
        },
        ShuffleStatement {
            input: &other_input,
            ..statement
        },
        ShuffleStatement {
            output: &swapped,
            ..statement
        },
        ShuffleStatement {
            output: &rerandomized,
            ..statement
        },
        ShuffleStatement {
            output: &replaced,
            ..statement
        },
    ];
    for (i, other) in others.iter().enumerate() {
        assert_eq!(
            system.verify(other, &proof),
            Err(ShuffleError::BadProof),
            "{i}"
        );
    }
}

fn fixture_with_hand(hand: u32) -> Fixture {
    let mut f = fixture(DeckSpec::SINGLE);
    let keys = f.joint.keys().clone();
    let mut keys: BTreeMap<_, _> = keys;
    let extra = SecretKey::from_uniform_bytes(&[9; 64]).unwrap();
    keys.insert(Seat(0), extra.public_key());
    f.joint = JointKey::aggregate(hand, keys).unwrap();
    f
}

fn link_of(p: &mut CutAndChooseProof, at: usize) -> (&mut Vec<u16>, &mut Vec<[u8; 32]>) {
    match &mut p.openings[at] {
        Opening::Link {
            permutation,
            rerandomizers,
        } => (permutation, rerandomizers),
        Opening::Seed(_) => unreachable!("not a link opening"),
    }
}

#[test]
fn malformed_openings_are_rejected() {
    let f = fixture(DeckSpec::SINGLE);
    let n = f.input.len();
    let witness = ShuffleWitness::from_seed(&[3; 32], n);
    let output = witness.apply(f.joint.public(), &f.input);
    let system = rounds(MIN_ROUNDS);
    let proof = system.prove(&f.statement(&output), &witness, &[4; 32]);
    let seed_at = proof
        .openings
        .iter()
        .position(|o| matches!(o, Opening::Seed(_)))
        .unwrap();
    let link_at = proof
        .openings
        .iter()
        .position(|o| matches!(o, Opening::Link { .. }))
        .unwrap();
    let with = |change: &dyn Fn(&mut CutAndChooseProof)| {
        let mut p = proof.clone();
        change(&mut p);
        system.verify(&f.statement(&output), &p)
    };
    use ShuffleError::{BadProof, MalformedOpening, NonCanonicalScalar};
    type Change<'a> = Box<dyn Fn(&mut CutAndChooseProof) + 'a>;
    let cases: Vec<(&str, Change<'_>, ShuffleError)> = vec![
        (
            "seed bit",
            Box::new(|p| {
                if let Opening::Seed(s) = &mut p.openings[seed_at] {
                    s[0] ^= 1;
                }
            }),
            BadProof,
        ),
        (
            "seed answers a link round",
            Box::new(|p| p.openings[link_at] = Opening::Seed([0; 32])),
            BadProof,
        ),
        (
            "swapped indices",
            Box::new(|p| link_of(p, link_at).0.swap(0, 1)),
            BadProof,
        ),
        (
            "rerandomizer bit",
            Box::new(|p| link_of(p, link_at).1[0][0] ^= 1),
            BadProof,
        ),
        (
            "duplicate index",
            Box::new(|p| {
                let perm = link_of(p, link_at).0;
                perm[0] = perm[1];
            }),
            MalformedOpening,
        ),
        (
            "index out of range",
            Box::new(|p| link_of(p, link_at).0[0] = n as u16),
            MalformedOpening,
        ),
        (
            "short permutation",
            Box::new(|p| {
                link_of(p, link_at).0.pop();
            }),
            MalformedOpening,
        ),
        (
            "short rerandomizers",
            Box::new(|p| {
                link_of(p, link_at).1.pop();
            }),
            MalformedOpening,
        ),
        (
            "non-canonical scalar",
            Box::new(|p| link_of(p, link_at).1[3] = [0xff; 32]),
            NonCanonicalScalar,
        ),
        (
            "missing round",
            Box::new(|p| {
                p.openings.pop();
            }),
            MalformedOpening,
        ),
        (
            "other round count",
            Box::new(|p| p.rounds = 41),
            ShuffleError::RoundsMismatch {
                expected: MIN_ROUNDS,
                got: 41,
            },
        ),
    ];
    for (name, change, expected) in cases {
        assert_eq!(with(&*change), Err(expected), "{name}");
    }
    let short = output.with_cards(output.ciphertexts()[1..].to_vec());
    assert_eq!(
        system.verify(&f.statement(&short), &proof),
        Err(ShuffleError::DeckSize {
            expected: n,
            got: n - 1
        })
    );
}

#[test]
fn each_hand_shuffles_with_the_rounds_of_its_setup() {
    // The dealer-mental bounds are the room-level ones.
    assert_eq!(
        (MIN_ROUNDS, DEFAULT_ROUNDS, MAX_ROUNDS),
        (
            ShuffleRounds::MIN.get(),
            ShuffleRounds::DEFAULT.get(),
            ShuffleRounds::MAX.get()
        )
    );
    for k in [ShuffleRounds::MIN, ShuffleRounds::new(48).unwrap()] {
        assert_eq!(
            ShuffleProofConfig::from(k),
            ShuffleProofConfig::cut_and_choose(k.get()).unwrap()
        );
    }
    let k = ShuffleRounds::new(48).unwrap();
    let hand = |hand: u32, rounds: ShuffleRounds| HandSetup {
        shuffle_rounds: rounds,
        ..setup(hand, 2)
    };
    let mut dealers: Vec<MentalDealer> = (0..2).map(dealer).collect();
    let keys: Vec<(Seat, DealerMsg)> = dealers
        .iter_mut()
        .map(|d| {
            let out = d.handle(DealerInput::Shuffle(hand(1, k))).unwrap();
            let [DealerOutput::Send(msg)] = out.as_slice() else {
                panic!("one key share");
            };
            (d.seat(), msg.clone())
        })
        .collect();
    let shuffles = deliver_all(&mut dealers, &keys);
    assert_eq!(
        shuffles.len(),
        1,
        "seat 0 shuffles once it has seat 1's key"
    );
    for d in &dealers {
        assert_eq!(d.verifier().unwrap().proof_config(), k.into());
    }
    let (_, first) = dealers[0].verifier().unwrap().shuffles()[0].clone();
    let ShuffleProof::CutAndChoose(proof) = &first.proof;
    assert_eq!(proof.rounds, 48);

    // A dealer on another round count rejects it: the rounds must come from the room.
    let mut other = dealer(1);
    other
        .handle(DealerInput::Shuffle(hand(1, ShuffleRounds::MIN)))
        .unwrap();
    other
        .handle(DealerInput::Message {
            from: Seat(0),
            msg: keys[0].1.clone(),
        })
        .unwrap();
    let msg = MentalMsg::Shuffle(first).to_dealer_msg(Seat(0), 1).unwrap();
    assert_eq!(
        other.verify(Seat(0), &msg),
        Err(DealError::InvalidMessage {
            seat: Seat(0),
            reason: "proof has 48 rounds, the room uses 40".into()
        })
    );
    // The next hand may use other rounds (a new game in the same room).
    dealers[0]
        .handle(DealerInput::Shuffle(hand(2, ShuffleRounds::MIN)))
        .unwrap();
    assert_eq!(
        dealers[0].verifier().unwrap().proof_config(),
        ShuffleRounds::MIN.into()
    );
}

#[test]
fn rounds_are_validated_and_must_match_the_room() {
    assert_eq!(
        CutAndChoose::new(MIN_ROUNDS - 1),
        Err(ShuffleError::Rounds(MIN_ROUNDS - 1))
    );
    assert_eq!(CutAndChoose::new(0), Err(ShuffleError::Rounds(0)));
    assert_eq!(
        CutAndChoose::new(MAX_ROUNDS + 1),
        Err(ShuffleError::Rounds(MAX_ROUNDS + 1))
    );
    assert_eq!(rounds(MIN_ROUNDS).rounds(), MIN_ROUNDS);
    assert_eq!(rounds(MAX_ROUNDS).rounds(), MAX_ROUNDS);
    assert_eq!(CutAndChoose::default().rounds(), DEFAULT_ROUNDS);
    assert_eq!(
        ShuffleProofConfig::default(),
        ShuffleProofConfig::cut_and_choose(DEFAULT_ROUNDS).unwrap()
    );
    assert_eq!(
        ShuffleProofConfig::cut_and_choose(10),
        Err(ShuffleError::Rounds(10))
    );
    // Decoding enforces the floor too.
    let bytes = postcard::to_allocvec(&rounds(MIN_ROUNDS)).unwrap();
    assert_eq!(
        postcard::from_bytes::<CutAndChoose>(&bytes).unwrap(),
        rounds(MIN_ROUNDS)
    );
    let low = postcard::to_allocvec(&(MIN_ROUNDS - 1)).unwrap();
    assert!(postcard::from_bytes::<CutAndChoose>(&low).is_err());
    let config = postcard::to_allocvec(&ShuffleProofConfig::default()).unwrap();
    assert_eq!(config, [0, DEFAULT_ROUNDS as u8]);

    // A proof made with other rounds fails under the room's configuration.
    let f = fixture(DeckSpec::SINGLE);
    let witness = ShuffleWitness::from_seed(&[3; 32], f.input.len());
    let output = witness.apply(f.joint.public(), &f.input);
    let room = ShuffleProofConfig::cut_and_choose(MIN_ROUNDS).unwrap();
    let other = ShuffleProofConfig::cut_and_choose(MIN_ROUNDS + 1).unwrap();
    let proof = other.prove(&f.statement(&output), &witness, &[4; 32]);
    assert_eq!(other.verify(&f.statement(&output), &proof), Ok(()));
    assert_eq!(
        room.verify(&f.statement(&output), &proof),
        Err(ShuffleError::RoundsMismatch {
            expected: MIN_ROUNDS,
            got: MIN_ROUNDS + 1
        })
    );
    // The round count is in the transcript: relabelling the proof does not help.
    let ShuffleProof::CutAndChoose(mut relabelled) = proof;
    relabelled.rounds = MIN_ROUNDS;
    relabelled.openings.pop();
    assert_eq!(
        room.verify(
            &f.statement(&output),
            &ShuffleProof::CutAndChoose(relabelled)
        ),
        Err(ShuffleError::BadProof)
    );
}

/// The grinding attack: guess every challenge bit, build each round so it can answer only the
/// guess, and retry until the transcript happens to agree. Works for any output, shuffle or
/// not, in about `2^k` attempts.
fn forge(
    f: &Fixture,
    output: &EncryptedDeck,
    k: u16,
    attempts: u32,
) -> Option<(u32, CutAndChooseProof)> {
    let n = f.input.len();
    let table = f.table();
    let statement = f.statement(output);
    for attempt in 0..attempts {
        let mut t = statement_transcript(&statement, k);
        let mut openings = Vec::new();
        for j in 0..k {
            let mut seed = [0u8; 32];
            seed[..4].copy_from_slice(&attempt.to_le_bytes());
            seed[4..6].copy_from_slice(&j.to_le_bytes());
            let (perm, r) = expand(&seed, n);
            let guess_link = perm[0] % 2 == 1;
            let from = if guess_link { output } else { &f.input };
            let round: Vec<Ciphertext> = perm
                .iter()
                .zip(&r)
                .map(|(&p, r)| rerandomize(&from.ciphertexts()[usize::from(p)], r, &table))
                .collect();
            absorb_round(&mut t, &round);
            openings.push(if guess_link {
                Opening::Link {
                    permutation: perm,
                    rerandomizers: r.iter().map(Scalar::to_bytes).collect(),
                }
            } else {
                Opening::Seed(seed)
            });
        }
        let bits = challenge_bits(&mut t, k);
        let guessed = openings.iter().map(|o| matches!(o, Opening::Link { .. }));
        if bits.into_iter().eq(guessed) {
            return Some((
                attempt,
                CutAndChooseProof {
                    rounds: k,
                    openings,
                },
            ));
        }
    }
    None
}

#[test]
fn few_rounds_fall_to_offline_grinding() {
    let f = fixture(DeckSpec::SINGLE);
    // Not a shuffle: slot 0 becomes a second copy of slot 1's card.
    let mut cards = f.input.ciphertexts().to_vec();
    cards[0] = rerandomize(&cards[1], &Scalar::from(7u64), &f.table());
    let cheat = f.input.with_cards(cards);
    let opened = f.open(&cheat);
    assert_eq!(opened[0], opened[1]);

    let (attempts, proof) = forge(&f, &cheat, 4, 1_000).unwrap();
    assert!(attempts < 1_000);
    assert_eq!(
        CutAndChoose::unchecked(4).verify(&f.statement(&cheat), &proof),
        Ok(())
    );
    // At the floor the same budget gets nowhere (success chance 8 · 2^-40).
    assert!(forge(&f, &cheat, MIN_ROUNDS, 8).is_none());
}

#[test]
fn expansion_and_proof_transcripts_match_the_documented_format() {
    // Seed expansion: Fisher–Yates over 16-byte draws, then 64-byte re-randomizers.
    let seed = [6u8; 32];
    let n = 5usize;
    let mut t = merlin::Transcript::new(b"cipher-cards dealer-mental v1");
    t.append_message(b"expand", b"shuffle");
    t.append_message(b"seed", &seed);
    t.append_u64(b"cards", n as u64);
    let mut draws = vec![0u8; 16 * n];
    t.challenge_bytes(b"permutation", &mut draws);
    let mut perm: Vec<u16> = (0..n as u16).collect();
    for i in (1..n).rev() {
        let draw = u128::from_le_bytes(draws[16 * i..16 * i + 16].try_into().unwrap());
        perm.swap(i, (draw % (i as u128 + 1)) as usize);
    }
    let mut wide = vec![0u8; 64 * n];
    t.challenge_bytes(b"rerandomizers", &mut wide);
    let r: Vec<Scalar> = wide
        .as_chunks::<64>()
        .0
        .iter()
        .map(Scalar::from_bytes_mod_order_wide)
        .collect();
    assert_eq!(expand(&seed, n), (perm, r));

    // The proof transcript, rebuilt from an honest proof's openings.
    let f = fixture(DeckSpec::SINGLE);
    let witness = ShuffleWitness::from_seed(&[3; 32], f.input.len());
    let output = witness.apply(f.joint.public(), &f.input);
    let proof = rounds(MIN_ROUNDS).prove(&f.statement(&output), &witness, &[4; 32]);
    let pk = *f.joint.public().point();
    let mut t = merlin::Transcript::new(b"cipher-cards dealer-mental v1");
    t.append_message(b"proof", b"shuffle cut-and-choose");
    t.append_message(b"room", &ROOM);
    t.append_u64(b"hand", 1);
    t.append_u64(b"seat", 1);
    t.append_message(b"seats", &[0, 1, 2]);
    t.append_u64(b"rounds", u64::from(MIN_ROUNDS));
    t.append_message(b"joint", &f.joint.public().to_bytes());
    t.append_message(b"input", &f.input.commitment());
    t.append_message(b"output", &output.commitment());
    for opening in &proof.openings {
        let (from, perm, r) = match opening {
            Opening::Seed(seed) => {
                let (perm, r) = expand(seed, f.input.len());
                (&f.input, perm, r)
            }
            Opening::Link {
                permutation,
                rerandomizers,
            } => (
                &output,
                permutation.clone(),
                rerandomizers
                    .iter()
                    .map(|b| Scalar::from_canonical_bytes(*b).unwrap())
                    .collect(),
            ),
        };
        let mut bytes = Vec::new();
        for (&p, r) in perm.iter().zip(&r) {
            let c = from.ciphertexts()[usize::from(p)];
            let c1: RistrettoPoint = c.c1() + RistrettoPoint::mul_base(r);
            let c2: RistrettoPoint = c.c2() + r * pk;
            bytes.extend_from_slice(c1.compress().as_bytes());
            bytes.extend_from_slice(c2.compress().as_bytes());
        }
        t.append_message(b"F", &bytes);
    }
    let mut challenge = [0u8; 5];
    t.challenge_bytes(b"challenge", &mut challenge);
    for (j, opening) in proof.openings.iter().enumerate() {
        let bit = (challenge[j / 8] >> (j % 8)) & 1 == 1;
        assert_eq!(bit, matches!(opening, Opening::Link { .. }), "round {j}");
    }
}

#[test]
fn ciphertexts_serialize_as_two_compressed_points() {
    let f = fixture(DeckSpec::SINGLE);
    let c = f.input.ciphertexts()[0];
    let bytes = postcard::to_allocvec(&c).unwrap();
    assert_eq!(bytes, c.to_bytes());
    assert_eq!(postcard::from_bytes::<Ciphertext>(&bytes).unwrap(), c);
    let mut bad = bytes.clone();
    bad[..32].copy_from_slice(&[0xff; 32]);
    assert!(postcard::from_bytes::<Ciphertext>(&bad).is_err());
    let deck = postcard::to_allocvec(f.input.ciphertexts()).unwrap();
    assert_eq!(deck.len(), 1 + 52 * 64);
}

#[test]
fn shuffle_vectors_are_pinned() {
    // Pins seed expansion, the dealer's shuffle stream, the proof and the wire encoding.
    // Change only on purpose (and bump `TRANSCRIPT_LABEL`).
    let (perm, r) = expand(&[1; 32], 52);
    assert_eq!(perm[..8], [25, 8, 6, 0, 33, 3, 14, 24]);
    assert_eq!(
        hex(&r[0].to_bytes()),
        "7d78238936e14d5d5cece5d50ae4645fa159814ffb09f5b0f13b0f15de211701"
    );
    let (dealers, log) = run_hand(3, 1);
    let deck = dealers[0].deck().unwrap();
    assert_eq!(
        hex(&deck.commitment()),
        "dcb15b09de273109bea033e8a15f4a6a98be90d2b81c32d3e1a626e0e735bdc2"
    );
    let sizes: Vec<usize> = log.iter().map(|(_, m)| m.body.len()).collect();
    assert_eq!(sizes, [97, 97, 97, 40091, 28289, 33347]);
    let mut t = merlin::Transcript::new(b"test digest");
    for (_, m) in &log {
        t.append_message(b"body", &m.body);
    }
    let mut digest = [0u8; 32];
    t.challenge_bytes(b"digest", &mut digest);
    assert_eq!(
        hex(&digest),
        "406125ddbed5a5f215372643a9225bd4902ddd141f23be7354ccb173aad3b231"
    );
}

fn shuffle_of(msg: &DealerMsg) -> ShuffleMsg {
    match MentalMsg::from_dealer_msg(Seat(0), msg).unwrap() {
        MentalMsg::Shuffle(s) => s,
        _ => panic!("not a shuffle"),
    }
}

fn shuffle_msg(shuffle: ShuffleMsg) -> DealerMsg {
    MentalMsg::Shuffle(shuffle)
        .to_dealer_msg(Seat(0), 1)
        .unwrap()
}

#[test]
fn seats_shuffle_in_turn_and_every_verifier_agrees() {
    let (dealers, log) = run_hand(3, 1);
    let shuffles: Vec<(Seat, ShuffleMsg)> = log
        .iter()
        .filter_map(|(s, m)| match MentalMsg::from_dealer_msg(*s, m).unwrap() {
            MentalMsg::Shuffle(shuffle) => Some((*s, shuffle)),
            _ => None,
        })
        .collect();
    let order: Vec<Seat> = shuffles.iter().map(|(s, _)| *s).collect();
    assert_eq!(order, [Seat(0), Seat(1), Seat(2)]);
    // Each shuffle names the previous deck by commitment.
    let mut previous = dealers[0].initial_deck().unwrap().commitment();
    for (_, shuffle) in &shuffles {
        assert_eq!(shuffle.input, previous);
        previous = EncryptedDeck::from_ciphertexts(ROOM, 1, shuffle.output.clone()).commitment();
    }
    let deck = dealers[0].deck().unwrap();
    assert_eq!(deck.commitment(), previous);
    for d in &dealers {
        let v = d.verifier().unwrap();
        assert!(v.is_shuffled());
        assert_eq!(v.next_shuffler(), None);
        assert_eq!(d.deck(), Some(deck));
        assert_eq!(v.shuffles(), shuffles.as_slice());
    }
    let secret: Scalar = dealers.iter().map(|d| d.secret().unwrap().scalar()).sum();
    let (initial, shuffled) = (
        open(secret, dealers[0].initial_deck().unwrap()),
        open(secret, deck),
    );
    assert_eq!(sorted(shuffled.clone()), sorted(initial.clone()));
    assert_ne!(shuffled, initial);

    // A spectator checks the whole hand from the public log alone; a replay changes nothing.
    let mut public = HandVerifier::new(ROOM, setup(1, 3));
    for _ in 0..2 {
        for (from, msg) in &log {
            public.receive(*from, msg).unwrap();
        }
        assert_eq!(public.deck(), Some(deck));
        assert_eq!(public.joint_key(), dealers[0].joint_key());
        assert_eq!(public.shuffles(), shuffles.as_slice());
    }
}

fn state(d: &MentalDealer) -> (usize, Option<[u8; 32]>) {
    let v = d.verifier().unwrap();
    (v.shuffles().len(), v.deck().map(EncryptedDeck::commitment))
}

#[test]
fn bad_shuffles_are_rejected_without_changing_the_dealer() {
    let mut dealers: Vec<MentalDealer> = (0..3).map(dealer).collect();
    let keys = shuffle_all(&mut dealers, 1);
    // Before the joint key is known nobody may shuffle.
    let mut early = dealer(2);
    early.handle(DealerInput::Shuffle(setup(1, 3))).unwrap();
    let first = deliver_all(&mut dealers, &keys);
    let [(Seat(0), shuffle0)] = first.as_slice() else {
        panic!("seat 0 shuffles first, got {first:?}");
    };
    let invalid = |seat: u8, reason: &str| DealError::InvalidMessage {
        seat: Seat(seat),
        reason: reason.into(),
    };
    assert_eq!(
        early.verify(Seat(0), shuffle0),
        Err(invalid(0, "shuffle before key setup completed"))
    );
    let second = deliver_all(&mut dealers, &first);
    let [(Seat(1), shuffle1)] = second.as_slice() else {
        panic!("seat 1 shuffles next, got {second:?}");
    };
    // Seat 1's shuffle proved with the default 80 rounds instead of the room's 40.
    let eighty = {
        let v = dealers[2].verifier().unwrap();
        let (joint, input) = (v.joint_key().unwrap(), v.deck().unwrap());
        let witness = ShuffleWitness::from_seed(&[5; 32], input.len());
        let output = witness.apply(joint.public(), input);
        let statement = v.statement(Seat(1), joint, input, &output);
        shuffle_msg(ShuffleMsg {
            input: input.commitment(),
            output: output.ciphertexts().to_vec(),
            proof: ShuffleProofConfig::default().prove(&statement, &witness, &[6; 32]),
        })
    };
    let honest = shuffle_of(shuffle1);
    let with = |change: &dyn Fn(&mut ShuffleMsg)| {
        let mut s = honest.clone();
        change(&mut s);
        shuffle_msg(s)
    };
    let mut bad_point = shuffle1.clone();
    // Tag, input commitment, output length, then the first ciphertext's c1.
    bad_point.body[34..66].copy_from_slice(&[0xff; 32]);
    let initial = dealers[2].initial_deck().unwrap().commitment();
    let cases: Vec<(u8, DealerMsg, DealError)> = vec![
        // Seat 2 jumps the queue with a copy of seat 1's shuffle.
        (2, shuffle1.clone(), invalid(2, "shuffle out of turn")),
        // Seat 0 shuffles twice.
        (0, shuffle1.clone(), invalid(0, "conflicting shuffle")),
        // Seat 1 shuffles the initial deck instead of seat 0's output.
        (
            1,
            with(&|s| s.input = initial),
            invalid(1, "shuffle of another deck"),
        ),
        // Seat 1 swaps two cards after proving.
        (
            1,
            with(&|s| s.output.swap(0, 1)),
            invalid(1, "shuffle proof does not verify"),
        ),
        // Seat 1 drops a card.
        (
            1,
            with(&|s| {
                s.output.pop();
            }),
            invalid(1, "output deck has 51 cards, expected 52"),
        ),
        // Seat 1 forges an opening.
        (
            1,
            with(&|s| {
                let ShuffleProof::CutAndChoose(p) = &mut s.proof;
                p.openings.reverse();
            }),
            invalid(1, "shuffle proof does not verify"),
        ),
        // Seat 1 proves with other rounds than the room.
        (
            1,
            eighty,
            invalid(1, "proof has 80 rounds, the room uses 40"),
        ),
        (1, bad_point, invalid(1, "undecodable message")),
    ];
    let d2 = &mut dealers[2];
    for (from, msg, expected) in cases {
        let before = state(d2);
        assert_eq!(d2.verify(Seat(from), &msg), Err(expected.clone()));
        let input = DealerInput::Message {
            from: Seat(from),
            msg,
        };
        assert_eq!(d2.handle(input), Err(expected));
        assert_eq!(state(d2), before);
    }
    // A resend of an accepted shuffle is harmless.
    let before = state(d2);
    let resend = DealerInput::Message {
        from: Seat(0),
        msg: shuffle0.clone(),
    };
    assert_eq!(d2.handle(resend), Ok(Vec::new()));
    assert_eq!(state(d2), before);
    // The honest shuffle still goes through and makes seat 2's shuffle due.
    let expected_input =
        EncryptedDeck::from_ciphertexts(ROOM, 1, honest.output.clone()).commitment();
    let out = d2
        .handle(DealerInput::Message {
            from: Seat(1),
            msg: shuffle1.clone(),
        })
        .unwrap();
    let [DealerOutput::Send(own)] = out.as_slice() else {
        panic!("seat 2 shuffles last, got {out:?}");
    };
    assert_eq!(shuffle_of(own).input, expected_input);
    assert!(d2.verifier().unwrap().is_shuffled());
}

#[test]
fn shuffles_are_deterministic_and_fresh_per_hand() {
    let (a, log_a) = run_hand(2, 1);
    let (_, log_b) = run_hand(2, 1);
    assert_eq!(log_a, log_b);
    let (c, _) = run_hand(2, 2);
    assert_ne!(
        a[0].deck().unwrap().ciphertexts(),
        c[0].deck().unwrap().ciphertexts()
    );
}

#[test]
fn debug_output_hides_the_witness() {
    let witness = ShuffleWitness::from_seed(&[3; 32], 52);
    assert_eq!(format!("{witness:?}"), "ShuffleWitness(..)");
}
