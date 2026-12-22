//! The [`GameRules`] trait every game implements, plus the types it exchanges with the room:
//! deal plans ([`DealStep`]), revealed and private cards ([`Revealed`], [`PrivateHand`]),
//! effects ([`Effect`]) and errors ([`RuleError`]).
//!
//! # Hand flow
//! 1. [`GameRules::new_hand`] builds the state from host options, seats and coin balances;
//!    later hands start with [`GameRules::next_hand`], which also gets the previous hand's
//!    state.
//! 2. The dealer shuffles [`GameRules::deck`] and deals [`GameRules::deal_plan`].
//! 3. Seats submit actions; every peer runs [`GameRules::apply`] on each one.
//! 4. Every card that becomes public (a public deal step or an [`Effect::Reveal`]) is passed
//!    back once the dealer has opened it, through [`GameRules::on_reveal`]. So is the slot
//!    the dealer chose for an [`Effect::Pick`].
//! 5. [`Effect::HandOver`] ends the hand.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::card::Card;
use crate::coins::{CoinBalances, CoinError, Coins};
use crate::deck::{DeckError, DeckSpec, SlotId};
use crate::meta::{GameMeta, MetaError};
use crate::seat::{Seat, SeatSet};

/// Where a dealt deck slot goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DealTarget {
    /// Face down to one seat; only that seat learns the card.
    Seat(Seat),
    /// Face up on the table; everyone learns the card (via [`GameRules::on_reveal`]).
    Public,
}

/// One step of a deal: deck slot `slot` goes to `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DealStep {
    /// Deck position being dealt.
    pub slot: SlotId,
    /// Recipient.
    pub to: DealTarget,
}

impl DealStep {
    /// Deals `slot` face down to `seat`.
    pub const fn private(slot: SlotId, seat: Seat) -> Self {
        DealStep {
            slot,
            to: DealTarget::Seat(seat),
        }
    }

    /// Deals `slot` face up to the table.
    pub const fn public(slot: SlotId) -> Self {
        DealStep {
            slot,
            to: DealTarget::Public,
        }
    }
}

/// A face-down card moving from one seat's hand to another's ([`Effect::Transfer`]): only
/// `to` learns the card (and `from`, who held it); nobody else does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Transfer {
    /// The slot, held face down by `from`.
    pub slot: SlotId,
    /// Its holder.
    pub from: Seat,
    /// The seat receiving it, another seat of the hand.
    pub to: Seat,
}

impl Transfer {
    /// Moves `slot` face down from `from` to `to`.
    pub const fn new(slot: SlotId, from: Seat, to: Seat) -> Self {
        Transfer { slot, from, to }
    }
}

macro_rules! slot_card_map_methods {
    ($name:ident) => {
        impl $name {
            /// An empty set.
            pub const fn new() -> Self {
                $name(BTreeMap::new())
            }

            /// Records `card` at `slot`, returning the card previously recorded there.
            pub fn insert(&mut self, slot: SlotId, card: Card) -> Option<Card> {
                self.0.insert(slot, card)
            }

            /// Forgets the card at `slot`, returning it if it was known.
            pub fn remove(&mut self, slot: SlotId) -> Option<Card> {
                self.0.remove(&slot)
            }

            /// The card at `slot`, if known.
            pub fn get(&self, slot: SlotId) -> Option<Card> {
                self.0.get(&slot).copied()
            }

            /// Whether the card at `slot` is known.
            pub fn contains(&self, slot: SlotId) -> bool {
                self.0.contains_key(&slot)
            }

            /// Number of known cards.
            pub fn len(&self) -> usize {
                self.0.len()
            }

            /// Whether no cards are known.
            pub fn is_empty(&self) -> bool {
                self.0.is_empty()
            }

            /// Known `(slot, card)` pairs in ascending slot order.
            pub fn iter(&self) -> impl Iterator<Item = (SlotId, Card)> + '_ {
                self.0.iter().map(|(&slot, &card)| (slot, card))
            }

            /// Known slots in ascending order.
            pub fn slots(&self) -> impl Iterator<Item = SlotId> + '_ {
                self.0.keys().copied()
            }
        }

        impl FromIterator<(SlotId, Card)> for $name {
            fn from_iter<I: IntoIterator<Item = (SlotId, Card)>>(iter: I) -> Self {
                $name(iter.into_iter().collect())
            }
        }

        impl Extend<(SlotId, Card)> for $name {
            fn extend<I: IntoIterator<Item = (SlotId, Card)>>(&mut self, iter: I) {
                self.0.extend(iter);
            }
        }
    };
}

/// Cards that have become public, keyed by deck slot. Passed to [`GameRules::on_reveal`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Revealed(BTreeMap<SlotId, Card>);

slot_card_map_methods!(Revealed);

/// Cards one seat holds face down and knows privately, keyed by deck slot.
///
/// Lives only on the owner's device: it is deliberately not serializable, and its `Debug`
/// output shows only the card count, so it cannot leak into logs or the wire.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct PrivateHand(BTreeMap<SlotId, Card>);

slot_card_map_methods!(PrivateHand);

impl fmt::Debug for PrivateHand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrivateHand")
            .field("cards", &self.0.len())
            .finish_non_exhaustive()
    }
}

/// Something the room must do after a rule step. New kinds may be added.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Effect {
    /// Deal more slots (e.g. Poker's flop, drawing from a stock). Public steps are reported
    /// back through [`GameRules::on_reveal`].
    Deal(Vec<DealStep>),
    /// Open already-dealt slots so everyone sees them (Bluff challenge, showdown, playing a
    /// card face up). The cards are reported back through [`GameRules::on_reveal`].
    Reveal(Vec<SlotId>),
    /// Transfer coins between seats (applied with [`CoinBalances::transfer`]).
    MoveCoins {
        /// Paying seat.
        from: Seat,
        /// Receiving seat.
        to: Seat,
        /// Amount moved.
        amount: Coins,
    },
    /// The hand has ended. `game_over` is true when the game itself is finished.
    HandOver {
        /// Whether no further hands follow.
        game_over: bool,
    },
    /// Pick one of these already-public slots uniformly at random, so that no seat can
    /// predict or steer the choice (Bhabhi's draw from the waste pile). The pick is reported
    /// back through [`GameRules::on_reveal`] as exactly one of these slots with its card.
    /// An empty list is ignored.
    Pick(Vec<SlotId>),
    /// Move face-down cards between hands (pulling a card from another player, taking a
    /// whole hand): each card stays hidden from every seat but its old and new holder. The
    /// rules record the new holder when they return this; nothing is reported back, and the
    /// room accepts no action until the dealer has moved the cards. An empty list is
    /// ignored.
    Transfer(Vec<Transfer>),
}

/// What can go wrong when starting a hand, applying an action or a reveal, or decoding plugin
/// input. Rule errors from [`GameRules::apply`] mean the action is rejected by every peer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Error)]
#[non_exhaustive]
pub enum RuleError {
    /// The host options are invalid for this game or this seat count.
    #[error("invalid options: {0}")]
    InvalidOptions(String),
    /// The seat count is outside the game's range.
    #[error(transparent)]
    Players(#[from] MetaError),
    /// A coin operation failed (e.g. a seat cannot cover a stake).
    #[error(transparent)]
    Coins(#[from] CoinError),
    /// A slot is outside the hand's deck.
    #[error(transparent)]
    Deck(#[from] DeckError),
    /// The seat is not part of this hand.
    #[error("{0} is not in this hand")]
    UnknownSeat(Seat),
    /// It is not this seat's turn.
    #[error("it is not {0}'s turn")]
    NotYourTurn(Seat),
    /// The action is not legal in the current state.
    #[error("illegal action: {0}")]
    IllegalAction(String),
    /// The hand is already over.
    #[error("the hand is over")]
    HandOver,
    /// No hand has been started yet ([`GameInstance`](crate::GameInstance) only).
    #[error("no hand in progress")]
    NoHand,
    /// Cards were revealed that the rules were not waiting for.
    #[error("unexpected reveal")]
    UnexpectedReveal,
    /// A reveal is missing a slot the rules were waiting for.
    #[error("{0} was not revealed")]
    MissingCard(SlotId),
    /// Bytes could not be decoded (bad, truncated or trailing data).
    #[error("malformed {0}")]
    Decode(&'static str),
    /// A value could not be encoded.
    #[error("cannot encode {0}")]
    Encode(&'static str),
}

/// The rules of one game. Implementations must be deterministic: no floats, wall-clock,
/// randomness or I/O, and ordered collections only, so every peer computes the same state.
///
/// Validation of everything public happens in [`apply`](Self::apply) and
/// [`on_reveal`](Self::on_reveal), which every peer runs. Implementations should check an
/// action fully before mutating the state; the [`GameInstance`](crate::GameInstance) wrapper
/// additionally discards the state of a failed step.
pub trait GameRules: Send + Sync + 'static {
    /// Full public game state (never contains face-down cards).
    type State: Clone + Send + Serialize + DeserializeOwned + 'static;
    /// A move a seat can submit.
    type Action: Clone + Send + Serialize + DeserializeOwned + 'static;
    /// Per-seat projection rendered by the UI.
    type View: Serialize;
    /// Host-set options (house rules, deck choice, stakes).
    type Options: Clone + Send + Serialize + DeserializeOwned + 'static;

    /// Static description: id, name, player range, coins, default deck.
    fn meta(&self) -> GameMeta;

    /// Starts the first hand of a game. Rejects option/seat combinations the game does not
    /// support.
    fn new_hand(
        &self,
        opts: &Self::Options,
        seats: &SeatSet,
        coins: &CoinBalances,
    ) -> Result<Self::State, RuleError>;

    /// Starts a later hand of the same game. `prev` is the state the previous hand was left
    /// in: finished, or aborted part-way (a seat removed, then
    /// [`Room::next_hand`](crate::Room::next_hand)). Games that keep something across hands
    /// (a running score, a dealer rotation) carry it from `prev` into the new state; `seats`
    /// may differ from `prev`'s when players left or joined. Defaults to
    /// [`new_hand`](Self::new_hand), so each hand starts afresh.
    fn next_hand(
        &self,
        opts: &Self::Options,
        prev: &Self::State,
        seats: &SeatSet,
        coins: &CoinBalances,
    ) -> Result<Self::State, RuleError> {
        let _ = prev;
        self.new_hand(opts, seats, coins)
    }

    /// Deck to shuffle for this hand. Defaults to [`GameMeta::deck`]; games whose options
    /// choose the deck (e.g. Bluff with 104 cards) override it.
    fn deck(&self, s: &Self::State) -> DeckSpec {
        let _ = s;
        self.meta().deck()
    }

    /// Initial deal for the hand.
    fn deal_plan(&self, s: &Self::State) -> Vec<DealStep>;

    /// Actions `seat` may take now; the UI offers only these (FR-10). `own` is the seat's
    /// private hand, for rules that depend on it (e.g. following suit).
    fn legal_actions(&self, s: &Self::State, seat: Seat, own: &PrivateHand) -> Vec<Self::Action>;

    /// Validates and applies `a` by `seat`, returning the effects to carry out.
    fn apply(
        &self,
        s: &mut Self::State,
        seat: Seat,
        a: &Self::Action,
    ) -> Result<Vec<Effect>, RuleError>;

    /// Records cards that just became public (from a public deal step or an
    /// [`Effect::Reveal`]) and returns any follow-up effects.
    fn on_reveal(&self, s: &mut Self::State, cards: &Revealed) -> Result<Vec<Effect>, RuleError>;

    /// What `seat` sees: public state plus its own private cards.
    fn view(&self, s: &Self::State, seat: Seat, own: &PrivateHand) -> Self::View;

    /// What an observer without a seat (a spectator) sees: public state only, as a view
    /// with no hand of its own. It is built from the state alone, which every peer holds
    /// identically (its hash is checkpointed), so it can hold no card that is not already
    /// public. `None`, the default, when the game offers no public view.
    fn public_view(&self, s: &Self::State) -> Option<Self::View> {
        let _ = s;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::{Rank, Suit};

    fn card(rank: Rank, suit: Suit) -> Card {
        Card::new(rank, suit)
    }

    #[test]
    fn deal_step_constructors() {
        assert_eq!(
            DealStep::private(SlotId(3), Seat(1)),
            DealStep {
                slot: SlotId(3),
                to: DealTarget::Seat(Seat(1))
            }
        );
        assert_eq!(DealStep::public(SlotId(4)).to, DealTarget::Public);
    }

    #[test]
    fn slot_card_maps() {
        let mut r = Revealed::new();
        assert!(r.is_empty());
        assert_eq!(r.insert(SlotId(5), card(Rank::Ace, Suit::Spades)), None);
        r.extend([(SlotId(1), card(Rank::Two, Suit::Clubs))]);
        assert_eq!(r.len(), 2);
        assert!(r.contains(SlotId(5)));
        assert_eq!(r.get(SlotId(1)), Some(card(Rank::Two, Suit::Clubs)));
        assert_eq!(r.get(SlotId(2)), None);
        assert_eq!(r.slots().collect::<Vec<_>>(), [SlotId(1), SlotId(5)]);
        let mut gone = r.clone();
        assert_eq!(gone.remove(SlotId(1)), Some(card(Rank::Two, Suit::Clubs)));
        assert_eq!(gone.remove(SlotId(1)), None);
        assert_eq!(gone.len(), 1);

        let h: PrivateHand = r.iter().collect();
        assert_eq!(h.iter().collect::<Vec<_>>(), r.iter().collect::<Vec<_>>());
    }

    #[test]
    fn private_hand_debug_hides_cards() {
        let h: PrivateHand = [(SlotId(0), card(Rank::Ace, Suit::Spades))]
            .into_iter()
            .collect();
        let debug = format!("{h:?}");
        assert_eq!(debug, "PrivateHand { cards: 1, .. }");
        assert!(!debug.contains("Ace"));
    }

    #[test]
    fn serde_round_trip() {
        let r: Revealed = [(SlotId(7), card(Rank::Ten, Suit::Diamonds))]
            .into_iter()
            .collect();
        let bytes = postcard::to_allocvec(&r).unwrap();
        assert_eq!(postcard::from_bytes::<Revealed>(&bytes).unwrap(), r);

        let effects = vec![
            Effect::Deal(vec![
                DealStep::private(SlotId(0), Seat(0)),
                DealStep::public(SlotId(1)),
            ]),
            Effect::Reveal(vec![SlotId(0)]),
            Effect::MoveCoins {
                from: Seat(0),
                to: Seat(1),
                amount: Coins::new(5),
            },
            Effect::HandOver { game_over: true },
            Effect::Pick(vec![SlotId(2), SlotId(9)]),
            Effect::Transfer(vec![Transfer::new(SlotId(3), Seat(0), Seat(1))]),
        ];
        let bytes = postcard::to_allocvec(&effects).unwrap();
        assert_eq!(
            postcard::from_bytes::<Vec<Effect>>(&bytes).unwrap(),
            effects
        );
    }

    #[test]
    fn error_display() {
        assert_eq!(
            RuleError::NotYourTurn(Seat(2)).to_string(),
            "it is not seat 2's turn"
        );
        assert_eq!(
            RuleError::MissingCard(SlotId(4)).to_string(),
            "slot 4 was not revealed"
        );
        assert_eq!(
            RuleError::from(MetaError::TooFewPlayers { count: 1, min: 2 }).to_string(),
            "1 players is too few (minimum 2)"
        );
    }
}
