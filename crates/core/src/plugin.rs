//! Object-safe wrappers ([`GamePlugin`], [`GameInstance`]) so a registry and the room can
//! hold heterogeneous games behind `Box<dyn …>`. Options, actions, views and state cross this
//! boundary as postcard bytes; [`RulesPlugin`] adapts any [`GameRules`] implementation.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::coins::CoinBalances;
use crate::deck::DeckSpec;
use crate::meta::GameMeta;
use crate::rules::{DealStep, Effect, GameRules, PrivateHand, Revealed, RuleError};
use crate::seat::{Seat, SeatSet};

/// A game type, as listed in the registry.
pub trait GamePlugin: Send + Sync {
    /// Static description of the game.
    fn meta(&self) -> GameMeta;

    /// Creates a game instance from postcard-encoded host options.
    fn create(&self, opts: &[u8]) -> Result<Box<dyn GameInstance>, RuleError>;
}

/// One running game (fixed options) and the state of its current hand.
///
/// Every mutating method is atomic: on error the state is left exactly as before.
pub trait GameInstance: Send {
    /// Static description of the game.
    fn meta(&self) -> GameMeta;

    /// Starts a new hand, replacing any previous hand state. The rules get that state to
    /// carry what they keep across hands ([`GameRules::next_hand`]).
    fn new_hand(&mut self, seats: &SeatSet, coins: &CoinBalances) -> Result<(), RuleError>;

    /// Deck to shuffle for the current hand.
    fn deck(&self) -> Result<DeckSpec, RuleError>;

    /// Initial deal for the current hand.
    fn deal_plan(&self) -> Result<Vec<DealStep>, RuleError>;

    /// Postcard-encoded actions `seat` may take now.
    fn legal_actions(&self, seat: Seat, own: &PrivateHand) -> Result<Vec<Vec<u8>>, RuleError>;

    /// Decodes and applies a postcard-encoded action by `seat`.
    fn apply(&mut self, seat: Seat, action: &[u8]) -> Result<Vec<Effect>, RuleError>;

    /// Records cards that just became public.
    fn on_reveal(&mut self, cards: &Revealed) -> Result<Vec<Effect>, RuleError>;

    /// Postcard-encoded view for `seat`.
    fn view(&self, seat: Seat, own: &PrivateHand) -> Result<Vec<u8>, RuleError>;

    /// Postcard-encoded public view for an observer without a seat (no private cards; see
    /// [`GameRules::public_view`]), or `None` if the game has none.
    fn public_view(&self) -> Result<Option<Vec<u8>>, RuleError>;

    /// Canonical postcard encoding of the current hand state (state hashes, checkpoints).
    fn state(&self) -> Result<Vec<u8>, RuleError>;

    /// Replaces the current hand state with a postcard-encoded one (e.g. from a checkpoint).
    fn restore_state(&mut self, state: &[u8]) -> Result<(), RuleError>;
}

/// Adapts a [`GameRules`] implementation into a [`GamePlugin`].
#[derive(Debug)]
pub struct RulesPlugin<G> {
    rules: Arc<G>,
}

impl<G: GameRules> RulesPlugin<G> {
    /// Wraps `rules`.
    pub fn new(rules: G) -> Self {
        RulesPlugin {
            rules: Arc::new(rules),
        }
    }

    /// The wrapped rules.
    pub fn rules(&self) -> &G {
        &self.rules
    }
}

impl<G: GameRules> GamePlugin for RulesPlugin<G> {
    fn meta(&self) -> GameMeta {
        self.rules.meta()
    }

    fn create(&self, opts: &[u8]) -> Result<Box<dyn GameInstance>, RuleError> {
        Ok(Box::new(RulesInstance {
            rules: Arc::clone(&self.rules),
            options: decode(opts, "options")?,
            state: None,
        }))
    }
}

struct RulesInstance<G: GameRules> {
    rules: Arc<G>,
    options: G::Options,
    state: Option<G::State>,
}

impl<G: GameRules> RulesInstance<G> {
    fn hand(&self) -> Result<&G::State, RuleError> {
        self.state.as_ref().ok_or(RuleError::NoHand)
    }

    /// Runs `step` on a copy of the state and keeps the copy only on success.
    fn step(
        &mut self,
        step: impl FnOnce(&G, &mut G::State) -> Result<Vec<Effect>, RuleError>,
    ) -> Result<Vec<Effect>, RuleError> {
        let mut next = self.hand()?.clone();
        let effects = step(&self.rules, &mut next)?;
        self.state = Some(next);
        Ok(effects)
    }
}

impl<G: GameRules> GameInstance for RulesInstance<G> {
    fn meta(&self) -> GameMeta {
        self.rules.meta()
    }

    fn new_hand(&mut self, seats: &SeatSet, coins: &CoinBalances) -> Result<(), RuleError> {
        self.rules.meta().check_players(seats.len())?;
        let next = match &self.state {
            Some(prev) => self.rules.next_hand(&self.options, prev, seats, coins)?,
            None => self.rules.new_hand(&self.options, seats, coins)?,
        };
        self.state = Some(next);
        Ok(())
    }

    fn deck(&self) -> Result<DeckSpec, RuleError> {
        Ok(self.rules.deck(self.hand()?))
    }

    fn deal_plan(&self) -> Result<Vec<DealStep>, RuleError> {
        Ok(self.rules.deal_plan(self.hand()?))
    }

    fn legal_actions(&self, seat: Seat, own: &PrivateHand) -> Result<Vec<Vec<u8>>, RuleError> {
        self.rules
            .legal_actions(self.hand()?, seat, own)
            .iter()
            .map(|a| encode(a, "action"))
            .collect()
    }

    fn apply(&mut self, seat: Seat, action: &[u8]) -> Result<Vec<Effect>, RuleError> {
        let action: G::Action = decode(action, "action")?;
        self.step(|rules, s| rules.apply(s, seat, &action))
    }

    fn on_reveal(&mut self, cards: &Revealed) -> Result<Vec<Effect>, RuleError> {
        self.step(|rules, s| rules.on_reveal(s, cards))
    }

    fn view(&self, seat: Seat, own: &PrivateHand) -> Result<Vec<u8>, RuleError> {
        encode(&self.rules.view(self.hand()?, seat, own), "view")
    }

    fn public_view(&self) -> Result<Option<Vec<u8>>, RuleError> {
        self.rules
            .public_view(self.hand()?)
            .map(|view| encode(&view, "view"))
            .transpose()
    }

    fn state(&self) -> Result<Vec<u8>, RuleError> {
        encode(self.hand()?, "state")
    }

    fn restore_state(&mut self, state: &[u8]) -> Result<(), RuleError> {
        self.state = Some(decode(state, "state")?);
        Ok(())
    }
}

fn encode<T: Serialize>(value: &T, what: &'static str) -> Result<Vec<u8>, RuleError> {
    postcard::to_allocvec(value).map_err(|_| RuleError::Encode(what))
}

/// Decodes `bytes` as exactly one `T`, rejecting trailing bytes.
fn decode<T: DeserializeOwned>(bytes: &[u8], what: &'static str) -> Result<T, RuleError> {
    match postcard::take_from_bytes(bytes) {
        Ok((value, [])) => Ok(value),
        _ => Err(RuleError::Decode(what)),
    }
}
