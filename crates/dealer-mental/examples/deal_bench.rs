//! End-to-end mental deal for 10 seats (NFR-5): `cargo run --release -p
//! cipher-cards-dealer-mental --example deal_bench [--workers N] [rounds...]`.
//!
//! Ten [`MentalDealer`]s run key setup, the shuffle chain and Bluff's initial deal (the whole
//! deck dealt face down round-robin) through the `Dealer` trait, one dealer at a time. Each
//! dealer runs its proof rounds on `N` scoped threads (default 1: sequential). Every
//! `handle` call's wall time is measured and replayed on a model with `N` cores per peer
//! and an instant network: messages are delivered in the order they were produced (the log order), each
//! peer handles them one at a time, and a message is available once its sender has
//! produced it. Prints, per deck size and round count:
//! - **wall**: when the last peer has its cards (the modelled critical path);
//! - **per peer**: busy (`handle` wall) time of the busiest peer;
//! - **keys / shuffle**: when the joint key and the shuffled deck are known everywhere (a
//!   phase ends after the `handle` call that completes it, so `keys` includes seat 0
//!   building its shuffle in that call);
//! - **deal**: from the shuffled deck to the last private card;
//! - **log**: bytes of all dealer messages (key shares, shuffles, shares).

#![allow(clippy::print_stdout, clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cipher_cards_core::{DealStep, DealerTask, DeckSpec, Seat, SeatSet, ShuffleRounds, SlotId};
use cipher_cards_dealer::{Dealer, DealerInput, DealerMsg, DealerOutput, HandSetup};
use cipher_cards_dealer_mental::{Executor, MentalDealer, MentalMsg, DEFAULT_ROUNDS, MIN_ROUNDS};

const ROOM: [u8; 32] = [7; 32];
const SEATS: u8 = 10;

/// Runs proof rounds on this many scoped threads (the calling one included).
struct Threads(usize);

impl Executor for Threads {
    fn run(&self, jobs: usize, job: &(dyn Fn(usize) + Sync)) {
        let next = AtomicUsize::new(0);
        let work = || loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= jobs {
                break;
            }
            job(i);
        };
        std::thread::scope(|s| {
            for _ in 1..self.0.min(jobs) {
                s.spawn(work);
            }
            work();
        });
    }
}

/// One modelled run: phase end times and per-peer CPU time.
struct Run {
    keys: Duration,
    shuffle: Duration,
    deal: Duration,
    busiest: Duration,
    log: [usize; 3],
}

fn kind(from: Seat, msg: &DealerMsg) -> usize {
    match MentalMsg::from_dealer_msg(from, msg).unwrap() {
        MentalMsg::KeyShare(_) => 0,
        MentalMsg::Shuffle(_) => 1,
        _ => 2,
    }
}

fn run(spec: DeckSpec, rounds: u16, workers: usize) -> Run {
    let shuffle_rounds = ShuffleRounds::new(rounds).expect("rounds in range");
    let seats = SeatSet::first_n(SEATS);
    let setup = HandSetup {
        hand: 1,
        deck: spec,
        seats: seats.clone(),
        shuffle_rounds,
    };
    let task = DealerTask::Deal(
        (0..spec.card_count())
            .map(|i| DealStep::private(SlotId(i), Seat((i % u16::from(SEATS)) as u8)))
            .collect(),
    );
    let mut dealers: Vec<MentalDealer> = (0..SEATS)
        .map(|s| {
            let mut seed = [0x5e; 32];
            seed[0] = s;
            let mut dealer = MentalDealer::new(Seat(s), ROOM, seed);
            dealer.set_executor(Arc::new(Threads(workers)));
            dealer
        })
        .collect();
    // Per peer: modelled clock and CPU time.
    let mut clock = vec![Duration::ZERO; usize::from(SEATS)];
    let mut cpu = vec![Duration::ZERO; usize::from(SEATS)];
    let mut queue: VecDeque<(Seat, DealerMsg, Duration)> = VecDeque::new();
    let mut log = [0usize; 3];
    let (mut keys, mut shuffle, mut deal) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    let mut cards = BTreeMap::new();

    let mut step = |d: &mut MentalDealer,
                    input: DealerInput,
                    available: Duration,
                    clock: &mut [Duration],
                    queue: &mut VecDeque<(Seat, DealerMsg, Duration)>,
                    cards: &mut BTreeMap<Seat, usize>,
                    deal: &mut Duration| {
        let i = usize::from(d.seat().index());
        let start = Instant::now();
        let out = d.handle(input).unwrap();
        let spent = start.elapsed();
        cpu[i] += spent;
        clock[i] = clock[i].max(available) + spent;
        for o in out {
            match o {
                DealerOutput::Send(msg) => queue.push_back((d.seat(), msg, clock[i])),
                DealerOutput::Private { seat, .. } => {
                    *cards.entry(seat).or_default() += 1;
                    *deal = (*deal).max(clock[i]);
                }
                DealerOutput::Done(_) | DealerOutput::Released { .. } => {}
            }
        }
    };

    for d in &mut dealers {
        step(
            d,
            DealerInput::Shuffle(setup.clone()),
            Duration::ZERO,
            &mut clock,
            &mut queue,
            &mut cards,
            &mut deal,
        );
        step(
            d,
            DealerInput::Task(task.clone()),
            Duration::ZERO,
            &mut clock,
            &mut queue,
            &mut cards,
            &mut deal,
        );
    }
    while let Some((from, msg, available)) = queue.pop_front() {
        let k = kind(from, &msg);
        log[k] += msg.body.len();
        for d in dealers.iter_mut().filter(|d| d.seat() != from) {
            let input = DealerInput::Message {
                from,
                msg: msg.clone(),
            };
            step(
                d, input, available, &mut clock, &mut queue, &mut cards, &mut deal,
            );
            let at = clock[usize::from(d.seat().index())];
            let verifier = d.verifier().unwrap();
            if verifier.joint_key().is_some() && k == 0 {
                keys = keys.max(at);
            }
            if verifier.is_shuffled() && k == 1 {
                shuffle = shuffle.max(at);
            }
        }
    }
    let per_seat = usize::from(spec.card_count() / u16::from(SEATS));
    assert!(
        cards.values().all(|&n| n >= per_seat),
        "every seat got its cards"
    );
    assert_eq!(
        cards.values().sum::<usize>(),
        usize::from(spec.card_count())
    );
    Run {
        keys,
        shuffle,
        deal,
        busiest: cpu.into_iter().max().unwrap(),
        log,
    }
}

fn main() {
    let mut workers = 1;
    let mut rounds: Vec<u16> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--workers" {
            workers = args
                .next()
                .and_then(|n| n.parse().ok())
                .expect("worker count");
            assert!(workers >= 1, "at least one worker");
        } else {
            rounds.push(arg.parse().expect("round count"));
        }
    }
    let rounds = if rounds.is_empty() {
        vec![MIN_ROUNDS, DEFAULT_ROUNDS]
    } else {
        rounds
    };
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    println!("{workers} worker thread(s) per peer");
    println!(
        "| cards | rounds | wall ms | per peer ms | keys ms | shuffle ms | deal ms | log KB (keys / shuffles / shares) |"
    );
    println!("|---|---|---|---|---|---|---|---|");
    for spec in [DeckSpec::SINGLE, DeckSpec::DOUBLE] {
        for &k in &rounds {
            let r = run(spec, k, workers);
            println!(
                "| {} | {k} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} | {:.1} / {:.0} / {:.1} |",
                spec.card_count(),
                ms(r.deal),
                ms(r.busiest),
                ms(r.keys),
                ms(r.shuffle),
                ms(r.deal - r.shuffle),
                r.log[0] as f64 / 1000.0,
                r.log[1] as f64 / 1000.0,
                r.log[2] as f64 / 1000.0,
            );
        }
    }
}
