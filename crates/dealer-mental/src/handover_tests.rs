//! Hand-over tests: the re-encryption proof (correctness, binding, malformed input), whole
//! transfers between dealers (only the receiver learns the card, chains, opening a
//! handed-over card, a public verifier agreeing), bad hand-overs, `waiting_on` and
//! `check_done`.

use std::collections::VecDeque;
use std::time::Instant;

use cipher_cards_core::{DealStep, DealerTask, Revealed, Seat, SeatSet, SlotId, Transfer};
use cipher_cards_dealer::{DealError, Dealer, DealerInput, DealerMsg, DealerOutput, SlotState};
use curve25519_dalek::scalar::Scalar;

use crate::share_tests::{done, run_task, truth, Results};
use crate::tests::{run_hand, ROOM};
use crate::{
    CardPoints, Ciphertext, HandVerifier, Handover, HandoverContext, MentalDealer, MentalMsg,
    OpenError, ShareError, TransferMsg,
};

/// Three shuffled dealers with slots 0–5 dealt round robin (seat `i % 3`) and slot 6 face up.
fn dealt() -> Vec<MentalDealer> {
    let (mut dealers, _) = run_hand(3, 1);
    let steps = (0..6)
        .map(|i| DealStep::private(SlotId(i), Seat((i % 3) as u8)))
        .chain([DealStep::public(SlotId(6))])
        .collect();
    let (_, sent) = run_task(&mut dealers, &DealerTask::Deal(steps));
    for (from, msg) in sent {
        let own = &mut dealers[usize::from(from.index())];
        own.handle(DealerInput::Message { from, msg }).unwrap();
    }
    dealers
}

fn give(slot: u16, from: u8, to: u8) -> DealerTask {
    DealerTask::Transfer(vec![Transfer::new(SlotId(slot), Seat(from), Seat(to))])
}

fn outputs(results: &Results, seat: Seat) -> Vec<DealerOutput> {
    results.get(&seat).cloned().unwrap_or_default()
}

fn transfer_of(msg: &DealerMsg) -> TransferMsg {
    match MentalMsg::from_dealer_msg(Seat(0), msg).unwrap() {
        MentalMsg::Transfer(t) => t,
        other => panic!("not a transfer: {other:?}"),
    }
}

fn transfer_msg(handovers: Vec<Handover>) -> DealerMsg {
    MentalMsg::Transfer(TransferMsg { handovers })
        .to_dealer_msg(Seat(0), 1)
        .unwrap()
}

/// Replays `messages` into a fresh public verifier of hand 1.
fn public(dealers: &[MentalDealer], extra: &[(Seat, DealerMsg)]) -> HandVerifier {
    let mut v = HandVerifier::new(ROOM, dealers[0].verifier().unwrap().setup().clone());
    for d in dealers {
        v.receive(
            d.seat(),
            &MentalMsg::KeyShare(d.key_share().unwrap().clone())
                .to_dealer_msg(d.seat(), 1)
                .unwrap(),
        )
        .unwrap();
    }
    for (seat, shuffle) in dealers[0].verifier().unwrap().shuffles() {
        let msg = MentalMsg::Shuffle(shuffle.clone())
            .to_dealer_msg(*seat, 1)
            .unwrap();
        v.receive(*seat, &msg).unwrap();
    }
    for (seat, msg) in extra {
        v.receive(*seat, msg).unwrap();
    }
    v
}

#[test]
fn a_handed_over_card_reaches_only_the_receiver() {
    let mut dealers = dealt();
    let cards = truth(&dealers);
    let card = cards[0];
    let (results, sent) = run_task(&mut dealers, &give(0, 0, 1));
    // One message, from the holder; no decryption share of slot 0 from seat 0.
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, Seat(0));
    assert_eq!(transfer_of(&sent[0].1).handovers.len(), 1);
    assert_eq!(
        outputs(&results, Seat(0)),
        [
            DealerOutput::Released {
                seat: Seat(0),
                slot: SlotId(0)
            },
            DealerOutput::Done(Revealed::new())
        ]
    );
    assert_eq!(
        outputs(&results, Seat(1)),
        [
            DealerOutput::Private {
                seat: Seat(1),
                slot: SlotId(0),
                card
            },
            DealerOutput::Done(Revealed::new())
        ]
    );
    assert_eq!(
        outputs(&results, Seat(2)),
        [DealerOutput::Done(Revealed::new())]
    );
    for d in &dealers {
        let v = d.verifier().unwrap();
        assert!(v.open(SlotId(0)).is_err(), "nobody can open it");
        assert!(!v.sharers(SlotId(0)).contains(Seat(0)));
        assert_eq!(v.holder(SlotId(0)), Some(Seat(1)));
        assert_eq!(
            d.dealt().unwrap().get(SlotId(0)),
            Some(SlotState::Private(Seat(1)))
        );
    }
    // Seat 2 holds seat 2's and the joint deck's public data only: the held ciphertext is
    // under seat 1's key, so seat 2's own key does not open it.
    let v = dealers[2].verifier().unwrap();
    let (_, handover) = v.handovers(SlotId(0)).last().unwrap();
    let wrong =
        handover.ciphertext.c2() - dealers[2].secret().unwrap().scalar() * handover.ciphertext.c1();
    assert_ne!(CardPoints::new().card(&wrong), Some(card));
    // A spectator replaying the log agrees and checks the report.
    let mut log = sent.clone();
    let deal_shares: Vec<(Seat, DealerMsg)> = dealers
        .iter()
        .map(|d| {
            let shares: Vec<_> = (0..7)
                .filter_map(|s| d.verifier().unwrap().share(SlotId(s), d.seat()).cloned())
                .collect();
            let msg = MentalMsg::Shares(crate::SharesMsg { shares })
                .to_dealer_msg(d.seat(), 1)
                .unwrap();
            (d.seat(), msg)
        })
        .collect();
    log.splice(0..0, deal_shares);
    let spectator = public(&dealers, &log);
    assert_eq!(spectator.holder(SlotId(0)), Some(Seat(1)));
    assert!(spectator
        .check_report(&give(0, 0, 1), &Revealed::new())
        .is_ok());
    assert!(spectator.open(SlotId(0)).is_err());
}

#[test]
fn a_card_is_handed_on_and_opened_by_its_last_holder() {
    let mut dealers = dealt();
    let cards = truth(&dealers);
    let card = cards[3];
    run_task(&mut dealers, &give(3, 0, 1));
    let (results, _) = run_task(&mut dealers, &give(3, 1, 2));
    assert!(matches!(
        outputs(&results, Seat(2)).as_slice(),
        [DealerOutput::Private { seat: Seat(2), slot: SlotId(3), card: c }, DealerOutput::Done(_)] if *c == card
    ));
    assert!(outputs(&results, Seat(0)) == [DealerOutput::Done(Revealed::new())]);
    // Back to the first holder, then opened by it.
    let (results, _) = run_task(&mut dealers, &give(3, 2, 0));
    assert!(matches!(
        outputs(&results, Seat(0)).first(),
        Some(DealerOutput::Private { seat: Seat(0), card: c, .. }) if *c == card
    ));
    let (results, sent) = run_task(&mut dealers, &DealerTask::Reveal(vec![SlotId(3)]));
    assert_eq!(sent.len(), 1, "only the holder publishes");
    assert_eq!(sent[0].0, Seat(0));
    assert!(matches!(
        MentalMsg::from_dealer_msg(Seat(0), &sent[0].1).unwrap(),
        MentalMsg::HeldShares(_)
    ));
    for seat in [Seat(0), Seat(1), Seat(2)] {
        assert_eq!(
            done(&results, seat),
            [[(SlotId(3), card)].into_iter().collect()]
        );
    }
    assert!(matches!(
        dealers[1].handle(DealerInput::Task(give(3, 0, 1))),
        Err(DealError::BadTransfer { .. })
    ));
}

#[test]
fn several_seats_hand_over_in_one_task() {
    let mut dealers = dealt();
    let cards = truth(&dealers);
    let task = DealerTask::Transfer(vec![
        Transfer::new(SlotId(0), Seat(0), Seat(1)),
        Transfer::new(SlotId(4), Seat(1), Seat(0)),
        Transfer::new(SlotId(3), Seat(0), Seat(2)),
    ]);
    let (results, sent) = run_task(&mut dealers, &task);
    assert_eq!(sent.len(), 2, "one message per giving seat");
    let private = |seat: Seat| -> Vec<(SlotId, cipher_cards_core::Card)> {
        outputs(&results, seat)
            .into_iter()
            .filter_map(|o| match o {
                DealerOutput::Private { slot, card, .. } => Some((slot, card)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(private(Seat(0)), [(SlotId(4), cards[4])]);
    assert_eq!(private(Seat(1)), [(SlotId(0), cards[0])]);
    assert_eq!(private(Seat(2)), [(SlotId(3), cards[3])]);
    for seat in [Seat(0), Seat(1), Seat(2)] {
        assert_eq!(done(&results, seat), [Revealed::new()]);
    }
}

#[test]
fn hand_over_proofs_are_bound_and_reject_tampering() {
    let dealers = dealt();
    let v = dealers[0].verifier().unwrap();
    let held = v.held(Seat(0), SlotId(0)).unwrap();
    let ctx = v
        .handover_context(Seat(0), Seat(1), SlotId(0), &held)
        .unwrap();
    let secret = dealers[0].secret().unwrap();
    let h = secret.hand_over(&ctx, &[5; 32]);
    assert_eq!(h.verify(&ctx), Ok(()));
    assert_eq!(secret.hand_over(&ctx, &[5; 32]), h, "deterministic");
    assert_ne!(
        secret.hand_over(&ctx, &[6; 32]).ciphertext,
        h.ciphertext,
        "hedged"
    );
    // The receiver decrypts the card.
    let card = truth(&dealers)[0];
    let point = h.ciphertext.c2() - dealers[1].secret().unwrap().scalar() * h.ciphertext.c1();
    assert_eq!(CardPoints::new().card(&point), Some(card));

    let keys = v.joint_key().unwrap().keys();
    let other_held = v.held(Seat(0), SlotId(3)).unwrap();
    let changes: Vec<(&str, HandoverContext<'_>)> = vec![
        (
            "room",
            HandoverContext {
                room: [0x22; 32],
                ..ctx
            },
        ),
        ("hand", HandoverContext { hand: 2, ..ctx }),
        (
            "from",
            HandoverContext {
                from: Seat(2),
                ..ctx
            },
        ),
        (
            "deck",
            HandoverContext {
                deck: [0; 32],
                ..ctx
            },
        ),
        (
            "from key",
            HandoverContext {
                from_key: &keys[&Seat(2)],
                ..ctx
            },
        ),
        (
            "to key",
            HandoverContext {
                to_key: &keys[&Seat(2)],
                ..ctx
            },
        ),
        (
            "held",
            HandoverContext {
                held: &other_held,
                ..ctx
            },
        ),
    ];
    for (what, changed) in changes {
        assert_eq!(h.verify(&changed), Err(ShareError::BadProof), "{what}");
    }
    assert_eq!(
        h.verify(&HandoverContext { to: Seat(2), ..ctx }),
        Err(ShareError::WrongSlot)
    );
    assert_eq!(
        h.verify(&HandoverContext {
            slot: SlotId(3),
            ..ctx
        }),
        Err(ShareError::WrongSlot)
    );

    // Another card re-encrypted to the receiver, a re-randomized ciphertext, the wrong key.
    let wrong_card = Handover {
        ciphertext: Ciphertext::encrypt(
            &CardPoints::new().point(truth(&dealers)[1]),
            keys[&Seat(1)].point(),
            &Scalar::from(9u8),
        ),
        ..h.clone()
    };
    assert_eq!(wrong_card.verify(&ctx), Err(ShareError::BadProof));
    let shifted = Handover {
        ciphertext: Ciphertext::from_points(
            h.ciphertext.c1() + curve25519_dalek::constants::RISTRETTO_BASEPOINT_POINT,
            h.ciphertext.c2() + keys[&Seat(1)].point(),
        ),
        ..h.clone()
    };
    assert_eq!(shifted.verify(&ctx), Err(ShareError::BadProof));
    let by_other = dealers[2].secret().unwrap().hand_over(&ctx, &[5; 32]);
    assert_eq!(by_other.verify(&ctx), Err(ShareError::BadProof));
    let mut bad = h.clone();
    bad.proof.key_response = [0xff; 32];
    assert_eq!(bad.verify(&ctx), Err(ShareError::NonCanonicalScalar));
    let mut bad = h.clone();
    bad.proof.nonce_response[0] ^= 1;
    assert_eq!(bad.verify(&ctx), Err(ShareError::BadProof));
    let mut bad = h;
    bad.proof.challenge[0] ^= 1;
    assert_eq!(bad.verify(&ctx), Err(ShareError::BadProof));
}

#[test]
fn bad_hand_overs_are_rejected_and_change_nothing() {
    let mut dealers = dealt();
    let v = dealers[0].verifier().unwrap().clone();
    let held = v.held(Seat(0), SlotId(0)).unwrap();
    let ctx = v
        .handover_context(Seat(0), Seat(1), SlotId(0), &held)
        .unwrap();
    let honest = dealers[0].secret().unwrap().hand_over(&ctx, &[5; 32]);
    let reject = |d: &mut MentalDealer, from: Seat, msg: DealerMsg| {
        let before = format!("{:?}", d.verifier().unwrap().handovers(SlotId(0)));
        let err = d.handle(DealerInput::Message { from, msg }).unwrap_err();
        assert!(
            matches!(err, DealError::InvalidMessage { seat, .. } if seat == from),
            "{err}"
        );
        assert_eq!(
            format!("{:?}", d.verifier().unwrap().handovers(SlotId(0))),
            before
        );
        err.to_string()
    };
    // Seat 2 does not hold slot 0: it lacks seat 0's share, so it cannot hand it over.
    let msg = transfer_msg(vec![honest.clone()]);
    assert!(reject(&mut dealers[1], Seat(2), msg.clone()).contains("does not hold"));
    // A public slot, a slot outside the deck, a hand-over to itself, an empty message,
    // the same slot twice.
    let to_self = Handover {
        to: Seat(0),
        ..honest.clone()
    };
    assert!(reject(&mut dealers[1], Seat(0), transfer_msg(vec![to_self])).contains("cannot go to"));
    assert!(reject(&mut dealers[1], Seat(0), transfer_msg(vec![])).contains("no hand-overs"));
    let twice = transfer_msg(vec![honest.clone(), honest.clone()]);
    assert!(reject(&mut dealers[1], Seat(0), twice).contains("appears twice"));
    let outside = Handover {
        slot: SlotId(60),
        ..honest.clone()
    };
    assert!(
        reject(&mut dealers[1], Seat(0), transfer_msg(vec![outside])).contains("not in the deck")
    );
    let public_slot = Handover {
        slot: SlotId(6),
        ..honest.clone()
    };
    assert!(
        reject(&mut dealers[1], Seat(0), transfer_msg(vec![public_slot])).contains("does not hold")
    );
    let mut forged = honest.clone();
    forged.proof.nonce_response[1] ^= 1;
    assert!(reject(&mut dealers[1], Seat(0), transfer_msg(vec![forged])).contains("hand-over"));
    // The honest one is accepted once; a resend is harmless.
    dealers[1]
        .handle(DealerInput::Message {
            from: Seat(0),
            msg: msg.clone(),
        })
        .unwrap();
    assert_eq!(
        dealers[1].verifier().unwrap().holder(SlotId(0)),
        Some(Seat(1))
    );
    assert!(dealers[1]
        .handle(DealerInput::Message {
            from: Seat(0),
            msg: msg.clone()
        })
        .unwrap()
        .is_empty());
    // Seat 0 no longer holds it.
    let again = v
        .handover_context(Seat(0), Seat(2), SlotId(0), &held)
        .unwrap();
    let stale = dealers[0].secret().unwrap().hand_over(&again, &[5; 32]);
    assert!(reject(&mut dealers[1], Seat(0), transfer_msg(vec![stale])).contains("does not hold"));
}

#[test]
fn waiting_on_and_reports_follow_the_hand_over() {
    let mut dealers = dealt();
    let task = give(1, 1, 2);
    let v = dealers[0].verifier().unwrap();
    assert_eq!(v.waiting_on(Some(&task)), SeatSet::from_iter([Seat(1)]));
    assert!(matches!(
        v.reveal(&task),
        Err(OpenError::MissingTransfer {
            slot: SlotId(1),
            from: Seat(1),
            to: Seat(2)
        })
    ));
    let out = dealers[1].handle(DealerInput::Task(task.clone())).unwrap();
    let [DealerOutput::Send(msg), DealerOutput::Released { .. }, DealerOutput::Done(_)] =
        out.as_slice()
    else {
        panic!("expected the hand-over, got {out:?}");
    };
    // Not counted until it comes back from the log.
    assert!(dealers[1].check_done(1, &task, &Revealed::new()).is_err());
    dealers[1]
        .handle(DealerInput::Message {
            from: Seat(1),
            msg: msg.clone(),
        })
        .unwrap();
    assert_eq!(dealers[1].check_done(1, &task, &Revealed::new()), Ok(()));
    assert!(
        dealers[0].check_done(1, &task, &Revealed::new()).is_err(),
        "not received"
    );
    let mut queue = VecDeque::from([(Seat(1), msg.clone())]);
    while let Some((from, msg)) = queue.pop_front() {
        for d in dealers.iter_mut().filter(|d| d.seat() != from) {
            d.handle(DealerInput::Task(task.clone())).unwrap();
            d.handle(DealerInput::Message {
                from,
                msg: msg.clone(),
            })
            .unwrap();
        }
    }
    for d in &dealers {
        assert_eq!(d.check_done(1, &task, &Revealed::new()), Ok(()));
        assert!(d
            .check_done(
                1,
                &task,
                &truth(&dealers)[1..2]
                    .iter()
                    .map(|&c| (SlotId(1), c))
                    .collect()
            )
            .is_err());
        assert!(d.verifier().unwrap().waiting_on(Some(&task)).is_empty());
    }
    // Opening it waits on the new holder only.
    let open = DealerTask::Reveal(vec![SlotId(1)]);
    assert_eq!(
        dealers[0].verifier().unwrap().waiting_on(Some(&open)),
        SeatSet::from_iter([Seat(2)])
    );
}

/// Cost of one hand-over (release build: `cargo test --release -p cipher-cards-dealer-mental
/// hand_over_cost -- --ignored --nocapture`).
#[test]
#[ignore = "timing"]
fn hand_over_cost() {
    let dealers = dealt();
    let v = dealers[0].verifier().unwrap();
    let held = v.held(Seat(0), SlotId(0)).unwrap();
    let ctx = v
        .handover_context(Seat(0), Seat(1), SlotId(0), &held)
        .unwrap();
    let secret = dealers[0].secret().unwrap();
    let n = 200u32;
    let start = Instant::now();
    let mut h = None;
    for i in 0..n {
        h = Some(secret.hand_over(&ctx, &[i as u8; 32]));
    }
    let make = start.elapsed() / n;
    let Some(h) = h else { return };
    let start = Instant::now();
    for _ in 0..n {
        h.verify(&ctx).unwrap();
    }
    let verify = start.elapsed() / n;
    let start = Instant::now();
    for _ in 0..n {
        let _ = v.held(Seat(0), SlotId(0)).unwrap();
    }
    let residual = start.elapsed() / n;
    let bytes = transfer_msg(vec![h]).body.len();
    println!("hand-over: make {make:?}, verify {verify:?}, held ciphertext {residual:?}, message {bytes} bytes");
}
