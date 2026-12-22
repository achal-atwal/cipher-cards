//! Seats ([`Seat`]) and the set of seats still in play ([`SeatSet`]).
//!
//! Turn order is ascending seat index, wrapping from the highest active seat back to the
//! lowest. Removed or empty seats are simply absent from the [`SeatSet`] and are skipped.

use std::collections::BTreeSet;
use std::fmt;
use std::ops::Bound;

use serde::{Deserialize, Serialize};

/// A seat at the table, identified by its zero-based index in the signed seat order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Seat(pub u8);

impl Seat {
    /// Zero-based seat index.
    pub const fn index(self) -> u8 {
        self.0
    }
}

impl fmt::Display for Seat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "seat {}", self.0)
    }
}

/// The seats taking part in play, kept in seat order.
///
/// Seats that are empty, timed out or kicked are not members, so turn-order helpers skip
/// them.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SeatSet(BTreeSet<Seat>);

impl SeatSet {
    /// An empty set.
    pub const fn new() -> Self {
        SeatSet(BTreeSet::new())
    }

    /// Seats `0..count`, i.e. a full table of `count` players.
    pub fn first_n(count: u8) -> Self {
        (0..count).map(Seat).collect()
    }

    /// Adds `seat`; returns `false` if it was already present.
    pub fn insert(&mut self, seat: Seat) -> bool {
        self.0.insert(seat)
    }

    /// Removes `seat`; returns `false` if it was not present.
    pub fn remove(&mut self, seat: Seat) -> bool {
        self.0.remove(&seat)
    }

    /// Whether `seat` is active.
    pub fn contains(&self, seat: Seat) -> bool {
        self.0.contains(&seat)
    }

    /// Number of active seats.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no seat is active.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Active seats in ascending order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = Seat> + '_ {
        self.0.iter().copied()
    }

    /// Lowest active seat.
    pub fn first(&self) -> Option<Seat> {
        self.0.first().copied()
    }

    /// The next active seat after `seat` in turn order, wrapping around.
    ///
    /// `seat` need not be active itself (e.g. a player who was just removed), so play passes
    /// to whoever sits after it. Returns `seat` when it is the only active seat, and `None`
    /// when the set is empty.
    pub fn next_after(&self, seat: Seat) -> Option<Seat> {
        self.0
            .range((Bound::Excluded(seat), Bound::Unbounded))
            .next()
            .or_else(|| self.0.first())
            .copied()
    }

    /// Active seats in turn order starting at `start` (inclusive if active), each once.
    pub fn turn_order_from(&self, start: Seat) -> impl Iterator<Item = Seat> + '_ {
        self.0.range(start..).chain(self.0.range(..start)).copied()
    }
}

impl FromIterator<Seat> for SeatSet {
    fn from_iter<I: IntoIterator<Item = Seat>>(iter: I) -> Self {
        SeatSet(iter.into_iter().collect())
    }
}

impl Extend<Seat> for SeatSet {
    fn extend<I: IntoIterator<Item = Seat>>(&mut self, iter: I) {
        self.0.extend(iter);
    }
}

impl<'a> IntoIterator for &'a SeatSet {
    type Item = Seat;
    type IntoIter = std::iter::Copied<std::collections::btree_set::Iter<'a, Seat>>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seats(ids: &[u8]) -> SeatSet {
        ids.iter().copied().map(Seat).collect()
    }

    #[test]
    fn next_after_wraps_around() {
        let s = SeatSet::first_n(4);
        assert_eq!(s.next_after(Seat(0)), Some(Seat(1)));
        assert_eq!(s.next_after(Seat(2)), Some(Seat(3)));
        assert_eq!(s.next_after(Seat(3)), Some(Seat(0)));
    }

    #[test]
    fn next_after_skips_removed_seats() {
        let mut s = SeatSet::first_n(5);
        assert!(s.remove(Seat(1)));
        assert!(s.remove(Seat(4)));
        assert_eq!(s.next_after(Seat(0)), Some(Seat(2)));
        assert_eq!(s.next_after(Seat(3)), Some(Seat(0)));
        // From a seat that is no longer active.
        assert_eq!(s.next_after(Seat(1)), Some(Seat(2)));
        assert_eq!(s.next_after(Seat(4)), Some(Seat(0)));
        assert_eq!(s.next_after(Seat(200)), Some(Seat(0)));
    }

    #[test]
    fn next_after_single_and_empty() {
        assert_eq!(seats(&[5]).next_after(Seat(5)), Some(Seat(5)));
        assert_eq!(seats(&[5]).next_after(Seat(2)), Some(Seat(5)));
        assert_eq!(SeatSet::new().next_after(Seat(0)), None);
    }

    #[test]
    fn next_after_handles_max_seat() {
        let s = seats(&[0, u8::MAX]);
        assert_eq!(s.next_after(Seat(u8::MAX)), Some(Seat(0)));
        assert_eq!(s.next_after(Seat(0)), Some(Seat(u8::MAX)));
    }

    #[test]
    fn turn_order_from_visits_each_once() {
        let s = seats(&[0, 2, 3, 7]);
        let order: Vec<_> = s.turn_order_from(Seat(3)).collect();
        assert_eq!(order, [Seat(3), Seat(7), Seat(0), Seat(2)]);
        let order: Vec<_> = s.turn_order_from(Seat(4)).collect();
        assert_eq!(order, [Seat(7), Seat(0), Seat(2), Seat(3)]);
        assert_eq!(SeatSet::new().turn_order_from(Seat(0)).count(), 0);
    }

    #[test]
    fn set_operations() {
        let mut s = SeatSet::new();
        assert!(s.is_empty());
        assert!(s.insert(Seat(3)));
        assert!(!s.insert(Seat(3)));
        s.extend([Seat(1), Seat(2)]);
        assert_eq!(s.len(), 3);
        assert_eq!(s.first(), Some(Seat(1)));
        assert!(s.contains(Seat(2)));
        assert!(!s.remove(Seat(9)));
        assert_eq!(s.iter().collect::<Vec<_>>(), [Seat(1), Seat(2), Seat(3)]);
        assert_eq!((&s).into_iter().count(), 3);
    }

    #[test]
    fn display() {
        assert_eq!(Seat(3).to_string(), "seat 3");
    }

    #[test]
    fn serde_round_trip() {
        let seat = Seat(9);
        let bytes = postcard::to_allocvec(&seat).unwrap();
        assert_eq!(postcard::from_bytes::<Seat>(&bytes).unwrap(), seat);

        let set = seats(&[0, 4, 9]);
        let bytes = postcard::to_allocvec(&set).unwrap();
        assert_eq!(bytes, [3, 0, 4, 9]);
        assert_eq!(postcard::from_bytes::<SeatSet>(&bytes).unwrap(), set);
    }
}
