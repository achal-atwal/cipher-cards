//! Property tests for the hash-chained [`ActionLog`] on random logs: chain integrity,
//! tamper and reorder detection, all-or-nothing pushes and checkpoint bookkeeping.

use proptest::prelude::*;
use proptest::sample::Index;

use crate::{verify_chain, ActionLog, Checkpoint, Digest, LogEntry, LogError};

/// 128 cases keep CI fast; set `PROPTEST_CASES` for a deeper local run.
fn config() -> ProptestConfig {
    let default = ProptestConfig::default();
    let cases = match std::env::var_os("PROPTEST_CASES") {
        Some(_) => default.cases,
        None => 128,
    };
    ProptestConfig { cases, ..default }
}

/// 1–32 entries of 0–24 payload bytes.
fn payloads() -> impl Strategy<Value = Vec<Vec<u8>>> {
    prop::collection::vec(prop::collection::vec(any::<u8>(), 0..24), 1..32)
}

fn build(payloads: &[Vec<u8>]) -> ActionLog {
    let mut log = ActionLog::new();
    for p in payloads {
        log.append(p.clone());
    }
    log
}

/// One change to one entry; every variant makes the entry differ from the original.
#[derive(Clone, Debug)]
enum Tamper {
    /// XOR a payload byte with a non-zero mask (appends the mask to an empty payload).
    FlipPayload(Index, u8),
    /// Append a byte to the payload.
    ExtendPayload(u8),
    /// Move the entry forward by a non-zero amount.
    SeqForward(u64),
    /// XOR a `prev_hash` byte with a non-zero mask.
    FlipPrevHash(Index, u8),
}

fn tamper() -> impl Strategy<Value = Tamper> {
    prop_oneof![
        (any::<Index>(), 1..=u8::MAX).prop_map(|(i, m)| Tamper::FlipPayload(i, m)),
        any::<u8>().prop_map(Tamper::ExtendPayload),
        (1..1_000u64).prop_map(Tamper::SeqForward),
        (any::<Index>(), 1..=u8::MAX).prop_map(|(i, m)| Tamper::FlipPrevHash(i, m)),
    ]
}

fn apply(entry: &mut LogEntry, tamper: &Tamper) {
    match *tamper {
        Tamper::FlipPayload(ref i, mask) => {
            if entry.payload.is_empty() {
                entry.payload.push(mask);
            } else {
                let at = i.index(entry.payload.len());
                entry.payload[at] ^= mask;
            }
        }
        Tamper::ExtendPayload(byte) => entry.payload.push(byte),
        Tamper::SeqForward(by) => entry.seq += by,
        Tamper::FlipPrevHash(ref i, mask) => entry.prev_hash.0[i.index(32)] ^= mask,
    }
}

proptest! {
    #![proptest_config(config())]

    /// Every entry chains onto the one before it, rebuilding or decoding gives the same log
    /// and every prefix has its own head.
    #[test]
    fn random_logs_form_a_valid_chain(payloads in payloads()) {
        let log = build(&payloads);
        let entries = log.entries();
        prop_assert_eq!(log.len(), payloads.len() as u64);
        prop_assert_eq!(entries[0].prev_hash, Digest::ZERO);
        for (i, pair) in entries.windows(2).enumerate() {
            prop_assert_eq!(pair[1].prev_hash, pair[0].hash());
            prop_assert_eq!(log.hash_at(i as u64), Some(pair[0].hash()));
        }
        prop_assert_eq!(verify_chain(entries), Ok(log.head()));
        prop_assert_eq!(&ActionLog::from_entries(entries.to_vec()).unwrap(), &log);
        let bytes = postcard::to_allocvec(&log).unwrap();
        prop_assert_eq!(&postcard::from_bytes::<ActionLog>(&bytes).unwrap(), &log);

        let mut heads: Vec<Digest> = (0..log.len()).filter_map(|s| log.hash_at(s)).collect();
        heads.push(Digest::ZERO);
        heads.sort();
        heads.dedup();
        prop_assert_eq!(heads.len(), entries.len() + 1);
    }

    /// Changing any field of any entry is caught: an earlier entry breaks the chain at or
    /// right after it, the last entry changes the head.
    #[test]
    fn tampering_with_any_entry_is_detected(
        payloads in payloads(),
        at in any::<Index>(),
        tamper in tamper(),
    ) {
        let log = build(&payloads);
        let mut entries = log.entries().to_vec();
        let i = at.index(entries.len());
        apply(&mut entries[i], &tamper);
        prop_assert_ne!(&entries[i], &log.entries()[i]);
        let result = verify_chain(&entries);
        let seq = i as u64;
        let last = i + 1 == entries.len();
        match tamper {
            Tamper::FlipPayload(..) | Tamper::ExtendPayload(_) if last => {
                prop_assert!(matches!(result, Ok(head) if head != log.head()));
            }
            Tamper::FlipPayload(..) | Tamper::ExtendPayload(_) => {
                prop_assert_eq!(result, Err(LogError::Fork { seq: seq + 1 }));
            }
            Tamper::SeqForward(by) => {
                prop_assert_eq!(result, Err(LogError::Gap { expected: seq, got: seq + by }));
            }
            Tamper::FlipPrevHash(..) => prop_assert_eq!(result, Err(LogError::Fork { seq })),
        }
        prop_assert!(ActionLog::from_entries(entries).map(|l| l.head()) != Ok(log.head()));
    }

    /// Dropping, swapping or repeating entries breaks the chain; a truncated log is a valid
    /// prefix whose head shows it is behind.
    #[test]
    fn reordered_logs_are_rejected(payloads in payloads(), a in any::<Index>(), b in any::<Index>()) {
        let log = build(&payloads);
        let entries = log.entries();
        let n = entries.len();
        let (i, j) = (a.index(n), b.index(n));

        if i + 1 < n {
            let mut dropped = entries.to_vec();
            dropped.remove(i);
            prop_assert_eq!(
                verify_chain(&dropped),
                Err(LogError::Gap { expected: i as u64, got: i as u64 + 1 })
            );
        }
        if i != j {
            let mut swapped = entries.to_vec();
            swapped.swap(i, j);
            prop_assert!(verify_chain(&swapped).is_err());
        }
        let mut repeated = entries.to_vec();
        repeated.insert(i + 1, entries[i].clone());
        prop_assert_eq!(verify_chain(&repeated), Err(LogError::Duplicate { seq: i as u64 }));

        let prefix = &entries[..=i];
        prop_assert_eq!(verify_chain(prefix), Ok(entries[i].hash()));
        if i + 1 < n {
            prop_assert_ne!(verify_chain(prefix), Ok(log.head()));
        }
    }

    /// `push` accepts exactly the next entry chained onto the head; anything else is
    /// rejected and leaves the log unchanged.
    #[test]
    fn pushes_are_all_or_nothing(
        payloads in payloads(),
        seq_offset in 0..4u64,
        back in any::<Index>(),
        chained in any::<bool>(),
        payload in prop::collection::vec(any::<u8>(), 0..8),
    ) {
        let mut log = build(&payloads);
        let before = log.clone();
        let existing = back.index(payloads.len());
        prop_assert_eq!(
            log.push(log.entries()[existing].clone()),
            Err(LogError::Duplicate { seq: existing as u64 })
        );
        prop_assert_eq!(&log, &before);

        // `seq_offset == 0` with `chained` is the one valid entry; an offset of 1+ points
        // past the end, and an unchained entry forks the history.
        let seq = log.len() + seq_offset;
        let prev_hash = if chained { log.head() } else { Digest([0xa5; 32]) };
        let entry = LogEntry { seq, prev_hash, payload };
        let result = log.push(entry.clone());
        if seq_offset == 0 && chained {
            prop_assert_eq!(result, Ok(()));
            prop_assert_eq!(log.head(), entry.hash());
            prop_assert_eq!(&log.entries()[..before.entries().len()], before.entries());
        } else {
            prop_assert!(result.is_err());
            prop_assert_eq!(&log, &before);
        }
    }

    /// Checkpoints taken at random points stay ordered, survive encoding and reject any
    /// checkpoint that is not after the last one.
    #[test]
    fn checkpoints_follow_the_log(
        steps in prop::collection::vec(
            (prop::collection::vec(any::<u8>(), 0..8), any::<bool>(), any::<[u8; 32]>()),
            1..24,
        ),
    ) {
        let mut log = ActionLog::new();
        prop_assert_eq!(log.checkpoint(Digest::ZERO), Err(LogError::EmptyLog));
        let mut expected: Vec<Checkpoint> = Vec::new();
        for (payload, take, state) in steps {
            log.append(payload);
            if take {
                let cp = log.checkpoint(Digest(state)).unwrap();
                prop_assert_eq!(cp.seq + 1, log.len());
                expected.push(cp);
                let before = log.clone();
                prop_assert_eq!(
                    log.checkpoint(Digest(state)),
                    Err(LogError::CheckpointNotAfter { seq: cp.seq, last: cp.seq })
                );
                prop_assert_eq!(&log, &before);
            }
        }
        prop_assert_eq!(log.checkpoints(), &expected[..]);
        prop_assert_eq!(log.last_checkpoint(), expected.last());
        let bytes = postcard::to_allocvec(&log).unwrap();
        prop_assert_eq!(&postcard::from_bytes::<ActionLog>(&bytes).unwrap(), &log);
    }
}
