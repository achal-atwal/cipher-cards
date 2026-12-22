//! Virtual coins ([`Coins`]) and per-seat balances ([`CoinBalances`]).
//!
//! Amounts are whole non-negative integers; all arithmetic is checked. Balances change only
//! by transfers between seats, so the table total is conserved.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::seat::Seat;

/// Errors from coin arithmetic and balance changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Error)]
pub enum CoinError {
    /// The result would exceed [`Coins::MAX`].
    #[error("coin amount overflow")]
    Overflow,
    /// Subtracting more than is available.
    #[error("insufficient coins: needed {needed}, available {available}")]
    Insufficient {
        /// Amount requested.
        needed: Coins,
        /// Amount held.
        available: Coins,
    },
    /// The seat has no balance.
    #[error("{0} has no coin balance")]
    UnknownSeat(Seat),
}

/// A non-negative whole number of virtual coins.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Coins(u64);

impl Coins {
    /// No coins.
    pub const ZERO: Coins = Coins(0);
    /// Largest representable amount.
    pub const MAX: Coins = Coins(u64::MAX);

    /// `amount` coins.
    pub const fn new(amount: u64) -> Self {
        Coins(amount)
    }

    /// The amount as an integer.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Whether the amount is zero.
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    /// `self + other`, or [`CoinError::Overflow`].
    pub const fn checked_add(self, other: Coins) -> Result<Coins, CoinError> {
        match self.0.checked_add(other.0) {
            Some(sum) => Ok(Coins(sum)),
            None => Err(CoinError::Overflow),
        }
    }

    /// `self - other`, or [`CoinError::Insufficient`] if `other > self`.
    pub const fn checked_sub(self, other: Coins) -> Result<Coins, CoinError> {
        match self.0.checked_sub(other.0) {
            Some(diff) => Ok(Coins(diff)),
            None => Err(CoinError::Insufficient {
                needed: other,
                available: self,
            }),
        }
    }

    /// `self * factor`, or [`CoinError::Overflow`].
    pub const fn checked_mul(self, factor: u64) -> Result<Coins, CoinError> {
        match self.0.checked_mul(factor) {
            Some(product) => Ok(Coins(product)),
            None => Err(CoinError::Overflow),
        }
    }

    /// Sum of `amounts`, or [`CoinError::Overflow`].
    pub fn checked_sum<I: IntoIterator<Item = Coins>>(amounts: I) -> Result<Coins, CoinError> {
        amounts
            .into_iter()
            .try_fold(Coins::ZERO, |acc, c| acc.checked_add(c))
    }
}

impl fmt::Display for Coins {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Coin balance of every seat in a coin-based game.
///
/// Invariant: the total over all seats fits in [`Coins`], checked on construction and
/// deserialization. Since [`transfer`](Self::transfer) conserves the total, no balance can
/// overflow afterwards.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "BTreeMap<Seat, Coins>", into = "BTreeMap<Seat, Coins>")]
pub struct CoinBalances {
    balances: BTreeMap<Seat, Coins>,
    total: Coins,
}

impl CoinBalances {
    /// Every seat in `seats` starts with `starting` coins (FR-15).
    pub fn equal<I: IntoIterator<Item = Seat>>(
        seats: I,
        starting: Coins,
    ) -> Result<Self, CoinError> {
        Self::from_balances(seats.into_iter().map(|s| (s, starting)).collect())
    }

    /// Builds balances from explicit per-seat amounts, e.g. a restored checkpoint.
    pub fn from_balances(balances: BTreeMap<Seat, Coins>) -> Result<Self, CoinError> {
        let total = Coins::checked_sum(balances.values().copied())?;
        Ok(CoinBalances { balances, total })
    }

    /// Balance of `seat`, or `None` if it has no balance.
    pub fn get(&self, seat: Seat) -> Option<Coins> {
        self.balances.get(&seat).copied()
    }

    /// Sum of all balances; unchanged by transfers.
    pub fn total(&self) -> Coins {
        self.total
    }

    /// `(seat, balance)` pairs in seat order.
    pub fn iter(&self) -> impl Iterator<Item = (Seat, Coins)> + '_ {
        self.balances.iter().map(|(s, c)| (*s, *c))
    }

    /// Number of seats with a balance.
    pub fn len(&self) -> usize {
        self.balances.len()
    }

    /// Whether no seat has a balance.
    pub fn is_empty(&self) -> bool {
        self.balances.is_empty()
    }

    /// Moves `amount` from `from` to `to`, leaving the total unchanged.
    ///
    /// Fails without changing anything if either seat is unknown or `from` holds less than
    /// `amount`. A transfer from a seat to itself succeeds as a no-op when funds suffice.
    pub fn transfer(&mut self, from: Seat, to: Seat, amount: Coins) -> Result<(), CoinError> {
        let from_balance = self.get(from).ok_or(CoinError::UnknownSeat(from))?;
        let to_balance = self.get(to).ok_or(CoinError::UnknownSeat(to))?;
        let new_from = from_balance.checked_sub(amount)?;
        if from == to {
            return Ok(());
        }
        // Cannot overflow while the total fits in `Coins`; checked anyway.
        let new_to = to_balance.checked_add(amount)?;
        self.balances.insert(from, new_from);
        self.balances.insert(to, new_to);
        Ok(())
    }
}

impl TryFrom<BTreeMap<Seat, Coins>> for CoinBalances {
    type Error = CoinError;

    fn try_from(balances: BTreeMap<Seat, Coins>) -> Result<Self, Self::Error> {
        Self::from_balances(balances)
    }
}

impl From<CoinBalances> for BTreeMap<Seat, Coins> {
    fn from(b: CoinBalances) -> Self {
        b.balances
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(starting: u64, n: u8) -> CoinBalances {
        CoinBalances::equal((0..n).map(Seat), Coins::new(starting)).unwrap()
    }

    #[test]
    fn checked_arithmetic() {
        let a = Coins::new(7);
        assert_eq!(a.checked_add(Coins::new(3)), Ok(Coins::new(10)));
        assert_eq!(a.checked_sub(Coins::new(7)), Ok(Coins::ZERO));
        assert_eq!(a.checked_mul(3), Ok(Coins::new(21)));
        assert!(Coins::ZERO.is_zero());
        assert_eq!(
            Coins::checked_sum([Coins::new(1), Coins::new(2)]),
            Ok(Coins::new(3))
        );
    }

    #[test]
    fn overflow_and_underflow_are_errors() {
        assert_eq!(
            Coins::MAX.checked_add(Coins::new(1)),
            Err(CoinError::Overflow)
        );
        assert_eq!(Coins::MAX.checked_mul(2), Err(CoinError::Overflow));
        assert_eq!(
            Coins::checked_sum([Coins::MAX, Coins::new(1)]),
            Err(CoinError::Overflow)
        );
        assert_eq!(
            Coins::new(2).checked_sub(Coins::new(5)),
            Err(CoinError::Insufficient {
                needed: Coins::new(5),
                available: Coins::new(2),
            })
        );
    }

    #[test]
    fn equal_start() {
        let b = table(1000, 4);
        assert_eq!(b.len(), 4);
        assert_eq!(b.total(), Coins::new(4000));
        assert!(b.iter().all(|(_, c)| c == Coins::new(1000)));
        assert!(CoinBalances::equal([Seat(0), Seat(1)], Coins::MAX).is_err());
    }

    #[test]
    fn transfer_conserves_total() {
        let mut b = table(100, 3);
        b.transfer(Seat(0), Seat(2), Coins::new(40)).unwrap();
        b.transfer(Seat(1), Seat(2), Coins::new(100)).unwrap();
        b.transfer(Seat(2), Seat(0), Coins::new(5)).unwrap();
        assert_eq!(b.get(Seat(0)), Some(Coins::new(65)));
        assert_eq!(b.get(Seat(1)), Some(Coins::ZERO));
        assert_eq!(b.get(Seat(2)), Some(Coins::new(235)));
        assert_eq!(b.total(), Coins::new(300));
        let recomputed = Coins::checked_sum(b.iter().map(|(_, c)| c)).unwrap();
        assert_eq!(recomputed, b.total());
    }

    #[test]
    fn failed_transfer_changes_nothing() {
        let mut b = table(10, 2);
        let before = b.clone();
        assert_eq!(
            b.transfer(Seat(0), Seat(1), Coins::new(11)),
            Err(CoinError::Insufficient {
                needed: Coins::new(11),
                available: Coins::new(10),
            })
        );
        assert_eq!(
            b.transfer(Seat(0), Seat(5), Coins::new(1)),
            Err(CoinError::UnknownSeat(Seat(5)))
        );
        assert_eq!(
            b.transfer(Seat(5), Seat(0), Coins::new(1)),
            Err(CoinError::UnknownSeat(Seat(5)))
        );
        assert_eq!(b, before);
    }

    #[test]
    fn self_transfer_is_noop() {
        let mut b = table(10, 2);
        b.transfer(Seat(1), Seat(1), Coins::new(10)).unwrap();
        assert_eq!(b, table(10, 2));
        assert!(b.transfer(Seat(1), Seat(1), Coins::new(11)).is_err());
    }

    #[test]
    fn transfer_near_max_does_not_overflow() {
        let mut b = CoinBalances::from_balances(BTreeMap::from([
            (Seat(0), Coins::new(u64::MAX - 1)),
            (Seat(1), Coins::new(1)),
        ]))
        .unwrap();
        b.transfer(Seat(1), Seat(0), Coins::new(1)).unwrap();
        assert_eq!(b.get(Seat(0)), Some(Coins::MAX));
        assert_eq!(b.total(), Coins::MAX);
    }

    #[test]
    fn display() {
        assert_eq!(Coins::new(250).to_string(), "250");
        assert_eq!(
            CoinError::Insufficient {
                needed: Coins::new(5),
                available: Coins::new(2)
            }
            .to_string(),
            "insufficient coins: needed 5, available 2"
        );
        assert_eq!(
            CoinError::UnknownSeat(Seat(4)).to_string(),
            "seat 4 has no coin balance"
        );
    }

    #[test]
    fn serde_round_trip() {
        let c = Coins::new(123_456);
        let bytes = postcard::to_allocvec(&c).unwrap();
        assert_eq!(postcard::from_bytes::<Coins>(&bytes).unwrap(), c);

        let mut b = table(500, 3);
        b.transfer(Seat(2), Seat(0), Coins::new(20)).unwrap();
        let bytes = postcard::to_allocvec(&b).unwrap();
        let back = postcard::from_bytes::<CoinBalances>(&bytes).unwrap();
        assert_eq!(back, b);
        assert_eq!(back.total(), Coins::new(1500));
    }

    #[test]
    fn deserializing_overflowing_total_fails() {
        let map = BTreeMap::from([(Seat(0), Coins::MAX), (Seat(1), Coins::new(1))]);
        let bytes = postcard::to_allocvec(&map).unwrap();
        assert!(postcard::from_bytes::<CoinBalances>(&bytes).is_err());
    }
}
