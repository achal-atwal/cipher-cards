//! Playing-card primitives: [`Suit`], [`Rank`] and [`Card`].
//!
//! Orderings here are *canonical*, not game rules: they give every peer the same sort order
//! and deck layout. Games define their own rank comparisons (ace-low, trumps, …).

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors from converting raw values into card primitives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum CardError {
    /// Suit index outside `0..4`.
    #[error("invalid suit index {0} (expected 0..4)")]
    InvalidSuit(u8),
    /// Rank value outside `2..=14`.
    #[error("invalid rank value {0} (expected 2..=14)")]
    InvalidRank(u8),
    /// Card index outside `0..52`.
    #[error("invalid card index {0} (expected 0..52)")]
    InvalidCardIndex(u8),
}

/// One of the four French suits, in canonical order ♣ < ♦ < ♥ < ♠.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Suit {
    /// ♣
    Clubs,
    /// ♦
    Diamonds,
    /// ♥
    Hearts,
    /// ♠
    Spades,
}

impl Suit {
    /// All suits in canonical order.
    pub const ALL: [Suit; 4] = [Suit::Clubs, Suit::Diamonds, Suit::Hearts, Suit::Spades];

    /// Position in [`Suit::ALL`] (`0..4`).
    pub const fn index(self) -> u8 {
        self as u8
    }

    /// Inverse of [`Suit::index`].
    pub const fn from_index(index: u8) -> Result<Self, CardError> {
        match index {
            0 => Ok(Suit::Clubs),
            1 => Ok(Suit::Diamonds),
            2 => Ok(Suit::Hearts),
            3 => Ok(Suit::Spades),
            _ => Err(CardError::InvalidSuit(index)),
        }
    }

    /// Unicode suit symbol (`♣ ♦ ♥ ♠`), used by `Display`.
    pub const fn symbol(self) -> char {
        match self {
            Suit::Clubs => '♣',
            Suit::Diamonds => '♦',
            Suit::Hearts => '♥',
            Suit::Spades => '♠',
        }
    }

    /// ASCII letter (`C D H S`) for terminals without Unicode.
    pub const fn letter(self) -> char {
        match self {
            Suit::Clubs => 'C',
            Suit::Diamonds => 'D',
            Suit::Hearts => 'H',
            Suit::Spades => 'S',
        }
    }

    /// `true` for diamonds and hearts.
    pub const fn is_red(self) -> bool {
        matches!(self, Suit::Diamonds | Suit::Hearts)
    }
}

impl fmt::Display for Suit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.symbol())
    }
}

/// Card rank, ordered 2 < 3 < … < King < Ace (ace high).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Rank {
    /// 2
    Two = 2,
    /// 3
    Three,
    /// 4
    Four,
    /// 5
    Five,
    /// 6
    Six,
    /// 7
    Seven,
    /// 8
    Eight,
    /// 9
    Nine,
    /// 10
    Ten,
    /// J
    Jack,
    /// Q
    Queen,
    /// K
    King,
    /// A (high in canonical order; games may treat it as low)
    Ace,
}

impl Rank {
    /// All ranks in canonical order (Two … Ace).
    pub const ALL: [Rank; 13] = [
        Rank::Two,
        Rank::Three,
        Rank::Four,
        Rank::Five,
        Rank::Six,
        Rank::Seven,
        Rank::Eight,
        Rank::Nine,
        Rank::Ten,
        Rank::Jack,
        Rank::Queen,
        Rank::King,
        Rank::Ace,
    ];

    /// Numeric value `2..=14` (Jack 11, Queen 12, King 13, Ace 14).
    pub const fn value(self) -> u8 {
        self as u8
    }

    /// Inverse of [`Rank::value`].
    pub const fn from_value(value: u8) -> Result<Self, CardError> {
        if value < 2 || value > 14 {
            return Err(CardError::InvalidRank(value));
        }
        Ok(Rank::ALL[(value - 2) as usize])
    }

    /// Short label used by `Display`: `2`…`10`, `J`, `Q`, `K`, `A`.
    pub const fn label(self) -> &'static str {
        match self {
            Rank::Two => "2",
            Rank::Three => "3",
            Rank::Four => "4",
            Rank::Five => "5",
            Rank::Six => "6",
            Rank::Seven => "7",
            Rank::Eight => "8",
            Rank::Nine => "9",
            Rank::Ten => "10",
            Rank::Jack => "J",
            Rank::Queen => "Q",
            Rank::King => "K",
            Rank::Ace => "A",
        }
    }
}

impl fmt::Display for Rank {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// A playing card.
///
/// Canonical order is suit-major (♣2 … ♣A, ♦2 … ♠A), matching [`Card::index`] and the
/// layout of a fresh deck. Cards from different physical decks of a multi-deck game are
/// equal; deck positions are distinguished by [`SlotId`](crate::SlotId).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Card {
    /// Suit (compared first).
    pub suit: Suit,
    /// Rank (compared second).
    pub rank: Rank,
}

impl Card {
    /// Number of distinct cards in a standard deck.
    pub const COUNT: u8 = 52;

    /// Creates a card.
    pub const fn new(rank: Rank, suit: Suit) -> Self {
        Card { suit, rank }
    }

    /// Stable index `0..52` in canonical order (`suit * 13 + rank - 2`).
    pub const fn index(self) -> u8 {
        self.suit.index() * 13 + (self.rank.value() - 2)
    }

    /// Inverse of [`Card::index`].
    pub const fn from_index(index: u8) -> Result<Self, CardError> {
        if index >= Self::COUNT {
            return Err(CardError::InvalidCardIndex(index));
        }
        Ok(Card {
            suit: Suit::ALL[(index / 13) as usize],
            rank: Rank::ALL[(index % 13) as usize],
        })
    }
}

impl fmt::Display for Card {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.rank, self.suit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suit_order_and_index_round_trip() {
        assert!(Suit::Clubs < Suit::Diamonds);
        assert!(Suit::Diamonds < Suit::Hearts);
        assert!(Suit::Hearts < Suit::Spades);
        for (i, s) in Suit::ALL.iter().enumerate() {
            assert_eq!(s.index() as usize, i);
            assert_eq!(Suit::from_index(s.index()), Ok(*s));
        }
        assert_eq!(Suit::from_index(4), Err(CardError::InvalidSuit(4)));
    }

    #[test]
    fn rank_order_and_value_round_trip() {
        assert!(Rank::ALL.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(Rank::Two.value(), 2);
        assert_eq!(Rank::Ace.value(), 14);
        for r in Rank::ALL {
            assert_eq!(Rank::from_value(r.value()), Ok(r));
        }
        assert_eq!(Rank::from_value(1), Err(CardError::InvalidRank(1)));
        assert_eq!(Rank::from_value(15), Err(CardError::InvalidRank(15)));
    }

    #[test]
    fn card_index_round_trips_and_matches_order() {
        let cards: Vec<Card> = (0..Card::COUNT)
            .map(|i| Card::from_index(i).unwrap())
            .collect();
        for (i, c) in cards.iter().enumerate() {
            assert_eq!(c.index() as usize, i);
        }
        assert!(cards.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(cards[0], Card::new(Rank::Two, Suit::Clubs));
        assert_eq!(cards[51], Card::new(Rank::Ace, Suit::Spades));
        assert_eq!(Card::from_index(52), Err(CardError::InvalidCardIndex(52)));
    }

    #[test]
    fn card_orders_by_suit_then_rank() {
        assert!(Card::new(Rank::Ace, Suit::Clubs) < Card::new(Rank::Two, Suit::Diamonds));
        assert!(Card::new(Rank::Two, Suit::Spades) < Card::new(Rank::Three, Suit::Spades));
    }

    #[test]
    fn display() {
        assert_eq!(Card::new(Rank::Ace, Suit::Spades).to_string(), "A♠");
        assert_eq!(Card::new(Rank::Ten, Suit::Hearts).to_string(), "10♥");
        assert_eq!(Card::new(Rank::Two, Suit::Clubs).to_string(), "2♣");
        assert_eq!(Suit::Diamonds.letter(), 'D');
        assert!(Suit::Hearts.is_red() && !Suit::Spades.is_red());
    }

    #[test]
    fn serde_round_trip_all_cards() {
        for i in 0..Card::COUNT {
            let card = Card::from_index(i).unwrap();
            let bytes = postcard::to_allocvec(&card).unwrap();
            assert_eq!(postcard::from_bytes::<Card>(&bytes).unwrap(), card);
        }
    }
}
