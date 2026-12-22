//! The floor (loose cards and houses) and the subset searches behind captures and builds.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;

use cipher_cards_core::{Card, SeatSet, SlotId};
use serde::{Deserialize, Serialize};

use crate::score::capture_value;

/// House values: 9 up to 13 (king).
pub const HOUSE_VALUES: RangeInclusive<u8> = 9..=13;

/// A pile on the floor that can only be captured whole, by a card of its value (ghar).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct House {
    /// Capture value, 9 to 13.
    pub value: u8,
    /// The cards in the pile.
    pub cards: BTreeMap<SlotId, Card>,
    /// Holds the value more than once (pukka): it can be added to but never broken.
    pub cemented: bool,
    /// Seats that must keep a card of the value until the house is captured or broken.
    pub owners: SeatSet,
}

/// The cards on the table, all face up.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Floor {
    /// Cards that are not part of a house.
    pub loose: BTreeMap<SlotId, Card>,
    /// Houses by value; there is at most one house of each value.
    pub houses: BTreeMap<u8, House>,
}

impl Floor {
    /// Whether no card is on the floor.
    pub fn is_empty(&self) -> bool {
        self.loose.is_empty() && self.houses.is_empty()
    }

    /// Cards on the floor, loose and in houses.
    pub fn card_count(&self) -> usize {
        self.loose.len() + self.houses.values().map(|h| h.cards.len()).sum::<usize>()
    }
}

/// A set of loose cards: bit `i` is the `i`-th loose card in slot order (at most 52).
pub(crate) type Mask = u64;

/// The loose cards, indexed for subset searches.
pub(crate) struct Loose {
    slots: Vec<SlotId>,
    values: Vec<u8>,
}

impl Loose {
    pub(crate) fn new(floor: &Floor) -> Self {
        let (slots, values) = floor
            .loose
            .iter()
            .map(|(&slot, &card)| (slot, capture_value(card)))
            .unzip();
        Loose { slots, values }
    }

    pub(crate) fn all(&self) -> Mask {
        match self.slots.len() {
            64.. => Mask::MAX,
            n => (1 << n) - 1,
        }
    }

    /// The mask of `slots`, or `None` if one of them is not a loose card.
    pub(crate) fn mask(&self, slots: &BTreeSet<SlotId>) -> Option<Mask> {
        slots.iter().try_fold(0, |mask, slot| {
            let i = self.slots.binary_search(slot).ok()?;
            Some(mask | 1 << i)
        })
    }

    pub(crate) fn slots(&self, mask: Mask) -> BTreeSet<SlotId> {
        self.indices(mask).map(|i| self.slots[i]).collect()
    }

    pub(crate) fn sum(&self, mask: Mask) -> u32 {
        self.indices(mask).map(|i| u32::from(self.values[i])).sum()
    }

    /// Loose cards of exactly `value`.
    pub(crate) fn of_value(&self, value: u8) -> Mask {
        self.indices(self.all())
            .filter(|&i| self.values[i] == value)
            .fold(0, |mask, i| mask | 1 << i)
    }

    /// Every set of cards within `within` whose capture values add up to `target`.
    pub(crate) fn groups(&self, within: Mask, target: u8) -> Vec<Mask> {
        let indices: Vec<usize> = self.indices(within).collect();
        let mut out = Vec::new();
        self.collect_groups(&indices, 0, u32::from(target), 0, 0, &mut out);
        out
    }

    fn collect_groups(
        &self,
        indices: &[usize],
        from: usize,
        target: u32,
        sum: u32,
        mask: Mask,
        out: &mut Vec<Mask>,
    ) {
        if sum == target {
            // Every card is worth at least 1, so no larger set can add up too.
            out.push(mask);
            return;
        }
        for (k, &i) in indices.iter().enumerate().skip(from) {
            let next = sum + u32::from(self.values[i]);
            if next <= target {
                self.collect_groups(indices, k + 1, target, next, mask | 1 << i, out);
            }
        }
    }

    fn indices(&self, mask: Mask) -> impl Iterator<Item = usize> + '_ {
        (0..self.slots.len()).filter(move |&i| mask & 1 << i != 0)
    }
}

/// Whether `mask` splits into disjoint `groups`.
pub(crate) fn partitions(groups: &[Mask], mask: Mask) -> bool {
    if mask == 0 {
        return true;
    }
    let lowest = mask.isolate_lowest_one();
    groups
        .iter()
        .filter(|&&g| g & lowest != 0 && g & !mask == 0)
        .any(|&g| partitions(groups, mask & !g))
}

/// Whether `mask` leaves no group untouched: no further disjoint group could be added.
pub(crate) fn is_maximal(groups: &[Mask], mask: Mask) -> bool {
    groups.iter().all(|&g| g & mask != 0)
}

/// The card sets made of disjoint `groups` (each union once); only the maximal ones if
/// `maximal`. The empty set is included when allowed.
pub(crate) fn packings(groups: &[Mask], maximal: bool) -> BTreeSet<Mask> {
    let mut out = BTreeSet::new();
    let mut seen = BTreeSet::new();
    pack(groups, 0, 0, maximal, &mut seen, &mut out);
    out
}

fn pack(
    groups: &[Mask],
    k: usize,
    used: Mask,
    maximal: bool,
    seen: &mut BTreeSet<(usize, Mask)>,
    out: &mut BTreeSet<Mask>,
) {
    if !seen.insert((k, used)) {
        return;
    }
    let Some(&group) = groups.get(k) else {
        if !maximal || is_maximal(groups, used) {
            out.insert(used);
        }
        return;
    };
    if group & used == 0 {
        pack(groups, k + 1, used | group, maximal, seen, out);
    }
    pack(groups, k + 1, used, maximal, seen, out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use cipher_cards_core::{Rank, Suit};

    fn floor(ranks: &[Rank]) -> Floor {
        Floor {
            loose: ranks
                .iter()
                .enumerate()
                .map(|(i, &r)| (SlotId(i as u16), Card::new(r, Suit::Hearts)))
                .collect(),
            houses: BTreeMap::new(),
        }
    }

    #[test]
    fn groups_and_maximal_packings() {
        // Pagat: with 2, 3, 5, 6 on the floor a jack takes 2+3+6 or 5+6, not both.
        let f = floor(&[Rank::Two, Rank::Three, Rank::Five, Rank::Six]);
        let loose = Loose::new(&f);
        let groups = loose.groups(loose.all(), 11);
        assert_eq!(groups, [0b1011, 0b1100]);
        let max: Vec<_> = packings(&groups, true).into_iter().collect();
        assert_eq!(max, [0b1011, 0b1100]);
        assert_eq!(packings(&groups, false).len(), 3);
        assert!(partitions(&groups, 0b1011) && !partitions(&groups, 0b1111));
        assert!(is_maximal(&groups, 0b1100) && !is_maximal(&groups, 0));
        // A, 3, 5, 7, 8: an 8 takes A+7, 3+5 and the 8 together.
        let f = floor(&[Rank::Ace, Rank::Three, Rank::Five, Rank::Seven, Rank::Eight]);
        let loose = Loose::new(&f);
        let groups = loose.groups(loose.all(), 8);
        let max: Vec<_> = packings(&groups, true).into_iter().collect();
        assert_eq!(max, [loose.all()]);
        assert_eq!(loose.of_value(8), 0b10000);
        assert_eq!(loose.sum(loose.all()), 24);
        let slots: BTreeSet<SlotId> = [SlotId(0), SlotId(3)].into_iter().collect();
        assert_eq!(loose.mask(&slots), Some(0b1001));
        assert_eq!(loose.slots(0b1001), slots);
        assert_eq!(loose.mask(&[SlotId(9)].into_iter().collect()), None);
    }
}
