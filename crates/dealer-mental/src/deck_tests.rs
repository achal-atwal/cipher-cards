//! Card encoding and initial-deck tests: decoding, agreement through the `Dealer` trait,
//! public recomputation, binding, pinned vectors and the public key-setup verifier.

use std::collections::BTreeMap;

use cipher_cards_core::{Card, DeckSpec, Rank, Seat, SeatSet, SlotId, Suit};
use cipher_cards_dealer::{DealError, Dealer, DealerInput, HandSetup};
use curve25519_dalek::ristretto::RistrettoPoint;
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::Identity;

use crate::tests::{dealer, deliver_all, hex, keygen, setup, share_of, shuffle_all, ROOM};
use crate::{
    card_point, CardPoints, Ciphertext, EncryptedDeck, JointKey, KeyError, KeyShare, MentalDealer,
};

/// Decrypts every slot with the sum of all seats' secret keys (only a test can know it).
fn open_all(dealers: &[MentalDealer], deck: &EncryptedDeck) -> Vec<Option<Card>> {
    let sk: Scalar = dealers.iter().map(|d| d.secret().unwrap().scalar()).sum();
    let points = CardPoints::new();
    deck.ciphertexts()
        .iter()
        .map(|c| points.card(&(c.c2() - sk * c.c1())))
        .collect()
}

#[test]
fn card_points_are_distinct_and_decode() {
    let points = CardPoints::new();
    let all: Vec<RistrettoPoint> = (0..Card::COUNT)
        .map(|i| points.point(Card::from_index(i).unwrap()))
        .collect();
    for (i, p) in all.iter().enumerate() {
        assert_ne!(*p, RistrettoPoint::identity());
        assert!(all[i + 1..].iter().all(|q| q != p), "card {i} collides");
        let card = Card::from_index(i as u8).unwrap();
        assert_eq!(card_point(card), *p);
        assert_eq!(points.card(p), Some(card));
    }
    assert_eq!(points.card(&RistrettoPoint::identity()), None);
    assert_eq!(points.card(&RistrettoPoint::mul_base(&Scalar::ONE)), None);
}

#[test]
fn every_dealer_builds_the_same_initial_deck_and_it_decrypts_in_order() {
    for (deck, seats) in [(DeckSpec::SINGLE, 3), (DeckSpec::DOUBLE, 5)] {
        let mut dealers: Vec<MentalDealer> = (0..seats).map(dealer).collect();
        let hand_setup = HandSetup {
            deck,
            ..setup(1, seats)
        };
        let msgs: Vec<_> = dealers
            .iter_mut()
            .map(|d| {
                let out = d.handle(DealerInput::Shuffle(hand_setup.clone())).unwrap();
                let [cipher_cards_dealer::DealerOutput::Send(msg)] = out.as_slice() else {
                    panic!("expected one Send");
                };
                (d.seat(), msg.clone())
            })
            .collect();
        assert!(dealers.iter().all(|d| d.initial_deck().is_none()));
        deliver_all(&mut dealers, &msgs);

        let first = dealers[0].initial_deck().unwrap().clone();
        assert_eq!(first.len(), usize::from(deck.card_count()));
        assert_eq!(first.hand(), 1);
        for d in &dealers {
            assert_eq!(d.initial_deck(), Some(&first));
        }
        // Anyone with the joint key recomputes and checks it.
        let joint = dealers[0].joint_key().unwrap();
        assert!(first.is_initial(ROOM, deck, joint));
        assert_eq!(EncryptedDeck::initial(ROOM, deck, joint), first);
        // Slot i holds the canonical card at i (two copies of each card in a double deck).
        let opened = open_all(&dealers, &first);
        for slot in deck.slots() {
            assert_eq!(
                opened[usize::from(slot.index())],
                Some(deck.card_at(slot).unwrap())
            );
            assert_eq!(
                first.get(slot),
                Some(&first.ciphertexts()[usize::from(slot.index())])
            );
        }
        assert_eq!(first.get(SlotId(deck.card_count())), None);
        // Every slot is encrypted with its own randomness.
        let c1: Vec<_> = first.ciphertexts().iter().map(|c| *c.c1()).collect();
        assert!(c1.iter().enumerate().all(|(i, p)| !c1[i + 1..].contains(p)));
    }
}

#[test]
fn the_initial_deck_is_bound_to_room_hand_deck_and_key() {
    let dealers = keygen(3, 1);
    let joint = dealers[0].joint_key().unwrap();
    let deck = EncryptedDeck::initial(ROOM, DeckSpec::SINGLE, joint);
    assert!(!deck.is_initial([0x22; 32], DeckSpec::SINGLE, joint));
    assert!(!deck.is_initial(ROOM, DeckSpec::DOUBLE, joint));
    let other_room = EncryptedDeck::initial([0x22; 32], DeckSpec::SINGLE, joint);
    assert_ne!(other_room.ciphertexts(), deck.ciphertexts());
    assert_ne!(other_room.commitment(), deck.commitment());
    // Hand 2 has another joint key, hence another deck.
    let next = keygen(3, 2);
    let joint2 = next[0].joint_key().unwrap();
    assert!(!deck.is_initial(ROOM, DeckSpec::SINGLE, joint2));
    let deck2 = EncryptedDeck::initial(ROOM, DeckSpec::SINGLE, joint2);
    assert_eq!(deck2.hand(), 2);
    assert_ne!(deck2.commitment(), deck.commitment());
}

#[test]
fn ciphertext_bytes_round_trip_and_reject_bad_points() {
    let dealers = keygen(2, 1);
    let deck = dealers[0].initial_deck().unwrap();
    for c in deck.ciphertexts() {
        assert_eq!(Ciphertext::from_bytes(&c.to_bytes()), Ok(*c));
    }
    let mut bad = deck.ciphertexts()[0].to_bytes();
    bad[..32].copy_from_slice(&[0xff; 32]);
    assert_eq!(Ciphertext::from_bytes(&bad), Err(KeyError::InvalidPoint));
    let mut bad = deck.ciphertexts()[0].to_bytes();
    bad[32..].copy_from_slice(&[0xff; 32]);
    assert_eq!(Ciphertext::from_bytes(&bad), Err(KeyError::InvalidPoint));
}

#[test]
fn initial_deck_vectors_are_pinned() {
    // Pins the card map, the deck randomness transcript and the commitment. Change only on
    // purpose (and bump `TRANSCRIPT_LABEL`).
    let two_clubs = Card::new(Rank::Two, Suit::Clubs);
    assert_eq!(
        hex(card_point(two_clubs).compress().as_bytes()),
        "980e2fb846b1d5089b13a13e4062fe78a44e4d141f38adbf4c7318671f637e11"
    );
    let dealers = keygen(3, 1);
    let deck = dealers[0].initial_deck().unwrap();
    assert_eq!(hex(&deck.ciphertexts()[0].to_bytes()), "484a32071faa11d2390e6c10c11e82f2179e9f41a58a827e417f54286381645ff0a44da0814d3dcfbc5c2e7cf5ddc5a848f3886280a9cd3e4d732a87eb0aa20a");
    assert_eq!(
        hex(&deck.commitment()),
        "0580914d0809fdfed8e031f87183663f7803c03e5ac5d119702c08100f349cbf"
    );
}

/// Rebuilds the documented card-map and deck transcripts by hand (see `CONTEXT.md`).
#[test]
fn deck_transcripts_match_the_documented_format() {
    let dealers = keygen(3, 1);
    let joint = dealers[0].joint_key().unwrap();
    let deck = dealers[0].initial_deck().unwrap();
    let ace_spades = Card::new(Rank::Ace, Suit::Spades);

    let mut t = merlin::Transcript::new(b"cipher-cards dealer-mental v1");
    t.append_message(b"map", b"card point");
    t.append_u64(b"card", 51);
    let mut wide = [0u8; 64];
    t.challenge_bytes(b"point", &mut wide);
    let m = RistrettoPoint::from_uniform_bytes(&wide);
    assert_eq!(card_point(ace_spades), m);

    let mut t = merlin::Transcript::new(b"cipher-cards dealer-mental v1");
    t.append_message(b"deck", b"initial");
    t.append_message(b"room", &ROOM);
    t.append_u64(b"hand", 1);
    t.append_message(b"joint", &joint.public().to_bytes());
    t.append_u64(b"cards", 52);
    t.append_u64(b"slot", 51);
    t.challenge_bytes(b"r", &mut wide);
    let r = Scalar::from_bytes_mod_order_wide(&wide);
    let c = deck.get(SlotId(51)).unwrap();
    assert_eq!(*c.c1(), RistrettoPoint::mul_base(&r));
    assert_eq!(*c.c2(), m + r * joint.public().point());

    let mut t = merlin::Transcript::new(b"cipher-cards dealer-mental v1");
    t.append_message(b"deck", b"commitment");
    t.append_message(b"room", &ROOM);
    t.append_u64(b"hand", 1);
    t.append_u64(b"cards", 52);
    for c in deck.ciphertexts() {
        t.append_message(b"ct", &c.to_bytes());
    }
    let mut out = [0u8; 32];
    t.challenge_bytes(b"commitment", &mut out);
    assert_eq!(deck.commitment(), out);
}

#[test]
fn key_setup_is_verifiable_from_public_shares() {
    let mut dealers: Vec<MentalDealer> = (0..3).map(dealer).collect();
    let msgs = shuffle_all(&mut dealers, 1);
    deliver_all(&mut dealers, &msgs);
    let seats = SeatSet::first_n(3);
    let shares: BTreeMap<Seat, KeyShare> = msgs.iter().map(|(s, m)| (*s, share_of(m))).collect();
    let joint = JointKey::from_shares(ROOM, 1, &seats, &shares).unwrap();
    assert_eq!(Some(&joint), dealers[0].joint_key());
    assert!(dealers[0]
        .initial_deck()
        .unwrap()
        .is_initial(ROOM, DeckSpec::SINGLE, &joint));

    let invalid = |seat: u8, reason: &str| DealError::InvalidMessage {
        seat: Seat(seat),
        reason: reason.into(),
    };
    let mut missing = shares.clone();
    missing.remove(&Seat(1));
    assert_eq!(
        JointKey::from_shares(ROOM, 1, &seats, &missing),
        Err(invalid(1, "missing key share"))
    );
    let mut extra = shares.clone();
    extra.insert(Seat(5), shares[&Seat(0)].clone());
    assert_eq!(
        JointKey::from_shares(ROOM, 1, &seats, &extra),
        Err(DealError::UnknownSeat(Seat(5)))
    );
    let mut swapped = shares.clone();
    swapped.insert(Seat(2), shares[&Seat(1)].clone());
    assert_eq!(
        JointKey::from_shares(ROOM, 1, &seats, &swapped),
        Err(invalid(2, "proof of knowledge does not verify"))
    );
    for (room, hand) in [([0x22; 32], 1), (ROOM, 2)] {
        assert!(matches!(
            JointKey::from_shares(room, hand, &seats, &shares),
            Err(DealError::InvalidMessage { .. })
        ));
    }
    assert!(JointKey::from_shares(ROOM, 1, &SeatSet::first_n(2), &shares).is_err());
}

#[test]
fn debug_output_shows_the_deck_commitment_only() {
    let dealers = keygen(2, 1);
    let deck = dealers[0].initial_deck().unwrap();
    let shown = format!("{deck:?}");
    assert_eq!(
        shown,
        format!(
            "EncryptedDeck {{ hand: 1, cards: 52, commitment: \"{}\" }}",
            hex(&deck.commitment())
        )
    );
    assert!(format!("{:?}", dealers[0]).contains("commitment"));
    assert!(format!("{:?}", deck.ciphertexts()[0]).starts_with("Ciphertext("));
}
