//! The hash-chained [`ActionLog`] and hand-end [`Checkpoint`]s.
//!
//! Every room input is appended as a [`LogEntry`] `{ seq, prev_hash, payload }`. Entry
//! `seq` numbers start at 0 and have no gaps; `prev_hash` is the hash of the previous entry
//! ([`Digest::ZERO`] for the first), so the [`head`](ActionLog::head) hash commits to the
//! whole history and two peers with the same head hold the same log. Payloads are opaque
//! bytes here: `protocol` defines what they hold and signs them (signing is not done in core).
//!
//! # Checkpoints
//!
//! A [`Checkpoint`] `{ seq, state_hash }` records that the room, after applying entries
//! `0..=seq`, had [`Room::state_hash`](crate::Room::state_hash) `state_hash`. The session
//! records one after every input that ends a hand (hand over, hand aborted, game ended).
//! Peers sign and compare checkpoints in `protocol` (later); matching checkpoints mean the
//! peers agree on everything up to that point, including coins.
//!
//! A checkpoint is the restore point for the next hand (FR-21, FR-24): if that hand is
//! aborted, the room goes back to its state at the checkpoint (in games with coins, the
//! balances go back to the room's hand-start snapshot), and a rejoining peer that replays the log must reach the same state hash at
//! every checkpoint.
//!
//! # Trimming
//!
//! A log may drop the entries up to a checkpoint ([`ActionLog::trim`]) or start after one
//! ([`ActionLog::starting_at`]). It then holds entries `base..len` and remembers the hash of
//! entry `base - 1` as its base head, so new entries still chain onto the whole history and
//! [`head`](ActionLog::head) still commits to it. Sequence numbers never restart: `len` is
//! always the next `seq`. Rebuilding the room from a trimmed log needs the room's state at
//! the base, which `protocol` carries in a signed snapshot.

use serde::{Deserialize, Serialize, Serializer};
use thiserror::Error;

use crate::hash::{Digest, LOG_ENTRY_CONTEXT};

/// One appended input: its position, the hash of the previous entry and opaque payload bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LogEntry {
    /// Position in the log, starting at 0.
    pub seq: u64,
    /// Hash of entry `seq - 1`, or [`Digest::ZERO`] for entry 0.
    pub prev_hash: Digest,
    /// Encoded input (defined by `protocol`).
    pub payload: Vec<u8>,
}

impl LogEntry {
    /// Hash of this entry: BLAKE3 (key-derivation mode, own context) over the little-endian
    /// `seq`, `prev_hash`, the little-endian payload length and the payload.
    pub fn hash(&self) -> Digest {
        let len = self.payload.len() as u64;
        Digest::derive(
            LOG_ENTRY_CONTEXT,
            &[
                &self.seq.to_le_bytes(),
                self.prev_hash.as_bytes(),
                &len.to_le_bytes(),
                &self.payload,
            ],
        )
    }
}

/// A restore point recorded at hand end: the room state hash after entries `0..=seq`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Checkpoint {
    /// Last log entry the checkpoint covers.
    pub seq: u64,
    /// [`Room::state_hash`](crate::Room::state_hash) after applying that entry.
    pub state_hash: Digest,
}

/// Why an entry or a log was rejected. A rejected entry leaves the log unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum LogError {
    /// Entries are missing before this one.
    #[error("log gap: expected entry {expected}, got {got}")]
    Gap {
        /// Next sequence number the log accepts.
        expected: u64,
        /// Sequence number of the rejected entry.
        got: u64,
    },
    /// The entry conflicts with the history: its `prev_hash` is not the hash of the entry
    /// before it, or a different entry already holds its `seq`.
    #[error("log fork at entry {seq}")]
    Fork {
        /// Sequence number of the conflicting entry.
        seq: u64,
    },
    /// The same entry is already in the log (harmless resend).
    #[error("entry {seq} is already in the log")]
    Duplicate {
        /// Sequence number of the repeated entry.
        seq: u64,
    },
    /// A checkpoint needs at least one entry.
    #[error("cannot checkpoint an empty log")]
    EmptyLog,
    /// Checkpoints must cover strictly more entries than the previous one.
    #[error("checkpoint at entry {seq} is not after the previous one at {last}")]
    CheckpointNotAfter {
        /// Sequence number of the rejected checkpoint.
        seq: u64,
        /// Sequence number of the previous checkpoint.
        last: u64,
    },
    /// A checkpoint points past the end of the log.
    #[error("checkpoint at entry {seq} is past the end of a {len}-entry log")]
    CheckpointOutOfRange {
        /// Sequence number of the checkpoint.
        seq: u64,
        /// Number of entries in the log.
        len: u64,
    },
    /// The entry is before the first one the log still holds.
    #[error("entry {seq} was trimmed (the log starts at {base})")]
    Trimmed {
        /// Sequence number of the entry.
        seq: u64,
        /// First entry the log holds.
        base: u64,
    },
    /// Only the entries up to a recorded checkpoint can be trimmed.
    #[error("entry {seq} is no checkpoint of this log")]
    NotACheckpoint {
        /// Sequence number asked for.
        seq: u64,
    },
}

/// The room's append-only, hash-chained input log plus its hand-end checkpoints.
///
/// The chain is checked on every append and on deserialization, so an `ActionLog` value is
/// always a valid chain (from its base on, for a trimmed log).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "LogParts")]
pub struct ActionLog {
    /// Sequence number of the first held entry.
    base: u64,
    /// Hash of entry `base - 1` ([`Digest::ZERO`] when `base` is 0).
    base_head: Digest,
    entries: Vec<LogEntry>,
    checkpoints: Vec<Checkpoint>,
    head: Digest,
}

#[derive(Serialize, Deserialize)]
struct LogParts<E = Vec<LogEntry>, C = Vec<Checkpoint>> {
    base: u64,
    base_head: Digest,
    entries: E,
    checkpoints: C,
}

impl Serialize for ActionLog {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        LogParts {
            base: self.base,
            base_head: self.base_head,
            entries: &self.entries,
            checkpoints: &self.checkpoints,
        }
        .serialize(serializer)
    }
}

impl TryFrom<LogParts> for ActionLog {
    type Error = LogError;

    fn try_from(parts: LogParts) -> Result<Self, LogError> {
        if parts.base == 0 && parts.base_head != Digest::ZERO {
            return Err(LogError::Fork { seq: 0 });
        }
        let mut log = ActionLog::starting_at(parts.base, parts.base_head);
        log.entries.reserve(parts.entries.len());
        for entry in parts.entries {
            log.push(entry)?;
        }
        for checkpoint in parts.checkpoints {
            log.add_checkpoint(checkpoint)?;
        }
        Ok(log)
    }
}

/// Verifies a full chain (e.g. a log received on rejoin) and returns its head hash.
pub fn verify_chain(entries: &[LogEntry]) -> Result<Digest, LogError> {
    let mut log = ActionLog::new();
    for entry in entries {
        log.push(entry.clone())?;
    }
    Ok(log.head)
}

impl ActionLog {
    /// An empty log; its head is [`Digest::ZERO`].
    pub fn new() -> Self {
        ActionLog::default()
    }

    /// An empty log whose entries `0..base` are already gone: the next entry is `base` and
    /// must chain onto `base_head`, the hash of entry `base - 1` (its checkpoint's head).
    /// `base_head` is ignored when `base` is 0.
    pub fn starting_at(base: u64, base_head: Digest) -> Self {
        let base_head = if base == 0 { Digest::ZERO } else { base_head };
        ActionLog {
            base,
            base_head,
            entries: Vec::new(),
            checkpoints: Vec::new(),
            head: base_head,
        }
    }

    /// Builds a log from `entries`, verifying the whole chain.
    pub fn from_entries(entries: Vec<LogEntry>) -> Result<Self, LogError> {
        let mut log = ActionLog::new();
        log.entries.reserve(entries.len());
        for entry in entries {
            log.push(entry)?;
        }
        Ok(log)
    }

    /// Appends `payload` as the next entry (the sequencer's side) and returns it.
    pub fn append(&mut self, payload: Vec<u8>) -> &LogEntry {
        let entry = LogEntry {
            seq: self.len(),
            prev_hash: self.head,
            payload,
        };
        self.head = entry.hash();
        self.entries.push(entry);
        &self.entries[self.entries.len() - 1]
    }

    /// Appends an entry built elsewhere (a peer's side). It must be the next `seq` and chain
    /// onto the current head; otherwise it is rejected as a gap, fork or duplicate.
    pub fn push(&mut self, entry: LogEntry) -> Result<(), LogError> {
        if entry.seq < self.base {
            return Err(LogError::Trimmed {
                seq: entry.seq,
                base: self.base,
            });
        }
        let expected = self.len();
        if entry.seq > expected {
            return Err(LogError::Gap {
                expected,
                got: entry.seq,
            });
        }
        if let Some(existing) = self.get(entry.seq) {
            return Err(if *existing == entry {
                LogError::Duplicate { seq: entry.seq }
            } else {
                LogError::Fork { seq: entry.seq }
            });
        }
        if entry.prev_hash != self.head {
            return Err(LogError::Fork { seq: entry.seq });
        }
        self.head = entry.hash();
        self.entries.push(entry);
        Ok(())
    }

    /// Records a checkpoint after the last entry with the room's current state hash.
    pub fn checkpoint(&mut self, state_hash: Digest) -> Result<Checkpoint, LogError> {
        let seq = self.len().checked_sub(1).ok_or(LogError::EmptyLog)?;
        let checkpoint = Checkpoint { seq, state_hash };
        self.add_checkpoint(checkpoint)?;
        Ok(checkpoint)
    }

    fn add_checkpoint(&mut self, checkpoint: Checkpoint) -> Result<(), LogError> {
        if checkpoint.seq >= self.len() {
            return Err(LogError::CheckpointOutOfRange {
                seq: checkpoint.seq,
                len: self.len(),
            });
        }
        if checkpoint.seq < self.base.saturating_sub(1) {
            return Err(LogError::Trimmed {
                seq: checkpoint.seq,
                base: self.base,
            });
        }
        if let Some(last) = self.last_checkpoint() {
            if checkpoint.seq <= last.seq {
                return Err(LogError::CheckpointNotAfter {
                    seq: checkpoint.seq,
                    last: last.seq,
                });
            }
        }
        self.checkpoints.push(checkpoint);
        Ok(())
    }

    /// Records a checkpoint another peer computed for entry `seq` of this log, e.g. the one
    /// a log built with [`starting_at`](Self::starting_at) starts after (`seq = base - 1`).
    pub fn record_checkpoint(&mut self, checkpoint: Checkpoint) -> Result<(), LogError> {
        self.add_checkpoint(checkpoint)
    }

    /// Drops the entries up to the recorded checkpoint at `seq`, and the checkpoints
    /// before it: the log then starts at `seq + 1`, chained onto the hash of entry `seq`.
    /// Trimming at the current base again changes nothing.
    pub fn trim(&mut self, seq: u64) -> Result<(), LogError> {
        if seq.checked_add(1) == Some(self.base) {
            return Ok(());
        }
        if seq < self.base {
            return Err(LogError::Trimmed {
                seq,
                base: self.base,
            });
        }
        if !self.checkpoints.iter().any(|c| c.seq == seq) {
            return Err(LogError::NotACheckpoint { seq });
        }
        let head = self.hash_at(seq).ok_or(LogError::NotACheckpoint { seq })?;
        let drop =
            usize::try_from(seq - self.base + 1).map_err(|_| LogError::NotACheckpoint { seq })?;
        self.entries.drain(..drop);
        self.checkpoints.retain(|c| c.seq >= seq);
        self.base = seq + 1;
        self.base_head = head;
        Ok(())
    }

    /// Hash of the last entry, or [`Digest::ZERO`] for an empty log.
    pub fn head(&self) -> Digest {
        self.head
    }

    /// Hash of entry `seq` (the head as it was right after that entry), if the log still
    /// holds it or `seq` is the last trimmed entry (`base - 1`, the base head).
    pub fn hash_at(&self, seq: u64) -> Option<Digest> {
        if self.base > 0 && seq + 1 == self.base {
            return Some(self.base_head);
        }
        self.get(seq).map(LogEntry::hash)
    }

    /// Number of entries ever appended, trimmed ones included, which is also the next `seq`.
    pub fn len(&self) -> u64 {
        self.base + self.entries.len() as u64
    }

    /// Whether no entry was ever appended.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Sequence number of the first entry the log holds: 0 unless it was trimmed or
    /// started after a checkpoint.
    pub fn base(&self) -> u64 {
        self.base
    }

    /// Hash of entry `base - 1`, which the first held entry chains onto
    /// ([`Digest::ZERO`] when the base is 0).
    pub fn base_head(&self) -> Digest {
        self.base_head
    }

    /// Entry `seq`, if the log holds it.
    pub fn get(&self, seq: u64) -> Option<&LogEntry> {
        let i = seq.checked_sub(self.base)?;
        usize::try_from(i).ok().and_then(|i| self.entries.get(i))
    }

    /// The held entries in order: entries `base..len`.
    pub fn entries(&self) -> &[LogEntry] {
        &self.entries
    }

    /// Held entries from `seq` on (empty if `seq` is past the end; from the base if `seq`
    /// was trimmed), e.g. to catch up a peer.
    pub fn entries_from(&self, seq: u64) -> &[LogEntry] {
        let start = usize::try_from(seq.saturating_sub(self.base))
            .map_or(self.entries.len(), |s| s.min(self.entries.len()));
        &self.entries[start..]
    }

    /// Recorded checkpoints, oldest first.
    pub fn checkpoints(&self) -> &[Checkpoint] {
        &self.checkpoints
    }

    /// The latest checkpoint: the current restore point.
    pub fn last_checkpoint(&self) -> Option<&Checkpoint> {
        self.checkpoints.last()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log_of(payloads: &[&[u8]]) -> ActionLog {
        let mut log = ActionLog::new();
        for p in payloads {
            log.append(p.to_vec());
        }
        log
    }

    fn state(n: u8) -> Digest {
        Digest([n; 32])
    }

    #[test]
    fn empty_log_has_zero_head() {
        let log = ActionLog::new();
        assert_eq!(log.head(), Digest::ZERO);
        assert!(log.is_empty() && log.last_checkpoint().is_none());
        assert_eq!(verify_chain(&[]), Ok(Digest::ZERO));
    }

    #[test]
    fn append_chains_entries() {
        let log = log_of(&[b"a", b"b", b"c"]);
        assert_eq!(log.len(), 3);
        let e = log.entries();
        assert_eq!((e[0].seq, e[0].prev_hash), (0, Digest::ZERO));
        assert_eq!(e[1].prev_hash, e[0].hash());
        assert_eq!(e[2].prev_hash, e[1].hash());
        assert_eq!(log.head(), e[2].hash());
        assert_eq!(log.hash_at(1), Some(e[1].hash()));
        assert_eq!(log.hash_at(3), None);
        assert_eq!(verify_chain(e), Ok(log.head()));
    }

    #[test]
    fn entry_hash_is_pinned() {
        // Pins the hash format across platforms and releases; change only on purpose.
        let entry = LogEntry {
            seq: 1,
            prev_hash: Digest([0xaa; 32]),
            payload: b"hello".to_vec(),
        };
        assert_eq!(
            entry.hash().to_string(),
            "89ebd2fd31d829628e6e5d8f2832f94f2702b24058edf527ec87d8f28fe57a7f"
        );
    }

    #[test]
    fn hash_covers_every_field() {
        let base = LogEntry {
            seq: 3,
            prev_hash: state(1),
            payload: vec![1, 2, 3],
        };
        let variants = [
            LogEntry {
                seq: 4,
                ..base.clone()
            },
            LogEntry {
                prev_hash: state(2),
                ..base.clone()
            },
            LogEntry {
                payload: vec![1, 2, 4],
                ..base.clone()
            },
            LogEntry {
                payload: vec![1, 2, 3, 0],
                ..base.clone()
            },
        ];
        for v in variants {
            assert_ne!(v.hash(), base.hash());
        }
    }

    #[test]
    fn peer_accepts_the_sequencers_entries() {
        let host = log_of(&[b"a", b"b"]);
        let mut peer = ActionLog::new();
        for e in host.entries() {
            peer.push(e.clone()).unwrap();
        }
        assert_eq!(peer, host);
        assert_eq!(peer.entries_from(1), &host.entries()[1..]);
        assert!(peer.entries_from(9).is_empty());
    }

    #[test]
    fn push_rejects_gaps_forks_and_duplicates() {
        let host = log_of(&[b"a", b"b", b"c"]);
        let e = host.entries();
        let mut peer = ActionLog::new();
        assert_eq!(
            peer.push(e[1].clone()),
            Err(LogError::Gap {
                expected: 0,
                got: 1
            })
        );
        peer.push(e[0].clone()).unwrap();
        assert_eq!(peer.push(e[0].clone()), Err(LogError::Duplicate { seq: 0 }));
        let rewritten = LogEntry {
            payload: b"x".to_vec(),
            ..e[0].clone()
        };
        assert_eq!(peer.push(rewritten), Err(LogError::Fork { seq: 0 }));
        // Right seq, but built on a different history.
        let other = log_of(&[b"z", b"b"]);
        assert_eq!(
            peer.push(other.entries()[1].clone()),
            Err(LogError::Fork { seq: 1 })
        );
        assert_eq!(peer.len(), 1);
        assert_eq!(peer.head(), e[0].hash());
    }

    #[test]
    fn verify_chain_detects_tampering() {
        let log = log_of(&[b"a", b"b", b"c"]);
        let mut entries = log.entries().to_vec();
        entries[1].payload = b"B".to_vec();
        assert_eq!(verify_chain(&entries), Err(LogError::Fork { seq: 2 }));
        // Tampering with the last entry keeps the chain valid but changes the head.
        let mut entries = log.entries().to_vec();
        entries[2].payload = b"C".to_vec();
        assert_ne!(verify_chain(&entries).unwrap(), log.head());
        let mut entries = log.entries().to_vec();
        entries.remove(1);
        assert_eq!(
            verify_chain(&entries),
            Err(LogError::Gap {
                expected: 1,
                got: 2
            })
        );
        assert_eq!(ActionLog::from_entries(log.entries().to_vec()), Ok(log));
    }

    #[test]
    fn checkpoints_cover_the_last_entry_and_advance() {
        let mut log = ActionLog::new();
        assert_eq!(log.checkpoint(state(1)), Err(LogError::EmptyLog));
        log.append(b"a".to_vec());
        log.append(b"b".to_vec());
        let cp = log.checkpoint(state(1)).unwrap();
        assert_eq!(
            cp,
            Checkpoint {
                seq: 1,
                state_hash: state(1)
            }
        );
        assert_eq!(
            log.checkpoint(state(2)),
            Err(LogError::CheckpointNotAfter { seq: 1, last: 1 })
        );
        log.append(b"c".to_vec());
        log.checkpoint(state(2)).unwrap();
        assert_eq!(log.checkpoints().len(), 2);
        assert_eq!(log.last_checkpoint().map(|c| c.seq), Some(2));
    }

    #[test]
    fn serde_round_trip_and_validation() {
        let mut log = log_of(&[b"a", b"b", b"c"]);
        log.checkpoint(state(9)).unwrap();
        let bytes = postcard::to_allocvec(&log).unwrap();
        assert_eq!(postcard::from_bytes::<ActionLog>(&bytes), Ok(log.clone()));

        let parts = |entries: Vec<LogEntry>, checkpoints: Vec<Checkpoint>| {
            postcard::to_allocvec(&LogParts {
                base: 0,
                base_head: Digest::ZERO,
                entries,
                checkpoints,
            })
            .unwrap()
        };
        let mut tampered = log.entries().to_vec();
        tampered[0].payload = b"A".to_vec();
        assert!(postcard::from_bytes::<ActionLog>(&parts(tampered, Vec::new())).is_err());
        let past_end = Checkpoint {
            seq: 3,
            state_hash: state(1),
        };
        assert!(
            postcard::from_bytes::<ActionLog>(&parts(log.entries().to_vec(), vec![past_end]))
                .is_err()
        );
        let first = Checkpoint {
            seq: 1,
            state_hash: state(1),
        };
        assert!(postcard::from_bytes::<ActionLog>(&parts(
            log.entries().to_vec(),
            vec![first, first]
        ))
        .is_err());
    }

    #[test]
    fn trimming_keeps_seqs_and_the_chain() {
        let mut log = log_of(&[b"a", b"b", b"c"]);
        let full = log.clone();
        log.checkpoint(state(1)).unwrap();
        assert_eq!(log.trim(1), Err(LogError::NotACheckpoint { seq: 1 }));
        log.append(b"d".to_vec());
        log.trim(2).unwrap();
        assert_eq!((log.base(), log.len(), log.entries().len()), (3, 4, 1));
        assert_eq!(log.base_head(), full.head());
        assert_eq!(log.hash_at(2), Some(full.head()));
        assert_eq!(log.hash_at(1), None);
        assert_eq!(log.get(3).map(|e| e.payload.as_slice()), Some(&b"d"[..]));
        assert!(log.get(2).is_none());
        assert_eq!(log.entries_from(0), log.entries());
        assert_eq!(log.last_checkpoint().map(|c| c.seq), Some(2));
        // Trimming at the base again is a no-op; before it, the entries are gone.
        log.trim(2).unwrap();
        assert_eq!(log.trim(1), Err(LogError::Trimmed { seq: 1, base: 3 }));
        assert_eq!(
            log.push(full.entries()[0].clone()),
            Err(LogError::Trimmed { seq: 0, base: 3 })
        );
        // Entries after the trim are the same as in the untrimmed log.
        let mut untrimmed = full.clone();
        untrimmed.append(b"d".to_vec());
        let next = untrimmed.append(b"e".to_vec()).clone();
        log.push(next).unwrap();
        assert_eq!(log.head(), untrimmed.head());
    }

    #[test]
    fn a_log_can_start_after_a_checkpoint() {
        let full = log_of(&[b"a", b"b", b"c"]);
        let mut late = ActionLog::starting_at(2, full.hash_at(1).unwrap());
        assert_eq!((late.len(), late.head()), (2, full.hash_at(1).unwrap()));
        late.record_checkpoint(Checkpoint {
            seq: 1,
            state_hash: state(1),
        })
        .unwrap();
        assert_eq!(
            late.record_checkpoint(Checkpoint {
                seq: 0,
                state_hash: state(1),
            }),
            Err(LogError::Trimmed { seq: 0, base: 2 })
        );
        late.push(full.entries()[2].clone()).unwrap();
        assert_eq!(late.head(), full.head());
        let bytes = postcard::to_allocvec(&late).unwrap();
        assert_eq!(postcard::from_bytes::<ActionLog>(&bytes), Ok(late.clone()));
        // A wrong base head makes the next entry a fork.
        let mut wrong = ActionLog::starting_at(2, state(7));
        assert_eq!(
            wrong.push(full.entries()[2].clone()),
            Err(LogError::Fork { seq: 2 })
        );
        assert_eq!(ActionLog::starting_at(0, state(7)), ActionLog::new());
    }

    #[test]
    fn error_display() {
        assert_eq!(
            LogError::Gap {
                expected: 2,
                got: 5
            }
            .to_string(),
            "log gap: expected entry 2, got 5"
        );
        assert_eq!(LogError::Fork { seq: 3 }.to_string(), "log fork at entry 3");
    }
}
