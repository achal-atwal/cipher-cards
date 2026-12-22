//! Pick tests: every seat agrees on one public candidate, shares are proved and bound to
//! their pick, spectators check the result from the log, and reports wait for the log.

use cipher_cards_core::{DealerTask, Revealed, Seat, SeatSet, SlotId};
use cipher_cards_dealer::{DealError, Dealer, DealerInput, DealerMsg};

use crate::share_tests::{deal_task, done, run_task, truth};
use crate::tests::{run_hand, setup, ROOM};
use crate::{HandVerifier, MentalDealer, MentalMsg, OpenError, PickMsg};

/// A dealt 3-seat hand with slots 0, 1 and 6 face up; returns the dealers and the log.
fn dealt() -> (Vec<MentalDealer>, Vec<(Seat, DealerMsg)>) {
    let (mut dealers, mut log) = run_hand(3, 1);
    for task in [
        deal_task(),
        DealerTask::Reveal(vec![SlotId(0)]),
        DealerTask::Reveal(vec![SlotId(1)]),
    ] {
        let (_, sent) = run_task(&mut dealers, &task);
        echo(&mut dealers, &sent);
        log.extend(sent);
    }
    (dealers, log)
}

/// Passes each dealer its own messages back, as the session does once they are logged.
fn echo(dealers: &mut [MentalDealer], sent: &[(Seat, DealerMsg)]) {
    for d in dealers.iter_mut() {
        let seat = d.seat();
        for (_, msg) in sent.iter().filter(|(from, _)| *from == seat) {
            let own = DealerInput::Message {
                from: seat,
                msg: msg.clone(),
            };
            assert_eq!(d.handle(own), Ok(vec![]));
        }
    }
}

fn pick(n: u32) -> DealerTask {
    DealerTask::Pick {
        pick: n,
        slots: vec![SlotId(6), SlotId(0), SlotId(1)],
    }
}

fn pick_of(msg: &DealerMsg) -> PickMsg {
    match MentalMsg::from_dealer_msg(Seat(0), msg).unwrap() {
        MentalMsg::Pick(p) => p,
        _ => panic!("not a pick share"),
    }
}

fn pick_msg(seat: Seat, msg: PickMsg) -> DealerMsg {
    MentalMsg::Pick(msg).to_dealer_msg(seat, 1).unwrap()
}

fn invalid(seat: u8, reason: &str) -> Result<(), DealError> {
    Err(DealError::InvalidMessage {
        seat: Seat(seat),
        reason: reason.into(),
    })
}

#[test]
fn every_seat_agrees_on_one_public_candidate() {
    let (mut dealers, mut log) = dealt();
    let cards = truth(&dealers);
    let task = pick(0);
    let (results, sent) = run_task(&mut dealers, &task);
    assert_eq!(sent.len(), 3, "one pick share per seat, nothing else");
    let first = done(&results, Seat(0));
    let [picked] = first.as_slice() else {
        panic!("expected one Done, got {first:?}");
    };
    assert_eq!(picked.len(), 1);
    let (slot, card) = picked.iter().next().unwrap();
    assert!(task.fits(picked), "{slot} is a candidate");
    assert_eq!(card, cards[slot.index() as usize]);
    for seat in [Seat(1), Seat(2)] {
        assert_eq!(done(&results, seat), first);
    }

    // A spectator rebuilds the same result from the log alone.
    log.extend(sent);
    let mut spectator = HandVerifier::new(ROOM, setup(1, 3));
    for (from, msg) in &log {
        spectator.receive(*from, msg).unwrap();
    }
    assert_eq!(spectator.check_report(&task, picked), Ok(()));
    assert_eq!(spectator.reveal(&task), Ok(picked.clone()));
    let mut other = Revealed::new();
    let wrong = if slot == SlotId(6) {
        SlotId(0)
    } else {
        SlotId(6)
    };
    other.insert(wrong, cards[wrong.index() as usize]);
    assert!(spectator.check_report(&task, &other).is_err());
}

#[test]
fn picks_differ_by_pick_number_and_repeat_exactly() {
    let mut seen = std::collections::BTreeSet::new();
    let mut results = Vec::new();
    for n in 0..12 {
        let (mut copy, _) = dealt();
        let (out, sent) = run_task(&mut copy, &pick(n));
        let slot = done(&out, Seat(0))[0].slots().next().unwrap();
        seen.insert(slot);
        results.push((slot, sent));
    }
    assert!(seen.len() > 1, "twelve picks never moved: {seen:?}");
    // Same seeds, same pick: byte-identical shares and result.
    let mut again = dealt().0;
    let (out, sent) = run_task(&mut again, &pick(0));
    assert_eq!(done(&out, Seat(0))[0].slots().next().unwrap(), results[0].0);
    assert_eq!(sent, results[0].1);
}

#[test]
fn bad_pick_shares_are_rejected() {
    let (mut dealers, _) = dealt();
    let (_, sent) = run_task(&mut dealers, &pick(0));
    let (_, later) = run_task(&mut dealers, &pick(1));
    let (from, msg) = sent[1].clone();
    let share = pick_of(&msg);
    let fresh = dealt().0;
    let d = &fresh[0];
    let check = |seat: Seat, m: PickMsg| d.verify(seat, &pick_msg(seat, m));

    assert_eq!(check(from, share.clone()), Ok(()));
    // Another seat's share, or a share moved to another pick or candidate list.
    assert_eq!(
        check(Seat(2), share.clone()),
        invalid(2, "pick 0: decryption share proof does not verify")
    );
    let mut renumbered = share.clone();
    renumbered.pick = 1;
    assert_eq!(
        check(from, renumbered),
        invalid(1, "pick 1: decryption share proof does not verify")
    );
    let mut reordered = share.clone();
    reordered.slots.reverse();
    assert_eq!(
        check(from, reordered),
        invalid(1, "pick 0: decryption share proof does not verify")
    );
    let mut swapped = share.clone();
    swapped.share = pick_of(&later[1].1).share;
    assert_eq!(
        check(from, swapped),
        invalid(1, "pick 0: decryption share proof does not verify")
    );
    let mut empty = share.clone();
    empty.slots.clear();
    assert_eq!(check(from, empty), invalid(1, "pick without candidates"));

    // Once a seat's share is in, a different one for the same pick conflicts.
    let mut d0 = dealt().0.remove(0);
    d0.handle(DealerInput::Message {
        from,
        msg: msg.clone(),
    })
    .unwrap();
    let mut forged = share.clone();
    forged.share = [0; 32];
    assert_eq!(
        d0.verify(from, &pick_msg(from, forged)),
        invalid(1, "conflicting share of pick 0")
    );
    assert_eq!(d0.handle(DealerInput::Message { from, msg }), Ok(vec![]));
}

#[test]
fn reports_and_waiting_follow_the_logged_pick_shares() {
    let (mut dealers, _) = dealt();
    let cards = truth(&dealers);
    let task = pick(0);
    let verifier = dealers[0].verifier().unwrap();
    assert_eq!(verifier.waiting_on(Some(&task)), SeatSet::first_n(3));
    assert_eq!(
        verifier.reveal(&task),
        Err(OpenError::MissingPickShares {
            pick: 0,
            seats: SeatSet::first_n(3),
        })
    );

    let (results, sent) = run_task(&mut dealers, &task);
    let picked = done(&results, Seat(0)).remove(0);
    for d in &dealers {
        assert_eq!(
            d.check_done(1, &task, &picked),
            Err(DealError::BadReport(
                "task not dealt yet: own decryption shares not logged".into()
            ))
        );
    }
    echo(&mut dealers, &sent);
    for d in &dealers {
        assert_eq!(d.check_done(1, &task, &picked), Ok(()));
        assert!(d.verifier().unwrap().waiting_on(Some(&task)).is_empty());
    }

    // A partial log: only seat 0's share is in.
    let mut spectator = HandVerifier::new(ROOM, setup(1, 3));
    for (from, msg) in &dealt().1 {
        spectator.receive(*from, msg).unwrap();
    }
    spectator.receive(sent[0].0, &sent[0].1).unwrap();
    assert_eq!(
        spectator.waiting_on(Some(&task)),
        [Seat(1), Seat(2)].into_iter().collect()
    );
    let mut any = Revealed::new();
    any.insert(SlotId(6), cards[6]);
    assert!(spectator.check_report(&task, &any).is_err());
}

#[test]
fn only_public_slots_can_be_picked() {
    let (mut dealers, _) = dealt();
    let task = |slots: Vec<SlotId>| DealerInput::Task(DealerTask::Pick { pick: 0, slots });
    assert_eq!(
        dealers[0].handle(task(vec![SlotId(6), SlotId(2)])),
        Err(DealError::NotPublic(SlotId(2)))
    );
    assert_eq!(
        dealers[0].handle(task(vec![SlotId(6), SlotId(6)])),
        Err(DealError::NotPublic(SlotId(6)))
    );
    assert_eq!(
        dealers[0].handle(task(vec![SlotId(30)])),
        Err(DealError::NotPublic(SlotId(30)))
    );
    assert!(dealers[0].task().is_none());
}
