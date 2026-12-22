//! Deck descriptions ([`DeckSpec`]) and deck positions ([`SlotId`]).
//!
//! A `DeckSpec` lists a deck's cards in canonical (unshuffled) order. The dealer shuffles
//! that list; games then refer to shuffled positions by `SlotId` without knowing the cards.

use std::fmt;
use std::num::NonZeroU8;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::card::{Card, Rank, Suit};

/// Errors from building or indexing a deck.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Error)]
pub enum DeckError {
    /// A standard deck needs at least one copy.
    #[error("a deck needs at least one copy")]
    ZeroCopies,
    /// A stripped deck needs at least one card ([`CardSet`]).
    #[error("a stripped deck needs at least one card")]
    NoCards,
    /// A [`CardSet`] names a card index past the 52 of a standard pack.
    #[error("card index {0} is outside a 52-card pack")]
    NoSuchCard(u8),
    /// The slot is past the end of the deck.
    #[error("{slot} is out of range for a {len}-card deck")]
    SlotOutOfRange {
        /// Requested slot.
        slot: SlotId,
        /// Number of cards in the deck.
        len: u16,
    },
}

/// Which cards make up a deck before shuffling.
///
/// Non-exhaustive so game-specific decks (stripped decks, jokers, …) can be added later
/// without breaking matches in other crates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum DeckSpec {
    /// `copies` standard 52-card French decks shuffled together, no jokers.
    Standard {
        /// Number of 52-card decks.
        copies: NonZeroU8,
    },
    /// Some cards of one standard pack, in canonical order (e.g. 3-2-5's 30 cards).
    Stripped {
        /// The cards kept.
        cards: CardSet,
    },
}

/// A non-empty set of distinct cards of one standard pack, for a [`DeckSpec::Stripped`]
/// deck. Encoded as a 52-bit mask over [`Card::index`]; decoding refuses an empty set and
/// bits past the pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct CardSet(u64);

impl CardSet {
    /// The set of `cards` (duplicates count once); [`DeckError::NoCards`] when empty.
    pub const fn of(cards: &[Card]) -> Result<CardSet, DeckError> {
        let mut mask = 0u64;
        let mut i = 0;
        while i < cards.len() {
            mask |= 1 << cards[i].index();
            i += 1;
        }
        match mask {
            0 => Err(DeckError::NoCards),
            _ => Ok(CardSet(mask)),
        }
    }

    /// How many cards the set holds.
    pub const fn len(self) -> u16 {
        self.0.count_ones() as u16
    }

    /// Never true: a set holds at least one card.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether `card` is in the set.
    pub const fn contains(self, card: Card) -> bool {
        self.0 & (1 << card.index()) != 0
    }

    /// The cards in canonical order (♣2 … ♠A).
    pub fn iter(self) -> impl Iterator<Item = Card> {
        (0..Card::COUNT)
            .filter(move |i| self.0 & (1 << i) != 0)
            .filter_map(|i| Card::from_index(i).ok())
    }
}

impl TryFrom<u64> for CardSet {
    type Error = DeckError;

    fn try_from(mask: u64) -> Result<Self, DeckError> {
        if mask == 0 {
            return Err(DeckError::NoCards);
        }
        match mask >> Card::COUNT {
            0 => Ok(CardSet(mask)),
            _ => Err(DeckError::NoSuchCard(63 - mask.leading_zeros() as u8)),
        }
    }
}

impl From<CardSet> for u64 {
    fn from(set: CardSet) -> u64 {
        set.0
    }
}

impl DeckSpec {
    /// One standard 52-card deck.
    pub const SINGLE: DeckSpec = DeckSpec::Standard {
        copies: NonZeroU8::MIN,
    };

    /// Two standard decks, 104 cards (e.g. Bluff with many players).
    pub const DOUBLE: DeckSpec = match NonZeroU8::new(2) {
        Some(copies) => DeckSpec::Standard { copies },
        None => unreachable!(),
    };

    /// `copies` standard 52-card decks.
    pub const fn standard(copies: u8) -> Result<Self, DeckError> {
        match NonZeroU8::new(copies) {
            Some(copies) => Ok(DeckSpec::Standard { copies }),
            None => Err(DeckError::ZeroCopies),
        }
    }

    /// Total number of cards (52 × copies for a standard deck).
    pub const fn card_count(&self) -> u16 {
        match self {
            DeckSpec::Standard { copies } => Card::COUNT as u16 * copies.get() as u16,
            DeckSpec::Stripped { cards } => cards.len(),
        }
    }

    /// All cards in canonical order: copy by copy, each copy ♣2 … ♠A.
    pub fn cards(&self) -> Vec<Card> {
        match self {
            DeckSpec::Standard { copies } => (0..copies.get())
                .flat_map(|_| {
                    Suit::ALL.into_iter().flat_map(|suit| {
                        Rank::ALL.into_iter().map(move |rank| Card::new(rank, suit))
                    })
                })
                .collect(),
            DeckSpec::Stripped { cards } => cards.iter().collect(),
        }
    }

    /// The card at `slot` in the canonical (unshuffled) order.
    pub fn card_at(&self, slot: SlotId) -> Result<Card, DeckError> {
        let len = self.card_count();
        if slot.0 >= len {
            return Err(DeckError::SlotOutOfRange { slot, len });
        }
        match self {
            DeckSpec::Standard { .. } => {
                let index = (slot.0 % u16::from(Card::COUNT)) as u8;
                Card::from_index(index).map_err(|_| DeckError::SlotOutOfRange { slot, len })
            }
            DeckSpec::Stripped { cards } => cards
                .iter()
                .nth(usize::from(slot.0))
                .ok_or(DeckError::SlotOutOfRange { slot, len }),
        }
    }

    /// Every slot of this deck, in order.
    pub fn slots(&self) -> impl Iterator<Item = SlotId> {
        (0..self.card_count()).map(SlotId)
    }
}

impl fmt::Display for DeckSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeckSpec::Standard { copies } if copies.get() == 1 => {
                f.write_str("standard 52-card deck")
            }
            DeckSpec::Standard { copies } => {
                write!(f, "{} standard decks ({} cards)", copies, self.card_count())
            }
            DeckSpec::Stripped { cards } => write!(f, "stripped {}-card deck", cards.len()),
        }
    }
}

/// A position in a dealt deck, `0..DeckSpec::card_count()`.
///
/// Slots identify cards without revealing them: the dealer knows which slot was dealt
/// to whom, and a card's face is learned only when its slot is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SlotId(pub u16);

impl SlotId {
    /// Zero-based position in the deck.
    pub const fn index(self) -> u16 {
        self.0
    }
}

impl fmt::Display for SlotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "slot {}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn single_deck_has_52_unique_cards_in_order() {
        let cards = DeckSpec::SINGLE.cards();
        assert_eq!(DeckSpec::SINGLE.card_count(), 52);
        assert_eq!(cards.len(), 52);
        assert_eq!(cards.iter().collect::<BTreeSet<_>>().len(), 52);
        assert!(cards.windows(2).all(|w| w[0] < w[1]));
        for (i, c) in cards.iter().enumerate() {
            assert_eq!(c.index() as usize, i);
        }
    }

    #[test]
    fn double_deck_has_each_card_twice() {
        let cards = DeckSpec::DOUBLE.cards();
        assert_eq!(DeckSpec::DOUBLE.card_count(), 104);
        assert_eq!(cards.len(), 104);
        assert_eq!(cards[..52], cards[52..]);
        assert_eq!(cards[..52], DeckSpec::SINGLE.cards()[..]);
    }

    #[test]
    fn standard_constructor() {
        assert_eq!(DeckSpec::standard(1), Ok(DeckSpec::SINGLE));
        assert_eq!(DeckSpec::standard(2), Ok(DeckSpec::DOUBLE));
        assert_eq!(DeckSpec::standard(0), Err(DeckError::ZeroCopies));
        assert_eq!(DeckSpec::standard(255).unwrap().card_count(), 13_260);
    }

    #[test]
    fn card_at_matches_cards_and_rejects_out_of_range() {
        for spec in [DeckSpec::SINGLE, DeckSpec::DOUBLE] {
            let cards = spec.cards();
            let slots: Vec<SlotId> = spec.slots().collect();
            assert_eq!(slots.len(), cards.len());
            for (slot, card) in slots.iter().zip(&cards) {
                assert_eq!(spec.card_at(*slot), Ok(*card));
            }
            let past = SlotId(spec.card_count());
            assert_eq!(
                spec.card_at(past),
                Err(DeckError::SlotOutOfRange {
                    slot: past,
                    len: spec.card_count()
                })
            );
        }
    }

    /// 3-2-5's pack: eight to ace in every suit, and the 7♥ and 7♠.
    fn thirty() -> CardSet {
        let mut cards: Vec<Card> = Suit::ALL
            .into_iter()
            .flat_map(|suit| {
                Rank::ALL
                    .into_iter()
                    .filter(|r| r.value() >= 8)
                    .map(move |rank| Card::new(rank, suit))
            })
            .collect();
        cards.push(Card::new(Rank::Seven, Suit::Hearts));
        cards.push(Card::new(Rank::Seven, Suit::Spades));
        CardSet::of(&cards).unwrap()
    }

    #[test]
    fn a_stripped_deck_holds_its_cards_in_canonical_order() {
        let spec = DeckSpec::Stripped { cards: thirty() };
        assert_eq!(spec.card_count(), 30);
        let cards = spec.cards();
        assert_eq!(cards.len(), 30);
        assert!(cards.windows(2).all(|w| w[0] < w[1]));
        assert!(cards.contains(&Card::new(Rank::Seven, Suit::Hearts)));
        assert!(!cards.contains(&Card::new(Rank::Seven, Suit::Clubs)));
        assert!(cards.iter().all(|c| thirty().contains(*c)));
        for (slot, card) in spec.slots().zip(&cards) {
            assert_eq!(spec.card_at(slot), Ok(*card));
        }
        assert_eq!(
            spec.card_at(SlotId(30)),
            Err(DeckError::SlotOutOfRange {
                slot: SlotId(30),
                len: 30
            })
        );
        assert_eq!(spec.to_string(), "stripped 30-card deck");
        let ace = Card::new(Rank::Ace, Suit::Spades);
        assert_eq!(CardSet::of(&[ace, ace]).map(CardSet::len), Ok(1));
        assert_eq!(CardSet::of(&[]), Err(DeckError::NoCards));
        assert!(!thirty().is_empty());
    }

    #[test]
    fn a_card_set_decodes_only_cards_of_one_pack() {
        let spec = DeckSpec::Stripped { cards: thirty() };
        let bytes = postcard::to_allocvec(&spec).unwrap();
        assert_eq!(postcard::from_bytes::<DeckSpec>(&bytes).unwrap(), spec);
        assert_eq!(CardSet::try_from(0), Err(DeckError::NoCards));
        assert_eq!(CardSet::try_from(1 << 52), Err(DeckError::NoSuchCard(52)));
        let empty = postcard::to_allocvec(&0u64).unwrap();
        assert!(postcard::from_bytes::<CardSet>(&empty).is_err());
    }

    #[test]
    fn display() {
        assert_eq!(DeckSpec::SINGLE.to_string(), "standard 52-card deck");
        assert_eq!(DeckSpec::DOUBLE.to_string(), "2 standard decks (104 cards)");
        assert_eq!(SlotId(7).to_string(), "slot 7");
        assert_eq!(
            DeckError::SlotOutOfRange {
                slot: SlotId(52),
                len: 52
            }
            .to_string(),
            "slot 52 is out of range for a 52-card deck"
        );
    }

    #[test]
    fn serde_round_trip() {
        for spec in [DeckSpec::SINGLE, DeckSpec::DOUBLE] {
            let bytes = postcard::to_allocvec(&spec).unwrap();
            assert_eq!(postcard::from_bytes::<DeckSpec>(&bytes).unwrap(), spec);
        }
        let slot = SlotId(103);
        let bytes = postcard::to_allocvec(&slot).unwrap();
        assert_eq!(postcard::from_bytes::<SlotId>(&bytes).unwrap(), slot);
    }

    #[test]
    fn deserializing_zero_copies_fails() {
        // postcard: variant 0 (Standard), then copies = 0.
        assert!(postcard::from_bytes::<DeckSpec>(&[0, 0]).is_err());
    }
}
