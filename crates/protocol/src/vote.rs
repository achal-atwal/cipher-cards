//! Who may sign co-signed records ([`Electorate`]) and how many must ([`Quorum`]).
//!
//! Checkpoints and motions ([`CoSigned`](crate::CoSigned)) share one rule set:
//!
//! - **Voters** (the seated, connected seats; [`Replica::electorate`](crate::Replica)) sign,
//!   and only their signatures count.
//! - **Ignored** seats (removed for the rest of the game: kicked, timed out or departed)
//!   may have signed earlier; their signatures are skipped without being verified, so they
//!   neither count nor make the record fail.
//! - Everyone else (a spectator, a pending seat, a disconnected seat, a motion's target) is
//!   refused ([`ProtocolError::NotEligible`]): the whole record fails.

use std::collections::BTreeMap;

use cipher_cards_core::{Seat, SeatSet};
use ed25519_dalek::Signature;

use crate::{ProtocolError, SeatKeys};

/// How many of the voters must sign.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Quorum {
    /// Every voter (hand-end checkpoints).
    All,
    /// More than half of the voters (motions).
    Majority,
}

impl Quorum {
    /// Signatures needed out of `seats` voters.
    pub fn needed(self, seats: usize) -> usize {
        match self {
            Quorum::All => seats,
            Quorum::Majority => seats / 2 + 1,
        }
    }
}

/// Who may sign a checkpoint or motion. Checked per signature:
///
/// - a [voter](Self::voters)'s signature must verify, and only voters' signatures count;
/// - an [ignored](Self::ignored) seat's signature is skipped without being verified, so it
///   neither counts nor makes the record fail;
/// - anyone else's is refused ([`ProtocolError::NotEligible`]) and the record fails.
///
/// A seat in both sets is a voter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Electorate {
    /// Seats that may sign; only their signatures count.
    pub voters: SeatSet,
    /// Seats whose signatures are skipped: neither counted nor refused.
    pub ignored: SeatSet,
}

impl Electorate {
    /// Voters only, nobody ignored.
    pub fn of(voters: SeatSet) -> Self {
        Electorate {
            voters,
            ignored: SeatSet::new(),
        }
    }

    /// The same electorate with `seat` (a motion's target) no longer a voter, so its
    /// signature is refused.
    pub fn without(&self, seat: Seat) -> Self {
        let mut out = self.clone();
        out.voters.remove(seat);
        out.ignored.remove(seat);
        out
    }

    /// Signatures needed for `quorum`.
    pub fn needed(&self, quorum: Quorum) -> usize {
        quorum.needed(self.voters.len())
    }
}

/// What one signature amounts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Vote {
    /// A voter's valid signature.
    Counted,
    /// An ignored seat's signature, not verified.
    Ignored,
}

/// Checks one signature over `bytes`. Eligibility is checked first, so an ineligible signer
/// is refused whatever its key; a voter's signature must verify with its key in `keys`.
pub(crate) fn verify_vote(
    bytes: &[u8],
    seat: Seat,
    sig: &Signature,
    keys: &SeatKeys,
    electorate: &Electorate,
) -> Result<Vote, ProtocolError> {
    if !electorate.voters.contains(seat) {
        return if electorate.ignored.contains(seat) {
            Ok(Vote::Ignored)
        } else {
            Err(ProtocolError::NotEligible { seat })
        };
    }
    let key = keys.get(seat).ok_or(ProtocolError::UnknownSeat(seat))?;
    key.verify_strict(bytes, sig)
        .map_err(|_| ProtocolError::BadSignature { seat })?;
    Ok(Vote::Counted)
}

/// Checks every signature in `sigs` with [`verify_vote`], then that at least
/// `quorum.needed(voters)` voters signed (never with zero voters).
pub(crate) fn tally(
    bytes: &[u8],
    sigs: &BTreeMap<Seat, Signature>,
    keys: &SeatKeys,
    electorate: &Electorate,
    quorum: Quorum,
) -> Result<(), ProtocolError> {
    let mut signed = 0;
    for (&seat, sig) in sigs {
        if verify_vote(bytes, seat, sig, keys, electorate)? == Vote::Counted {
            signed += 1;
        }
    }
    let needed = electorate.needed(quorum);
    if electorate.voters.is_empty() || signed < needed {
        return Err(ProtocolError::NoQuorum { signed, needed });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::test_key;
    use ed25519_dalek::Signer;

    fn keys() -> SeatKeys {
        let mut keys = SeatKeys::new();
        for n in 0..4 {
            keys.insert(Seat(n), test_key(n).verifying_key()).unwrap();
        }
        keys
    }

    #[test]
    fn ignored_signatures_neither_count_nor_fail_and_others_are_refused() {
        // Seats 0 and 1 vote, seat 2 was removed, seat 3 is pending or disconnected.
        let electorate = Electorate {
            voters: SeatSet::first_n(2),
            ignored: SeatSet::from_iter([Seat(2)]),
        };
        let bytes = b"motion";
        let sig = |n: u8| test_key(n).sign(bytes);
        let mut sigs = BTreeMap::from([(Seat(0), sig(0))]);
        assert_eq!(
            tally(bytes, &sigs, &keys(), &electorate, Quorum::All),
            Err(ProtocolError::NoQuorum {
                signed: 1,
                needed: 2
            })
        );
        // Even a garbage signature from an ignored seat is skipped, not verified.
        sigs.insert(Seat(2), sig(0));
        assert_eq!(
            tally(bytes, &sigs, &keys(), &electorate, Quorum::All),
            Err(ProtocolError::NoQuorum {
                signed: 1,
                needed: 2
            })
        );
        sigs.insert(Seat(1), sig(1));
        assert_eq!(
            tally(bytes, &sigs, &keys(), &electorate, Quorum::All),
            Ok(())
        );
        sigs.insert(Seat(3), sig(3));
        assert_eq!(
            tally(bytes, &sigs, &keys(), &electorate, Quorum::All),
            Err(ProtocolError::NotEligible { seat: Seat(3) })
        );
        assert_eq!(
            verify_vote(bytes, Seat(2), &sig(2), &keys(), &electorate),
            Ok(Vote::Ignored)
        );
        assert_eq!(
            verify_vote(bytes, Seat(0), &sig(1), &keys(), &electorate),
            Err(ProtocolError::BadSignature { seat: Seat(0) })
        );
    }

    #[test]
    fn without_makes_the_target_ineligible() {
        let electorate = Electorate {
            voters: SeatSet::first_n(3),
            ignored: SeatSet::from_iter([Seat(3)]),
        };
        assert_eq!(electorate.needed(Quorum::Majority), 2);
        let motion = electorate.without(Seat(2));
        assert_eq!(motion.voters, SeatSet::first_n(2));
        assert_eq!(motion.needed(Quorum::Majority), 2);
        assert_eq!(
            verify_vote(b"m", Seat(2), &test_key(2).sign(b"m"), &keys(), &motion),
            Err(ProtocolError::NotEligible { seat: Seat(2) })
        );
        assert_eq!(electorate.without(Seat(3)).ignored, SeatSet::new());
        assert_eq!(Electorate::of(SeatSet::first_n(2)).ignored, SeatSet::new());
        assert_eq!(Quorum::All.needed(4), 4);
        assert_eq!(Quorum::Majority.needed(4), 3);
    }
}
