//! Decryption-share and dealing tests: Chaum–Pedersen proofs (binding, malformed input,
//! hedged determinism, the documented transcript, pinned vectors), the private deal, public
//! reveals, opening owned cards, and bad share messages.

use std::collections::{BTreeMap, VecDeque};

use cipher_cards_core::{Card, DealStep, DealerTask, Revealed, Seat, SeatSet, SlotId};
use cipher_cards_dealer::{DealError, Dealer, DealerInput, DealerMsg, DealerOutput, SlotState};
use curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use merlin::Transcript;

use crate::tests::{dealer, hex, run_hand, setup, shuffle_all, ROOM};
use crate::{
    CardPoints, DecryptionShare, HandVerifier, MentalDealer, MentalMsg, OpenError, PublicKey,
    ShareContext, ShareError, SharesMsg, TRANSCRIPT_LABEL,
};

/// Every card of the shuffled deck, decrypted with the sum of all secret keys (test only).
pub(crate) fn truth(dealers: &[MentalDealer]) -> Vec<Card> {
    let secret: Scalar = dealers.iter().map(|d| d.secret().unwrap().scalar()).sum();
    let points = CardPoints::new();
    dealers[0]
        .deck()
        .unwrap()
        .ciphertexts()
        .iter()
        .map(|c| points.card(&(c.c2() - secret * c.c1())).unwrap())
        .collect()
}

fn verifier(d: &MentalDealer) -> &HandVerifier {
    d.verifier().unwrap()
}

fn context<'a>(d: &'a MentalDealer, seat: Seat, slot: SlotId) -> ShareContext<'a> {
    verifier(d).share_context(seat, slot).unwrap()
}

/// What each seat's dealer emitted besides messages.
pub(crate) type Results = BTreeMap<Seat, Vec<DealerOutput>>;

pub(crate) fn route(
    from: Seat,
    out: Vec<DealerOutput>,
    queue: &mut VecDeque<(Seat, DealerMsg)>,
    results: &mut Results,
) {
    for o in out {
        match o {
            DealerOutput::Send(msg) => queue.push_back((from, msg)),
            other => results.entry(from).or_default().push(other),
        }
    }
}

/// Delivers queued messages (FIFO, every other dealer) until none is left; returns them in
/// order.
pub(crate) fn pump(
    dealers: &mut [MentalDealer],
    mut queue: VecDeque<(Seat, DealerMsg)>,
    results: &mut Results,
) -> Vec<(Seat, DealerMsg)> {
    let mut sent = Vec::new();
    while let Some((from, msg)) = queue.pop_front() {
        sent.push((from, msg.clone()));
        for d in dealers.iter_mut().filter(|d| d.seat() != from) {
            let out = d
                .handle(DealerInput::Message {
                    from,
                    msg: msg.clone(),
                })
                .unwrap();
            route(d.seat(), out, &mut queue, results);
        }
    }
    sent
}

/// Gives `task` to every dealer and delivers everything that follows.
pub(crate) fn run_task(
    dealers: &mut [MentalDealer],
    task: &DealerTask,
) -> (Results, Vec<(Seat, DealerMsg)>) {
    let mut results = Results::new();
    let mut queue = VecDeque::new();
    for d in dealers.iter_mut() {
        let out = d.handle(DealerInput::Task(task.clone())).unwrap();
        route(d.seat(), out, &mut queue, &mut results);
    }
    let sent = pump(dealers, queue, &mut results);
    (results, sent)
}

fn shares_of(msg: &DealerMsg) -> SharesMsg {
    match MentalMsg::from_dealer_msg(Seat(0), msg).unwrap() {
        MentalMsg::Shares(s) => s,
        _ => panic!("not shares"),
    }
}

fn shares_msg(shares: Vec<DecryptionShare>) -> DealerMsg {
    MentalMsg::Shares(SharesMsg { shares })
        .to_dealer_msg(Seat(0), 1)
        .unwrap()
}

fn privates(results: &Results, seat: Seat) -> BTreeMap<SlotId, (Seat, Card)> {
    results
        .get(&seat)
        .into_iter()
        .flatten()
        .filter_map(|o| match *o {
            DealerOutput::Private { seat, slot, card } => Some((slot, (seat, card))),
            _ => None,
        })
        .collect()
}

pub(crate) fn done(results: &Results, seat: Seat) -> Vec<Revealed> {
    results
        .get(&seat)
        .into_iter()
        .flatten()
        .filter_map(|o| match o {
            DealerOutput::Done(cards) => Some(cards.clone()),
            _ => None,
        })
        .collect()
}

/// Bluff-like initial deal for 3 seats: slots 0–5 round-robin, slot 6 face up.
pub(crate) fn deal_task() -> DealerTask {
    let mut steps: Vec<DealStep> = (0..6)
        .map(|i| DealStep::private(SlotId(i), Seat((i % 3) as u8)))
        .collect();
    steps.push(DealStep::public(SlotId(6)));
    DealerTask::Deal(steps)
}

#[test]
fn shares_verify_and_combine_to_the_card() {
    let (dealers, _) = run_hand(3, 1);
    let cards = truth(&dealers);
    for slot in [SlotId(0), SlotId(51)] {
        let mut sum = RistrettoPoint::default();
        for d in &dealers {
            let ctx = context(&dealers[0], d.seat(), slot);
            let share = d.secret().unwrap().decryption_share(&ctx, &[7; 32]);
            assert_eq!(share.slot, slot);
            let point = share.verify(&ctx).unwrap();
            assert_eq!(point, d.secret().unwrap().scalar() * ctx.ciphertext.c1());
            sum += point;
        }
        let ct = dealers[0].deck().unwrap().get(slot).unwrap();
        let card = CardPoints::new().card(&(ct.c2() - sum)).unwrap();
        assert_eq!(card, cards[usize::from(slot.0)]);
    }
}

#[test]
fn share_proofs_are_bound_to_their_context() {
    let (dealers, _) = run_hand(3, 1);
    let d = &dealers[1];
    let ctx = context(d, Seat(1), SlotId(3));
    let share = d.secret().unwrap().decryption_share(&ctx, &[7; 32]);
    assert!(share.verify(&ctx).is_ok());

    let other_key: PublicKey = verifier(d).joint_key().unwrap().keys()[&Seat(0)];
    let other_ct = *d.deck().unwrap().get(SlotId(4)).unwrap();
    let changes: Vec<(&str, ShareContext<'_>)> = vec![
        (
            "room",
            ShareContext {
                room: [0x22; 32],
                ..ctx
            },
        ),
        ("hand", ShareContext { hand: 2, ..ctx }),
        (
            "seat",
            ShareContext {
                seat: Seat(2),
                ..ctx
            },
        ),
        (
            "deck",
            ShareContext {
                deck: [0; 32],
                ..ctx
            },
        ),
        (
            "key",
            ShareContext {
                key: &other_key,
                ..ctx
            },
        ),
        (
            "ciphertext",
            ShareContext {
                ciphertext: &other_ct,
                ..ctx
            },
        ),
    ];
    for (what, changed) in changes {
        assert_eq!(share.verify(&changed), Err(ShareError::BadProof), "{what}");
    }
    let moved = ShareContext {
        slot: SlotId(4),
        ..ctx
    };
    assert_eq!(share.verify(&moved), Err(ShareError::WrongSlot));
    let relabelled = DecryptionShare {
        slot: SlotId(4),
        ..share.clone()
    };
    assert_eq!(relabelled.verify(&moved), Err(ShareError::BadProof));
}

#[test]
fn malformed_shares_are_rejected() {
    let (dealers, _) = run_hand(2, 1);
    let d = &dealers[0];
    let ctx = context(d, Seat(0), SlotId(0));
    let share = d.secret().unwrap().decryption_share(&ctx, &[7; 32]);
    let with = |f: &dyn Fn(&mut DecryptionShare)| {
        let mut s = share.clone();
        f(&mut s);
        s.verify(&ctx)
    };
    assert_eq!(
        with(&|s| s.share = [0xff; 32]),
        Err(ShareError::InvalidPoint)
    );
    // A valid point that is not `sk·c1` (the share of another slot).
    let elsewhere = d
        .secret()
        .unwrap()
        .decryption_share(&context(d, Seat(0), SlotId(1)), &[7; 32]);
    assert_eq!(
        with(&|s| s.share = elsewhere.share),
        Err(ShareError::BadProof)
    );
    // The identity share (as if the secret were zero).
    assert_eq!(
        with(&|s| s.share = CompressedRistretto::default().to_bytes()),
        Err(ShareError::BadProof)
    );
    assert_eq!(
        with(&|s| s.proof.challenge = [0xff; 32]),
        Err(ShareError::NonCanonicalScalar)
    );
    assert_eq!(
        with(&|s| s.proof.response = [0xff; 32]),
        Err(ShareError::NonCanonicalScalar)
    );
    assert_eq!(
        with(&|s| s.proof.response[0] ^= 1),
        Err(ShareError::BadProof)
    );
    assert_eq!(
        with(&|s| s.proof.challenge[0] ^= 1),
        Err(ShareError::BadProof)
    );
    assert_eq!(
        with(&|s| s.proof = elsewhere.proof.clone()),
        Err(ShareError::BadProof)
    );
}

#[test]
fn shares_are_deterministic_and_hedged() {
    let (dealers, _) = run_hand(2, 1);
    let d = &dealers[0];
    let ctx = context(d, Seat(0), SlotId(9));
    let secret = d.secret().unwrap();
    let a = secret.decryption_share(&ctx, &[1; 32]);
    assert_eq!(a, secret.decryption_share(&ctx, &[1; 32]));
    let b = secret.decryption_share(&ctx, &[2; 32]);
    assert_eq!(
        a.share, b.share,
        "the share itself is fixed by key and ciphertext"
    );
    assert_ne!(a.proof, b.proof, "the proof nonce absorbs the randomness");
    assert!(b.verify(&ctx).is_ok());
    // Same randomness, another slot: another nonce.
    let c = secret.decryption_share(&context(d, Seat(0), SlotId(10)), &[1; 32]);
    assert_ne!(a.proof.response, c.proof.response);
}

#[test]
fn the_share_transcript_matches_the_documented_format() {
    let (dealers, _) = run_hand(3, 1);
    let d = &dealers[2];
    let slot = SlotId(5);
    let ctx = context(d, Seat(2), slot);
    let share = d.secret().unwrap().decryption_share(&ctx, &[3; 32]);
    let point = CompressedRistretto(share.share).decompress().unwrap();
    let c = Scalar::from_canonical_bytes(share.proof.challenge).unwrap();
    let s = Scalar::from_canonical_bytes(share.proof.response).unwrap();
    let pk = *verifier(d).joint_key().unwrap().keys()[&Seat(2)].point();
    let c1 = *ctx.ciphertext.c1();
    let a = RistrettoPoint::mul_base(&s) - c * pk;
    let b = s * c1 - c * point;

    let mut t = Transcript::new(b"cipher-cards dealer-mental v1");
    t.append_message(b"proof", b"chaum-pedersen");
    t.append_message(b"room", &ROOM);
    t.append_u64(b"hand", 1);
    t.append_u64(b"seat", 2);
    t.append_u64(b"slot", 5);
    t.append_message(b"deck", &d.deck().unwrap().commitment());
    t.append_message(b"pk", pk.compress().as_bytes());
    t.append_message(b"c1", c1.compress().as_bytes());
    t.append_message(b"share", &share.share);
    t.append_message(b"A", a.compress().as_bytes());
    t.append_message(b"B", b.compress().as_bytes());
    let mut wide = [0u8; 64];
    t.challenge_bytes(b"c", &mut wide);
    assert_eq!(Scalar::from_bytes_mod_order_wide(&wide), c);
    assert_eq!(TRANSCRIPT_LABEL, b"cipher-cards dealer-mental v1");
}

#[test]
fn a_private_deal_reaches_only_its_recipient() {
    let (mut dealers, _) = run_hand(3, 1);
    let cards = truth(&dealers);
    let task = deal_task();
    assert_eq!(
        verifier(&dealers[0]).reveal(&task),
        Err(OpenError::MissingShares {
            slot: SlotId(0),
            seats: [Seat(1), Seat(2)].into_iter().collect(),
        })
    );
    let (results, sent) = run_task(&mut dealers, &task);
    let mut expected_public = Revealed::new();
    expected_public.insert(SlotId(6), cards[6]);
    assert_eq!(verifier(&dealers[1]).reveal(&task), Ok(expected_public));

    // One share message per seat, holding its shares in task order: every slot except its
    // own private ones.
    assert_eq!(sent.len(), 3);
    for (from, msg) in &sent {
        let slots: Vec<u16> = shares_of(msg).shares.iter().map(|s| s.slot.0).collect();
        let expected: Vec<u16> = (0..7)
            .filter(|i| i == &6 || i % 3 != u16::from(from.0))
            .collect();
        assert_eq!(slots, expected, "{from}");
    }
    for d in &dealers {
        let seat = d.seat();
        let mine = privates(&results, seat);
        let expected: BTreeMap<SlotId, (Seat, Card)> = (0..6u16)
            .filter(|i| i % 3 == u16::from(seat.0))
            .map(|i| (SlotId(i), (seat, cards[usize::from(i)])))
            .collect();
        assert_eq!(mine, expected, "{seat} gets exactly its own cards");
        let mut public = Revealed::new();
        public.insert(SlotId(6), cards[6]);
        assert_eq!(done(&results, seat), [public]);
        assert_eq!(d.task(), None);
        let dealt = d.dealt().unwrap();
        assert_eq!(dealt.get(SlotId(1)), Some(SlotState::Private(Seat(1))));
        assert_eq!(dealt.get(SlotId(6)), Some(SlotState::Public));
        assert_eq!(dealt.get(SlotId(7)), None);
    }
    // Nobody else can open a private card: its owner's share is never published.
    let v = verifier(&dealers[0]);
    for i in 0..6u16 {
        let owner = Seat((i % 3) as u8);
        let others: SeatSet = (0..3).map(Seat).filter(|&s| s != owner).collect();
        assert_eq!(v.sharers(SlotId(i)), others);
        assert_eq!(
            v.open(SlotId(i)),
            Err(OpenError::MissingShares {
                slot: SlotId(i),
                seats: [owner].into_iter().collect(),
            })
        );
    }
    assert_eq!(v.open(SlotId(6)), Ok(cards[6]));
    assert_eq!(
        v.open(SlotId(7)),
        Err(OpenError::MissingShares {
            slot: SlotId(7),
            seats: SeatSet::first_n(3),
        })
    );
    assert_eq!(v.open(SlotId(52)), Err(OpenError::NotInDeck(SlotId(52))));

    // A public replay of the whole hand reaches the same shares, in any order.
    let (_, log) = run_hand(3, 1);
    for order in [false, true] {
        let mut public = HandVerifier::new(ROOM, setup(1, 3));
        for (from, msg) in &log {
            public.receive(*from, msg).unwrap();
        }
        let mut shares = sent.clone();
        if order {
            shares.reverse();
        }
        for (from, msg) in &shares {
            public.receive(*from, msg).unwrap();
        }
        assert_eq!(public.open(SlotId(6)), Ok(cards[6]));
        assert_eq!(public.sharers(SlotId(0)), v.sharers(SlotId(0)));
    }
}

#[test]
fn reports_are_checked_against_the_logged_shares() {
    let (mut dealers, _) = run_hand(3, 1);
    let cards = truth(&dealers);
    let task = deal_task();
    let mut public = Revealed::new();
    public.insert(SlotId(6), cards[6]);
    let reject = |reason: &str| Err(DealError::BadReport(reason.into()));
    assert_eq!(
        dealers[0].check_done(1, &task, &public),
        reject("task not dealt yet: slot 0 lacks decryption shares from seat 1, seat 2")
    );

    let (_, sent) = run_task(&mut dealers, &task);
    // Every dealer has applied its own shares, but the log has not given them back yet.
    for d in &dealers {
        assert_eq!(
            d.check_done(1, &task, &public),
            reject("task not dealt yet: own decryption shares not logged")
        );
    }
    for d in dealers.iter_mut() {
        let seat = d.seat();
        for (_, msg) in sent.iter().filter(|(from, _)| *from == seat) {
            let own = DealerInput::Message {
                from: seat,
                msg: msg.clone(),
            };
            assert_eq!(d.handle(own.clone()), Ok(vec![]));
            assert_eq!(d.handle(own), Ok(vec![]), "a second copy is a no-op");
        }
    }
    let mut wrong = public.clone();
    wrong.insert(SlotId(6), cards[0]);
    for d in &dealers {
        assert_eq!(d.check_done(1, &task, &public), Ok(()));
        assert_eq!(
            d.check_done(1, &task, &wrong),
            reject("reported cards differ from the decryption shares")
        );
        assert_eq!(
            d.check_done(2, &task, &public),
            reject("no dealer state for this hand")
        );
    }

    // Opening an owned card: only the owner's share is new.
    let challenge = DealerTask::Reveal(vec![SlotId(4)]);
    let mut shown = Revealed::new();
    shown.insert(SlotId(4), cards[4]);
    let (_, sent) = run_task(&mut dealers, &challenge);
    assert_eq!(dealers[0].check_done(1, &challenge, &shown), Ok(()));
    assert_eq!(
        dealers[1].check_done(1, &challenge, &shown),
        reject("task not dealt yet: own decryption shares not logged")
    );
    let (from, msg) = sent[0].clone();
    dealers[1]
        .handle(DealerInput::Message { from, msg })
        .unwrap();
    assert_eq!(dealers[1].check_done(1, &challenge, &shown), Ok(()));
}

#[test]
fn owned_cards_open_with_only_the_owners_share() {
    let (mut dealers, _) = run_hand(3, 1);
    let cards = truth(&dealers);
    run_task(&mut dealers, &deal_task());

    // The Bluff challenge: seat 1's slot 4 is turned over.
    let challenge = DealerTask::Reveal(vec![SlotId(4)]);
    let (results, sent) = run_task(&mut dealers, &challenge);
    assert_eq!(sent.len(), 1, "only the owner publishes");
    assert_eq!(sent[0].0, Seat(1));
    let slots: Vec<SlotId> = shares_of(&sent[0].1)
        .shares
        .iter()
        .map(|s| s.slot)
        .collect();
    assert_eq!(slots, [SlotId(4)]);
    let mut public = Revealed::new();
    public.insert(SlotId(4), cards[4]);
    for d in &dealers {
        assert_eq!(done(&results, d.seat()), [public.clone()]);
        assert!(privates(&results, d.seat()).is_empty());
        assert_eq!(d.dealt().unwrap().get(SlotId(4)), Some(SlotState::Public));
    }
    assert_eq!(verifier(&dealers[0]).open(SlotId(4)), Ok(cards[4]));

    // Several owners at once (a showdown), then a public card dealt later.
    let showdown = DealerTask::Reveal(vec![SlotId(0), SlotId(5)]);
    let (results, sent) = run_task(&mut dealers, &showdown);
    let senders: Vec<Seat> = sent.iter().map(|(s, _)| *s).collect();
    assert_eq!(senders, [Seat(0), Seat(2)]);
    assert_eq!(done(&results, Seat(1))[0].len(), 2);
    let later = DealerTask::Deal(vec![DealStep::public(SlotId(20))]);
    let (results, sent) = run_task(&mut dealers, &later);
    assert_eq!(sent.len(), 3);
    assert_eq!(done(&results, Seat(0))[0].get(SlotId(20)), Some(cards[20]));

    // Tasks are validated like every dealer's.
    let d = &mut dealers[0];
    assert_eq!(
        d.handle(DealerInput::Task(DealerTask::Reveal(vec![SlotId(6)]))),
        Err(DealError::AlreadyPublic(SlotId(6)))
    );
    assert_eq!(
        d.handle(DealerInput::Task(DealerTask::Reveal(vec![SlotId(30)]))),
        Err(DealError::NotDealt(SlotId(30)))
    );
    assert_eq!(
        d.handle(DealerInput::Task(deal_task())),
        Err(DealError::AlreadyDealt(SlotId(0)))
    );
    assert_eq!(d.task(), None);
}

#[test]
fn a_task_given_before_the_shuffle_is_dealt_when_it_completes() {
    let mut dealers: Vec<MentalDealer> = (0..3).map(dealer).collect();
    let keys = shuffle_all(&mut dealers, 1);
    let task = deal_task();
    let mut results = Results::new();
    for d in dealers.iter_mut() {
        let out = d.handle(DealerInput::Task(task.clone())).unwrap();
        assert!(out.is_empty(), "no shares before the shuffle");
        assert_eq!(d.task(), Some(&task));
    }
    let sent = pump(&mut dealers, keys.into_iter().collect(), &mut results);
    let kinds: Vec<u8> = sent
        .iter()
        .map(|(s, m)| match MentalMsg::from_dealer_msg(*s, m).unwrap() {
            MentalMsg::KeyShare(_) => 0,
            MentalMsg::Shuffle(_) => 1,
            MentalMsg::Shares(_) => 2,
            MentalMsg::Pick(_) => 3,
            MentalMsg::Transfer(_) => 4,
            MentalMsg::HeldShares(_) => 5,
        })
        .collect();
    assert_eq!(kinds, [0, 0, 0, 1, 1, 1, 2, 2, 2]);
    let cards = truth(&dealers);
    for d in &dealers {
        assert_eq!(privates(&results, d.seat()).len(), 2);
        assert_eq!(done(&results, d.seat())[0].get(SlotId(6)), Some(cards[6]));
    }
}

#[test]
fn waiting_on_names_the_seats_the_deal_needs_next() {
    let mut dealers: Vec<MentalDealer> = (0..3).map(dealer).collect();
    let keys = shuffle_all(&mut dealers, 1);
    let task = deal_task();
    for d in dealers.iter_mut() {
        d.handle(DealerInput::Task(task.clone())).unwrap();
    }
    let sent = pump(
        &mut dealers,
        keys.into_iter().collect(),
        &mut Results::new(),
    );
    let mut v = HandVerifier::new(ROOM, setup(1, 3));
    let seats = |s: &[u8]| s.iter().map(|&s| Seat(s)).collect::<SeatSet>();
    // Key shares, then the shuffles in seat order, then each seat's decryption shares.
    let want = [
        seats(&[0, 1, 2]),
        seats(&[1, 2]),
        seats(&[2]),
        seats(&[0]),
        seats(&[1]),
        seats(&[2]),
        seats(&[0, 1, 2]),
    ];
    for (i, (from, msg)) in sent.iter().enumerate() {
        if let Some(want) = want.get(i) {
            assert_eq!(v.waiting_on(Some(&task)), *want, "before message {i}");
        }
        if i >= 6 {
            assert!(v.waiting_on(Some(&task)).contains(*from));
        }
        v.receive(*from, msg).unwrap();
        if i >= 6 {
            assert!(!v.waiting_on(Some(&task)).contains(*from));
        }
    }
    // Dealt: nothing is due until the next task; opening a private card needs its owner.
    assert!(v.waiting_on(Some(&task)).is_empty());
    assert!(v.waiting_on(None).is_empty());
    let reveal = DealerTask::Reveal(vec![SlotId(0), SlotId(6)]);
    assert_eq!(v.waiting_on(Some(&reveal)), seats(&[0]));
    let reveal = DealerTask::Reveal(vec![SlotId(7)]);
    assert_eq!(v.waiting_on(Some(&reveal)), seats(&[0, 1, 2]));
}

/// Seat 2's view of the hand: `(slots with shares, task)`, to check nothing changed.
fn state(d: &MentalDealer) -> (Vec<(SlotId, SeatSet)>, Option<DealerTask>) {
    let v = verifier(d);
    (
        v.shared_slots().map(|s| (s, v.sharers(s))).collect(),
        d.task().cloned(),
    )
}

#[test]
fn bad_share_messages_are_rejected_without_changing_the_dealer() {
    // Before the shuffle completes.
    let mut early: Vec<MentalDealer> = (0..2).map(dealer).collect();
    let keys = shuffle_all(&mut early, 1);
    crate::tests::deliver_all(&mut early, &keys[..1]);
    let any = shares_msg(vec![DecryptionShare {
        slot: SlotId(0),
        share: [0; 32],
        proof: crate::DleqProof {
            challenge: [0; 32],
            response: [0; 32],
        },
    }]);
    assert_eq!(
        early[1].verify(Seat(0), &any),
        Err(DealError::InvalidMessage {
            seat: Seat(0),
            reason: "shares before the shuffle completed".into()
        })
    );

    let (mut dealers, _) = run_hand(3, 1);
    // Seat 0 is dealt slots 0 and 3; seat 1 publishes its shares of them.
    let honest = |slot: u16, by: usize, dealers: &[MentalDealer], r: u8| {
        let d = &dealers[by];
        d.secret()
            .unwrap()
            .decryption_share(&context(d, d.seat(), SlotId(slot)), &[r; 32])
    };
    let s0 = honest(0, 1, &dealers, 1);
    let s3 = honest(3, 1, &dealers, 1);
    let mut tampered = s3.clone();
    tampered.proof.response[0] ^= 1;
    let from_seat0 = honest(3, 0, &dealers, 1);
    let cases: Vec<(&str, DealerMsg, String)> = vec![
        ("empty", shares_msg(vec![]), "no decryption shares".into()),
        (
            "duplicate",
            shares_msg(vec![s0.clone(), s0.clone()]),
            "slot 0 appears twice".into(),
        ),
        (
            "outside the deck",
            shares_msg(vec![DecryptionShare {
                slot: SlotId(52),
                ..s0.clone()
            }]),
            "slot 52 is not in the deck".into(),
        ),
        (
            "bad proof",
            shares_msg(vec![s0.clone(), tampered]),
            "slot 3: decryption share proof does not verify".into(),
        ),
        (
            "moved to another slot",
            shares_msg(vec![DecryptionShare {
                slot: SlotId(3),
                ..s0.clone()
            }]),
            "slot 3: decryption share proof does not verify".into(),
        ),
        (
            "another seat's share",
            shares_msg(vec![from_seat0]),
            "slot 3: decryption share proof does not verify".into(),
        ),
        (
            "not a point",
            shares_msg(vec![DecryptionShare {
                share: [0xff; 32],
                ..s0.clone()
            }]),
            "slot 0: share is not a valid group element".into(),
        ),
    ];
    let before = state(&dealers[2]);
    for (what, msg, reason) in cases {
        let want = Err(DealError::InvalidMessage {
            seat: Seat(1),
            reason,
        });
        assert_eq!(dealers[2].verify(Seat(1), &msg), want, "{what}");
        let got = dealers[2].handle(DealerInput::Message { from: Seat(1), msg });
        assert_eq!(got.map(|_| ()), want, "{what}");
        assert_eq!(state(&dealers[2]), before, "{what}");
    }

    // The honest shares are accepted; a resend is harmless; another proof is equivocation.
    let good = shares_msg(vec![s0.clone(), s3]);
    let deliver = |d: &mut MentalDealer, msg: &DealerMsg| {
        d.handle(DealerInput::Message {
            from: Seat(1),
            msg: msg.clone(),
        })
    };
    assert_eq!(deliver(&mut dealers[2], &good), Ok(vec![]));
    let after = state(&dealers[2]);
    assert_ne!(after, before);
    assert_eq!(deliver(&mut dealers[2], &good), Ok(vec![]));
    let other_proof = shares_msg(vec![honest(0, 1, &dealers, 2)]);
    assert_eq!(
        deliver(&mut dealers[2], &other_proof),
        Err(DealError::InvalidMessage {
            seat: Seat(1),
            reason: "conflicting decryption share for slot 0".into()
        })
    );
    assert_eq!(state(&dealers[2]), after);
}

#[test]
fn dealing_is_deterministic_and_debug_shows_no_card() {
    let run = || {
        let (mut dealers, _) = run_hand(3, 1);
        run_task(&mut dealers, &deal_task()).1
    };
    let a = run();
    assert_eq!(a, run());
    let share = shares_of(&a[0].1).shares[0].clone();
    let shown = format!("{share:?}");
    assert!(shown.starts_with("DecryptionShare(slot 1, "), "{shown}");
    let out = DealerOutput::Private {
        seat: Seat(0),
        slot: SlotId(0),
        card: Card::from_index(0).unwrap(),
    };
    assert_eq!(
        format!("{out:?}"),
        "Private { seat: Seat(0), slot: SlotId(0), .. }"
    );
}

#[test]
fn share_vectors_are_pinned() {
    let (mut dealers, _) = run_hand(3, 1);
    let (results, sent) = run_task(&mut dealers, &deal_task());
    let sizes: Vec<usize> = sent.iter().map(|(_, m)| m.body.len()).collect();
    let first = &shares_of(&sent[0].1).shares[0];
    let mut digest = Transcript::new(b"test");
    for (_, m) in &sent {
        digest.append_message(b"msg", &m.body);
    }
    let mut out = [0u8; 32];
    digest.challenge_bytes(b"digest", &mut out);
    let cards: Vec<String> = privates(&results, Seat(0))
        .values()
        .map(|(_, c)| format!("{c:?}"))
        .collect();
    // Tag, count, then per share a 1-byte slot varint, the share and the proof (97 bytes).
    assert_eq!(sizes, [2 + 5 * 97; 3]);
    assert_eq!(first.slot, SlotId(1));
    assert_eq!(
        hex(&first.share),
        "90873238cf947ca25f32288dc052514f6a5090c9ada753307d6fe766746c531d"
    );
    assert_eq!(
        hex(&first.proof.challenge),
        "47103cc48511fb7397852d7d33bfe6684f7b7e04fced3d70e856746532861b07"
    );
    assert_eq!(
        hex(&first.proof.response),
        "af6154199dc9347e1dd5f9cd5cba4865db2ce0e39064bc853d154481790dc40b"
    );
    assert_eq!(
        hex(&out),
        "86fe422d930cec69ee53735d89d3578e06c53dc8ea9ef20d63422139db3ddbc4"
    );
    assert_eq!(
        cards,
        [
            "Card { suit: Spades, rank: Four }",
            "Card { suit: Clubs, rank: Five }"
        ]
    );
}
