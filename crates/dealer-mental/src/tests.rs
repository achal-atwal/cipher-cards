//! Key-setup tests: agreement through the `Dealer` trait, pinned test vectors, and every
//! kind of bad share rejected without changing the dealer.

use std::collections::BTreeMap;

use cipher_cards_core::{DealStep, DealerTask, DeckSpec, Seat, SeatSet, ShuffleRounds, SlotId};
use cipher_cards_dealer::{DealError, Dealer, DealerInput, DealerMsg, DealerOutput, HandSetup};
use curve25519_dalek::ristretto::RistrettoPoint;
use curve25519_dalek::scalar::Scalar;

use crate::{KeyContext, KeyError, KeyShare, MentalDealer, MentalMsg, SchnorrProof, SecretKey};

pub(crate) const ROOM: [u8; 32] = [0x11; 32];

pub(crate) fn seed(seat: u8) -> [u8; 32] {
    [seat + 1; 32]
}

pub(crate) fn setup(hand: u32, seats: u8) -> HandSetup {
    HandSetup {
        hand,
        deck: DeckSpec::SINGLE,
        seats: SeatSet::first_n(seats),
        // The floor, to keep tests fast.
        shuffle_rounds: ShuffleRounds::MIN,
    }
}

pub(crate) fn dealer(seat: u8) -> MentalDealer {
    MentalDealer::new(Seat(seat), ROOM, seed(seat))
}

/// Starts hand `hand` on every dealer and returns each seat's outgoing key-share message.
pub(crate) fn shuffle_all(dealers: &mut [MentalDealer], hand: u32) -> Vec<(Seat, DealerMsg)> {
    let seats = dealers.len() as u8;
    dealers
        .iter_mut()
        .map(|d| {
            let out = d.handle(DealerInput::Shuffle(setup(hand, seats))).unwrap();
            let [DealerOutput::Send(msg)] = out.as_slice() else {
                panic!("expected one Send, got {out:?}");
            };
            (d.seat(), msg.clone())
        })
        .collect()
}

/// Delivers every message to every other dealer and returns what they send in reply (the
/// shuffles that became due).
pub(crate) fn deliver_all(
    dealers: &mut [MentalDealer],
    msgs: &[(Seat, DealerMsg)],
) -> Vec<(Seat, DealerMsg)> {
    let mut replies = Vec::new();
    for (from, msg) in msgs {
        for d in dealers.iter_mut().filter(|d| d.seat() != *from) {
            let out = d
                .handle(DealerInput::Message {
                    from: *from,
                    msg: msg.clone(),
                })
                .unwrap();
            for o in out {
                let DealerOutput::Send(reply) = o else {
                    panic!("dealers only send, got {o:?}");
                };
                replies.push((d.seat(), reply));
            }
        }
    }
    replies
}

/// Key setup only: every dealer holds the joint key; seat 0 has shuffled but its shuffle is
/// not delivered.
pub(crate) fn keygen(seats: u8, hand: u32) -> Vec<MentalDealer> {
    let mut dealers: Vec<MentalDealer> = (0..seats).map(dealer).collect();
    let msgs = shuffle_all(&mut dealers, hand);
    deliver_all(&mut dealers, &msgs);
    dealers
}

/// Runs hand `hand` to the end of the shuffle; returns the dealers and every message sent,
/// in order.
pub(crate) fn run_hand(seats: u8, hand: u32) -> (Vec<MentalDealer>, Vec<(Seat, DealerMsg)>) {
    let mut dealers: Vec<MentalDealer> = (0..seats).map(dealer).collect();
    let mut log = shuffle_all(&mut dealers, hand);
    let mut next = log.clone();
    while !next.is_empty() {
        next = deliver_all(&mut dealers, &next);
        log.extend(next.iter().cloned());
    }
    (dealers, log)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn share_of(msg: &DealerMsg) -> KeyShare {
    let MentalMsg::KeyShare(share) = MentalMsg::from_dealer_msg(Seat(0), msg).unwrap() else {
        panic!("not a key share");
    };
    share
}

fn msg_of(share: KeyShare, hand: u32) -> DealerMsg {
    MentalMsg::KeyShare(share)
        .to_dealer_msg(Seat(0), hand)
        .unwrap()
}

#[test]
fn every_dealer_derives_the_same_joint_key() {
    let dealers = keygen(4, 1);
    let joint = dealers[0].joint_key().unwrap().clone();
    assert_eq!(joint.hand(), 1);
    assert_eq!(joint.seats(), SeatSet::first_n(4));
    for d in &dealers {
        assert_eq!(d.joint_key(), Some(&joint));
        assert!(d.pending().is_empty());
        let own = d.key_share().unwrap();
        assert_eq!(joint.keys()[&d.seat()].to_bytes(), own.public);
    }
    // PK = Σ pk_i = (Σ sk_i)·G.
    let sum: Scalar = dealers.iter().map(|d| d.secret().unwrap().scalar()).sum();
    assert_eq!(*joint.public().point(), RistrettoPoint::mul_base(&sum));
}

#[test]
fn dealers_reseat_only_before_their_first_hand() {
    // Seats 1 and 2 swapped in the lobby: each dealer deals as its new seat.
    let mut dealers = vec![dealer(0), dealer(1), dealer(2)];
    assert!(dealers[1].reseat(Seat(2)));
    assert!(dealers[2].reseat(Seat(1)));
    dealers.swap(1, 2);
    let msgs = shuffle_all(&mut dealers, 1);
    deliver_all(&mut dealers, &msgs);
    let joint = dealers[0].joint_key().unwrap().clone();
    for d in &dealers {
        assert_eq!(d.joint_key(), Some(&joint));
        assert_eq!(
            joint.keys()[&d.seat()].to_bytes(),
            d.key_share().unwrap().public
        );
    }
    assert!(!dealers[1].reseat(Seat(0)));
    assert_eq!(dealers[1].seat(), Seat(1));
}

#[test]
fn the_joint_key_needs_every_share() {
    let mut dealers: Vec<MentalDealer> = (0..3).map(dealer).collect();
    let msgs = shuffle_all(&mut dealers, 1);
    let d0 = &mut dealers[0];
    assert_eq!(d0.pending(), [Seat(1), Seat(2)].into_iter().collect());
    let (from, msg) = msgs[1].clone();
    d0.handle(DealerInput::Message { from, msg }).unwrap();
    assert_eq!(d0.pending(), [Seat(2)].into_iter().collect());
    assert!(d0.joint_key().is_none());
    let (from, msg) = msgs[2].clone();
    d0.handle(DealerInput::Message { from, msg }).unwrap();
    assert!(d0.pending().is_empty());
    assert!(d0.joint_key().is_some());
}

#[test]
fn keys_are_deterministic_and_fresh_per_hand_room_and_seat() {
    let share = |seat: u8, room: [u8; 32], seed: [u8; 32], hand: u32| {
        let mut d = MentalDealer::new(Seat(seat), room, seed);
        d.handle(DealerInput::Shuffle(setup(hand, 3))).unwrap();
        d.key_share().unwrap().clone()
    };
    let a = share(0, ROOM, seed(0), 1);
    assert_eq!(a, share(0, ROOM, seed(0), 1));
    assert_ne!(a.public, share(0, ROOM, seed(0), 2).public);
    assert_ne!(a.public, share(0, [0x22; 32], seed(0), 1).public);
    assert_ne!(a.public, share(0, ROOM, seed(9), 1).public);
    // The same seed in another seat still gives another key.
    assert_ne!(a.public, share(1, ROOM, seed(0), 1).public);
    // A later hand's key does not depend on what happened before it.
    let mut d = dealer(0);
    d.handle(DealerInput::Shuffle(setup(1, 3))).unwrap();
    d.handle(DealerInput::Shuffle(setup(2, 3))).unwrap();
    assert_eq!(d.key_share(), Some(&share(0, ROOM, seed(0), 2)));
}

#[test]
fn key_setup_vectors_are_pinned() {
    // Pins seed → key derivation, the transcript and the wire encoding across platforms and
    // releases. Change only on purpose (and bump `TRANSCRIPT_LABEL`).
    let mut dealers: Vec<MentalDealer> = (0..3).map(dealer).collect();
    let msgs = shuffle_all(&mut dealers, 1);
    deliver_all(&mut dealers, &msgs);
    let share = share_of(&msgs[0].1);
    assert_eq!(
        hex(&share.public),
        "5cfae9fc5992f941bf93da989501e73f04c0f8b2ec5f77c723349336144e2b46"
    );
    assert_eq!(
        hex(&share.proof.commitment),
        "744a459dd2cf7cb6f13ffdafe0f43662f712383aba37c3de87277c662287e32c"
    );
    assert_eq!(
        hex(&share.proof.response),
        "5fc0ca28b44492cc9d314ded00c8ed8f484bb0c2f6c6b1d1974a8e0fba425608"
    );
    let joint = dealers[0].joint_key().unwrap().public().to_bytes();
    assert_eq!(
        hex(&joint),
        "84940c69c133a791982b82b684d2a5c72855430bf6f88a02b9788c99ec8b9165"
    );
    // Variant tag, then the three 32-byte arrays (fixed-size, no length prefixes).
    assert_eq!(msgs[0].1.body.len(), 97);
    assert_eq!(msgs[0].1.body[0], 0);
    assert_eq!(msgs[0].1.body[1..33], share.public);
}

/// Rebuilds the documented transcript layout by hand (see `CONTEXT.md`) and checks a share
/// against the Schnorr equation `s·G = R + c·pk`, independently of `KeyShare::verify`.
#[test]
fn transcript_layout_matches_the_documented_format() {
    let mut dealers: Vec<MentalDealer> = (0..3).map(dealer).collect();
    let msgs = shuffle_all(&mut dealers, 1);
    let share = share_of(&msgs[1].1);
    let mut t = merlin::Transcript::new(b"cipher-cards dealer-mental v1");
    t.append_message(b"proof", b"schnorr-pok");
    t.append_message(b"room", &ROOM);
    t.append_u64(b"hand", 1);
    t.append_u64(b"seat", 1);
    t.append_message(b"seats", &[0, 1, 2]);
    t.append_message(b"pk", &share.public);
    t.append_message(b"R", &share.proof.commitment);
    let mut wide = [0u8; 64];
    t.challenge_bytes(b"c", &mut wide);
    let c = Scalar::from_bytes_mod_order_wide(&wide);
    let s = Scalar::from_canonical_bytes(share.proof.response).unwrap();
    let decode = |b: [u8; 32]| {
        curve25519_dalek::ristretto::CompressedRistretto(b)
            .decompress()
            .unwrap()
    };
    let (pk, r) = (decode(share.public), decode(share.proof.commitment));
    assert_eq!(RistrettoPoint::mul_base(&s), r + c * pk);
}

#[test]
fn proofs_are_bound_to_room_hand_seat_and_seats() {
    let sk = SecretKey::from_uniform_bytes(&[5; 64]).unwrap();
    let context = KeyContext {
        room: ROOM,
        hand: 3,
        seat: Seat(1),
        seats: SeatSet::first_n(3),
    };
    let share = sk.prove(&context, &[9; 32]);
    assert_eq!(share.verify(&context), Ok(sk.public_key()));
    // Different randomness: another valid proof for the same key.
    let again = sk.prove(&context, &[8; 32]);
    assert_ne!(again.proof, share.proof);
    assert_eq!(again.verify(&context), Ok(sk.public_key()));

    let others = [
        KeyContext {
            room: [0x12; 32],
            ..context.clone()
        },
        KeyContext {
            hand: 4,
            ..context.clone()
        },
        KeyContext {
            seat: Seat(2),
            ..context.clone()
        },
        KeyContext {
            seats: SeatSet::first_n(4),
            ..context.clone()
        },
    ];
    for other in &others {
        assert_eq!(share.verify(other), Err(KeyError::BadProof), "{other:?}");
    }
}

#[test]
fn malformed_shares_are_rejected() {
    let sk = SecretKey::from_uniform_bytes(&[5; 64]).unwrap();
    let context = KeyContext {
        room: ROOM,
        hand: 1,
        seat: Seat(0),
        seats: SeatSet::first_n(2),
    };
    let share = sk.prove(&context, &[1; 32]);
    let with = |f: &dyn Fn(&mut KeyShare)| {
        let mut s = share.clone();
        f(&mut s);
        s.verify(&context)
    };
    assert_eq!(with(&|s| s.public = [0; 32]), Err(KeyError::IdentityKey));
    assert_eq!(
        with(&|s| s.public = [0xff; 32]),
        Err(KeyError::InvalidPoint)
    );
    assert_eq!(
        with(&|s| s.proof.response = [0xff; 32]),
        Err(KeyError::NonCanonicalScalar)
    );
    assert_eq!(with(&|s| s.proof.response[0] ^= 1), Err(KeyError::BadProof));
    assert_eq!(
        with(&|s| s.proof.commitment[0] ^= 1),
        Err(KeyError::BadProof)
    );
    assert_eq!(
        with(&|s| s.proof.commitment = [0xff; 32]),
        Err(KeyError::BadProof)
    );
    // Rogue key: a seat that wants PK = X publishes X − pk_0 without knowing its secret;
    // the best it can attach is a proof for some other key.
    let target = RistrettoPoint::mul_base(&Scalar::from(42u64));
    let rogue = (target - sk.public_key().point()).compress().to_bytes();
    assert_eq!(with(&|s| s.public = rogue), Err(KeyError::BadProof));
    assert!(SecretKey::from_uniform_bytes(&[0; 64]).is_none());
}

/// Snapshot of what a rejected message must not change.
fn state(d: &MentalDealer) -> (SeatSet, Option<[u8; 32]>) {
    (d.pending(), d.joint_key().map(|j| j.public().to_bytes()))
}

#[test]
fn bad_messages_are_rejected_without_changing_the_dealer() {
    let mut dealers: Vec<MentalDealer> = (0..3).map(dealer).collect();
    let msgs = shuffle_all(&mut dealers, 1);
    let share1 = share_of(&msgs[1].1);
    let share2 = share_of(&msgs[2].1);
    let other_room = {
        let mut d = MentalDealer::new(Seat(1), [0x22; 32], seed(1));
        d.handle(DealerInput::Shuffle(setup(1, 3))).unwrap();
        d.key_share().unwrap().clone()
    };
    let hand2 = {
        let mut d = dealer(1);
        d.handle(DealerInput::Shuffle(setup(2, 3))).unwrap();
        d.key_share().unwrap().clone()
    };
    let invalid = |seat: u8, reason: &str| DealError::InvalidMessage {
        seat: Seat(seat),
        reason: reason.into(),
    };
    let bad_proof = invalid(1, "proof of knowledge does not verify");
    let mut trailing = msgs[1].1.clone();
    trailing.body.push(0);
    let cases: Vec<(u8, DealerMsg, DealError)> = vec![
        // Seat 1's share replayed as seat 2's.
        (
            2,
            msgs[1].1.clone(),
            invalid(2, "proof of knowledge does not verify"),
        ),
        // Seat 2's key with seat 1's proof.
        (
            1,
            msg_of(
                KeyShare {
                    public: share2.public,
                    proof: share1.proof.clone(),
                },
                1,
            ),
            bad_proof.clone(),
        ),
        // The same seat's share from another room, or from hand 2 relabelled as hand 1.
        (1, msg_of(other_room, 1), bad_proof.clone()),
        (1, msg_of(hand2.clone(), 1), bad_proof),
        (
            1,
            msg_of(hand2, 2),
            DealError::WrongHand {
                expected: 1,
                got: 2,
            },
        ),
        (
            1,
            msg_of(
                KeyShare {
                    public: [0; 32],
                    proof: share1.proof.clone(),
                },
                1,
            ),
            invalid(1, "identity public key"),
        ),
        (
            1,
            DealerMsg {
                hand: 1,
                body: vec![7, 1, 2],
            },
            invalid(1, "undecodable message"),
        ),
        (1, trailing, invalid(1, "undecodable message")),
        (7, msgs[1].1.clone(), DealError::UnknownSeat(Seat(7))),
    ];
    let d0 = &mut dealers[0];
    for (from, msg, expected) in cases {
        let before = state(d0);
        assert_eq!(d0.verify(Seat(from), &msg), Err(expected.clone()));
        let input = DealerInput::Message {
            from: Seat(from),
            msg,
        };
        assert_eq!(d0.handle(input), Err(expected));
        assert_eq!(state(d0), before);
    }
    // The honest shares still complete the key afterwards.
    deliver_all(&mut dealers, &msgs);
    assert!(dealers.iter().all(|d| d.joint_key().is_some()));
}

#[test]
fn resends_are_harmless_and_equivocation_is_rejected() {
    let mut dealers = keygen(3, 1);
    let msgs = shuffle_all(&mut dealers, 1);
    deliver_all(&mut dealers, &msgs);
    let d0 = &mut dealers[0];
    let before = state(d0);
    // The same share again (also the dealer's own share echoed back).
    for (from, msg) in &msgs {
        let input = DealerInput::Message {
            from: *from,
            msg: msg.clone(),
        };
        assert_eq!(d0.handle(input), Ok(Vec::new()));
    }
    assert_eq!(state(d0), before);
    // Seat 1 sends a second, different (but well-formed) share for the same hand.
    let mut twin = MentalDealer::new(Seat(1), ROOM, [0x99; 32]);
    let out = twin.handle(DealerInput::Shuffle(setup(1, 3))).unwrap();
    let [DealerOutput::Send(second)] = out.as_slice() else {
        panic!("expected one Send");
    };
    let conflict = DealError::InvalidMessage {
        seat: Seat(1),
        reason: "conflicting key share".into(),
    };
    assert_eq!(d0.verify(Seat(1), second), Err(conflict.clone()));
    let input = DealerInput::Message {
        from: Seat(1),
        msg: second.clone(),
    };
    assert_eq!(d0.handle(input), Err(conflict));
    assert_eq!(state(d0), before);
}

#[test]
fn messages_and_tasks_need_a_hand_and_the_dealer_a_seat() {
    let mut d = dealer(0);
    let msg = DealerMsg {
        hand: 1,
        body: Vec::new(),
    };
    assert_eq!(d.verify(Seat(1), &msg), Err(DealError::NoHand));
    let task = DealerTask::Deal(vec![DealStep::private(SlotId(0), Seat(0))]);
    assert_eq!(
        d.handle(DealerInput::Task(task.clone())),
        Err(DealError::NoHand)
    );
    // A dealer whose seat is not in the hand takes no part in it.
    let mut outsider = dealer(5);
    assert_eq!(
        outsider.handle(DealerInput::Shuffle(setup(1, 3))),
        Err(DealError::UnknownSeat(Seat(5)))
    );
    assert_eq!(outsider.hand(), None);
    // Once in a hand, a task is taken (its shares go out); a second one must wait.
    let (mut dealers, _) = run_hand(2, 1);
    assert!(dealers[0].verifier().unwrap().is_shuffled());
    dealers[0].handle(DealerInput::Task(task.clone())).unwrap();
    assert_eq!(dealers[0].task(), Some(&task));
    assert_eq!(
        dealers[0].handle(DealerInput::Task(task)),
        Err(DealError::TaskPending)
    );
    // A new hand replaces the old keys; late messages for the old hand are refused.
    let old = shuffle_all(&mut dealers, 1);
    dealers[0]
        .handle(DealerInput::Shuffle(setup(2, 2)))
        .unwrap();
    assert!(dealers[0].joint_key().is_none());
    assert_eq!(
        dealers[0].verify(Seat(1), &old[1].1),
        Err(DealError::WrongHand {
            expected: 2,
            got: 1
        })
    );
}

#[test]
fn works_as_a_boxed_dealer() {
    let mut dealers: Vec<Box<dyn Dealer>> = (0..2)
        .map(|s| Box::new(dealer(s)) as Box<dyn Dealer>)
        .collect();
    let mut sent = Vec::new();
    for (s, d) in dealers.iter_mut().enumerate() {
        for out in d.handle(DealerInput::Shuffle(setup(1, 2))).unwrap() {
            let DealerOutput::Send(msg) = out else {
                panic!("key setup only sends");
            };
            sent.push((Seat(s as u8), msg));
        }
    }
    for (from, msg) in &sent {
        let to = 1 - usize::from(from.index());
        assert_eq!(dealers[to].verify(*from, msg), Ok(()));
        dealers[to]
            .handle(DealerInput::Message {
                from: *from,
                msg: msg.clone(),
            })
            .unwrap();
    }
}

#[test]
fn debug_output_hides_secrets() {
    let dealers = keygen(2, 1);
    let shown = format!("{:?}", dealers[0]);
    let secret = hex(&dealers[0].secret().unwrap().scalar().to_bytes());
    assert!(!shown.contains(&secret));
    assert!(shown.starts_with("MentalDealer { seat: Seat(0), hand: Some(1)"));
    assert_eq!(
        format!("{:?}", dealers[0].secret().unwrap()),
        "SecretKey(..)"
    );
    let keys: BTreeMap<_, _> = dealers[0].joint_key().unwrap().keys().clone();
    assert_eq!(keys.len(), 2);
    let proof = SchnorrProof {
        commitment: [0; 32],
        response: [0; 32],
    };
    assert!(format!("{proof:?}").starts_with("SchnorrProof"));
}
