//! Test support (crate tests, or the `test-support` feature): the "high card" game, a tiny
//! [`GameRules`] implementation for room, simulator and plugin tests. Not a real game.
//!
//! Each seat is dealt one face-down card. In seat order, each seat either shows its card or
//! folds (the last seat still in must show). The highest shown card (rank, then suit) wins
//! and every other seat pays it the stake. Fold exists so seats have a choice of actions.
//! Every hand ends with `HandOver { game_over: false }`; the next hand fails to start once a
//! seat cannot cover the stake.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    Card, CoinBalances, Coins, DealStep, DeckSpec, Effect, GameId, GameMeta, GameRules,
    PrivateHand, Revealed, RuleError, RulesPlugin, Seat, SeatSet, SlotId,
};

/// High-card options.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighCardOptions {
    /// Coins each losing seat pays the winner; must be positive.
    pub stake: Coins,
}

impl HighCardOptions {
    /// Postcard encoding, as passed to [`GamePlugin::create`](crate::GamePlugin::create).
    pub fn to_bytes(&self) -> Result<Vec<u8>, RuleError> {
        postcard::to_allocvec(self).map_err(|_| RuleError::Encode("options"))
    }
}

/// A high-card move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HighCardAction {
    /// Reveal the own card.
    Show,
    /// Drop out of the hand (not allowed for the last seat if nobody has shown).
    Fold,
}

impl HighCardAction {
    /// Postcard encoding, as passed to [`GameInstance::apply`](crate::GameInstance::apply).
    pub fn to_bytes(&self) -> Result<Vec<u8>, RuleError> {
        postcard::to_allocvec(self).map_err(|_| RuleError::Encode("action"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    Turn(Seat),
    AwaitingReveal(Seat),
    Over { winner: Seat },
}

/// Public high-card hand state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighCardState {
    stake: Coins,
    slots: BTreeMap<Seat, SlotId>,
    shown: BTreeMap<Seat, Card>,
    folded: SeatSet,
    phase: Phase,
}

/// What one seat sees.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighCardView {
    /// The seat's own face-down card, if it holds one.
    pub own_card: Option<Card>,
    /// Cards shown so far.
    pub shown: BTreeMap<Seat, Card>,
    /// Seats that folded.
    pub folded: SeatSet,
    /// Seat to act, if any.
    pub turn: Option<Seat>,
    /// Winner once the hand is over.
    pub winner: Option<Seat>,
}

/// The high-card rules (id `high-card`, 2–10 players, coins, one 52-card deck).
#[derive(Clone, Copy, Debug, Default)]
pub struct HighCard;

impl HighCard {
    /// The rules wrapped as a [`GamePlugin`](crate::GamePlugin).
    pub fn plugin() -> RulesPlugin<HighCard> {
        RulesPlugin::new(HighCard)
    }
}

impl HighCardState {
    fn seats(&self) -> impl Iterator<Item = Seat> + '_ {
        self.slots.keys().copied()
    }

    fn next_after(&self, seat: Seat) -> Option<Seat> {
        self.seats().find(|&s| s > seat)
    }

    fn rank_key(card: Card) -> (u8, u8) {
        (card.rank.value(), card.suit.index())
    }
}

impl HighCard {
    fn advance(s: &mut HighCardState, after: Seat) -> Result<Vec<Effect>, RuleError> {
        if let Some(next) = s.next_after(after) {
            s.phase = Phase::Turn(next);
            return Ok(Vec::new());
        }
        let (&winner, _) = s
            .shown
            .iter()
            .max_by_key(|(_, &card)| HighCardState::rank_key(card))
            .ok_or(RuleError::HandOver)?;
        s.phase = Phase::Over { winner };
        let mut effects: Vec<Effect> = s
            .seats()
            .filter(|&seat| seat != winner)
            .map(|from| Effect::MoveCoins {
                from,
                to: winner,
                amount: s.stake,
            })
            .collect();
        effects.push(Effect::HandOver { game_over: false });
        Ok(effects)
    }
}

impl GameRules for HighCard {
    type State = HighCardState;
    type Action = HighCardAction;
    type View = HighCardView;
    type Options = HighCardOptions;

    fn meta(&self) -> GameMeta {
        let meta = GameId::new("high-card")
            .and_then(|id| GameMeta::new(id, "High Card", 2, 10, true, DeckSpec::SINGLE));
        match meta {
            Ok(meta) => meta,
            Err(err) => unreachable!("constant high-card meta is valid: {err}"),
        }
    }

    fn new_hand(
        &self,
        opts: &HighCardOptions,
        seats: &SeatSet,
        coins: &CoinBalances,
    ) -> Result<HighCardState, RuleError> {
        if opts.stake.is_zero() {
            return Err(RuleError::InvalidOptions("stake must be positive".into()));
        }
        for seat in seats.iter() {
            let available = coins.get(seat).ok_or(RuleError::UnknownSeat(seat))?;
            available.checked_sub(opts.stake)?;
        }
        let first = seats.first().ok_or(RuleError::HandOver)?;
        Ok(HighCardState {
            stake: opts.stake,
            slots: seats.iter().zip(0..).map(|(s, i)| (s, SlotId(i))).collect(),
            shown: BTreeMap::new(),
            folded: SeatSet::new(),
            phase: Phase::Turn(first),
        })
    }

    fn deal_plan(&self, s: &HighCardState) -> Vec<DealStep> {
        s.slots
            .iter()
            .map(|(&seat, &slot)| DealStep::private(slot, seat))
            .collect()
    }

    fn legal_actions(
        &self,
        s: &HighCardState,
        seat: Seat,
        _own: &PrivateHand,
    ) -> Vec<HighCardAction> {
        match s.phase {
            Phase::Turn(turn) if turn == seat => {
                if s.shown.is_empty() && s.next_after(seat).is_none() {
                    vec![HighCardAction::Show]
                } else {
                    vec![HighCardAction::Show, HighCardAction::Fold]
                }
            }
            _ => Vec::new(),
        }
    }

    fn apply(
        &self,
        s: &mut HighCardState,
        seat: Seat,
        a: &HighCardAction,
    ) -> Result<Vec<Effect>, RuleError> {
        let slot = *s.slots.get(&seat).ok_or(RuleError::UnknownSeat(seat))?;
        match s.phase {
            Phase::Over { .. } => return Err(RuleError::HandOver),
            Phase::Turn(turn) if turn == seat => {}
            _ => return Err(RuleError::NotYourTurn(seat)),
        }
        if !self.legal_actions(s, seat, &PrivateHand::new()).contains(a) {
            return Err(RuleError::IllegalAction(format!("{a:?}")));
        }
        match a {
            HighCardAction::Show => {
                s.phase = Phase::AwaitingReveal(seat);
                Ok(vec![Effect::Reveal(vec![slot])])
            }
            HighCardAction::Fold => {
                s.folded.insert(seat);
                Self::advance(s, seat)
            }
        }
    }

    fn on_reveal(&self, s: &mut HighCardState, cards: &Revealed) -> Result<Vec<Effect>, RuleError> {
        let Phase::AwaitingReveal(seat) = s.phase else {
            return Err(RuleError::UnexpectedReveal);
        };
        let slot = *s.slots.get(&seat).ok_or(RuleError::UnknownSeat(seat))?;
        let card = cards.get(slot).ok_or(RuleError::MissingCard(slot))?;
        if cards.len() != 1 {
            return Err(RuleError::UnexpectedReveal);
        }
        s.shown.insert(seat, card);
        Self::advance(s, seat)
    }

    fn view(&self, s: &HighCardState, seat: Seat, own: &PrivateHand) -> HighCardView {
        let (turn, winner) = match s.phase {
            Phase::Turn(t) => (Some(t), None),
            Phase::AwaitingReveal(_) => (None, None),
            Phase::Over { winner } => (None, Some(winner)),
        };
        HighCardView {
            own_card: s.slots.get(&seat).and_then(|&slot| own.get(slot)),
            shown: s.shown.clone(),
            folded: s.folded.clone(),
            turn,
            winner,
        }
    }

    fn public_view(&self, s: &HighCardState) -> Option<HighCardView> {
        // With no private hand, the view of any seat holds no face-down card.
        Some(self.view(s, Seat(0), &PrivateHand::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DealTarget, GamePlugin, Rank, Suit};

    const STAKE: Coins = Coins::new(10);

    /// Fixed "shuffle": slot 0 = K♥, slot 1 = A♠, slot 2 = 7♦.
    fn dealt(slot: SlotId) -> Card {
        let cards = [
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Seven, Suit::Diamonds),
        ];
        cards[usize::from(slot.index())]
    }

    fn hand_of(rules: &HighCard, s: &HighCardState, seat: Seat) -> PrivateHand {
        rules
            .deal_plan(s)
            .into_iter()
            .filter(|step| step.to == DealTarget::Seat(seat))
            .map(|step| (step.slot, dealt(step.slot)))
            .collect()
    }

    fn reveal(slots: &[SlotId]) -> Revealed {
        slots.iter().map(|&slot| (slot, dealt(slot))).collect()
    }

    fn setup(players: u8) -> (HighCard, HighCardState, CoinBalances) {
        let seats = SeatSet::first_n(players);
        let coins = CoinBalances::equal(seats.iter(), Coins::new(100)).unwrap();
        let s = HighCard
            .new_hand(&HighCardOptions { stake: STAKE }, &seats, &coins)
            .unwrap();
        (HighCard, s, coins)
    }

    fn options_bytes() -> Vec<u8> {
        postcard::to_allocvec(&HighCardOptions { stake: STAKE }).unwrap()
    }

    fn action_bytes(a: HighCardAction) -> Vec<u8> {
        postcard::to_allocvec(&a).unwrap()
    }

    #[test]
    fn deal_plan_gives_each_seat_one_private_slot() {
        let (rules, s, _) = setup(3);
        assert_eq!(rules.deck(&s), DeckSpec::SINGLE);
        assert_eq!(
            rules.deal_plan(&s),
            [
                DealStep::private(SlotId(0), Seat(0)),
                DealStep::private(SlotId(1), Seat(1)),
                DealStep::private(SlotId(2), Seat(2)),
            ]
        );
    }

    #[test]
    fn new_hand_validates_options_and_coins() {
        let seats = SeatSet::first_n(2);
        let rich = CoinBalances::equal(seats.iter(), Coins::new(100)).unwrap();
        let zero = HighCardOptions { stake: Coins::ZERO };
        assert!(matches!(
            HighCard.new_hand(&zero, &seats, &rich),
            Err(RuleError::InvalidOptions(_))
        ));
        let poor = CoinBalances::equal(seats.iter(), Coins::new(5)).unwrap();
        let opts = HighCardOptions { stake: STAKE };
        assert!(matches!(
            HighCard.new_hand(&opts, &seats, &poor),
            Err(RuleError::Coins(_))
        ));
        assert_eq!(
            HighCard.new_hand(&opts, &seats, &CoinBalances::default()),
            Err(RuleError::UnknownSeat(Seat(0)))
        );
    }

    #[test]
    fn legal_actions_follow_turn_and_fold_rule() {
        let (rules, mut s, _) = setup(3);
        let none = PrivateHand::new();
        use HighCardAction::{Fold, Show};
        assert_eq!(rules.legal_actions(&s, Seat(0), &none), [Show, Fold]);
        assert!(rules.legal_actions(&s, Seat(1), &none).is_empty());

        rules.apply(&mut s, Seat(0), &Fold).unwrap();
        rules.apply(&mut s, Seat(1), &Fold).unwrap();
        // Nobody has shown, so the last seat must show.
        assert_eq!(rules.legal_actions(&s, Seat(2), &none), [Show]);
        assert_eq!(
            rules.apply(&mut s, Seat(2), &Fold),
            Err(RuleError::IllegalAction("Fold".into()))
        );
    }

    #[test]
    fn full_hand_highest_card_wins_coins() {
        let (rules, mut s, mut coins) = setup(3);
        let total = coins.total();
        let mut effects = Vec::new();
        for seat in [Seat(0), Seat(1), Seat(2)] {
            let step = rules.apply(&mut s, seat, &HighCardAction::Show).unwrap();
            assert_eq!(step, [Effect::Reveal(vec![SlotId(seat.index().into())])]);
            let Effect::Reveal(slots) = &step[0] else {
                unreachable!()
            };
            effects = rules.on_reveal(&mut s, &reveal(slots)).unwrap();
        }
        // A♠ (seat 1) beats K♥ and 7♦.
        assert_eq!(
            effects,
            [
                Effect::MoveCoins {
                    from: Seat(0),
                    to: Seat(1),
                    amount: STAKE
                },
                Effect::MoveCoins {
                    from: Seat(2),
                    to: Seat(1),
                    amount: STAKE
                },
                Effect::HandOver { game_over: false },
            ]
        );
        for e in &effects {
            if let Effect::MoveCoins { from, to, amount } = *e {
                coins.transfer(from, to, amount).unwrap();
            }
        }
        assert_eq!(coins.get(Seat(1)), Some(Coins::new(120)));
        assert_eq!(coins.total(), total);
        assert_eq!(
            rules.apply(&mut s, Seat(0), &HighCardAction::Show),
            Err(RuleError::HandOver)
        );
    }

    #[test]
    fn apply_and_reveal_errors() {
        let (rules, mut s, _) = setup(2);
        assert_eq!(
            rules.apply(&mut s, Seat(1), &HighCardAction::Show),
            Err(RuleError::NotYourTurn(Seat(1)))
        );
        assert_eq!(
            rules.apply(&mut s, Seat(7), &HighCardAction::Show),
            Err(RuleError::UnknownSeat(Seat(7)))
        );
        assert_eq!(
            rules.on_reveal(&mut s, &reveal(&[SlotId(0)])),
            Err(RuleError::UnexpectedReveal)
        );
        rules.apply(&mut s, Seat(0), &HighCardAction::Show).unwrap();
        assert_eq!(
            rules.apply(&mut s, Seat(0), &HighCardAction::Show),
            Err(RuleError::NotYourTurn(Seat(0)))
        );
        assert_eq!(
            rules.on_reveal(&mut s, &reveal(&[SlotId(1)])),
            Err(RuleError::MissingCard(SlotId(0)))
        );
        assert_eq!(
            rules.on_reveal(&mut s, &reveal(&[SlotId(0), SlotId(1)])),
            Err(RuleError::UnexpectedReveal)
        );
    }

    #[test]
    fn view_shows_only_own_hidden_card() {
        let (rules, mut s, _) = setup(2);
        let king = Card::new(Rank::King, Suit::Hearts);
        let ace = Card::new(Rank::Ace, Suit::Spades);

        let v0 = rules.view(&s, Seat(0), &hand_of(&rules, &s, Seat(0)));
        let v1 = rules.view(&s, Seat(1), &hand_of(&rules, &s, Seat(1)));
        assert_eq!(v0.own_card, Some(king));
        assert_eq!(v1.own_card, Some(ace));
        assert!(v0.shown.is_empty() && v1.shown.is_empty());
        assert_eq!(v1.turn, Some(Seat(0)));
        // A seat's view never reveals another seat's hidden card, even if handed a wrong hand.
        let v1_with_foreign = rules.view(&s, Seat(1), &hand_of(&rules, &s, Seat(0)));
        assert_eq!(v1_with_foreign.own_card, None);

        rules.apply(&mut s, Seat(0), &HighCardAction::Show).unwrap();
        rules.on_reveal(&mut s, &reveal(&[SlotId(0)])).unwrap();
        let v1 = rules.view(&s, Seat(1), &hand_of(&rules, &s, Seat(1)));
        assert_eq!(v1.shown.get(&Seat(0)), Some(&king));
        assert_eq!(v1.turn, Some(Seat(1)));
    }

    #[test]
    fn plugin_requires_a_hand_and_valid_input() {
        let plugin = RulesPlugin::new(HighCard);
        assert_eq!(plugin.meta().id().as_str(), "high-card");
        assert!(matches!(
            plugin.create(&[0xff]),
            Err(RuleError::Decode("options"))
        ));
        let mut trailing = options_bytes();
        trailing.push(0);
        assert!(matches!(
            plugin.create(&trailing),
            Err(RuleError::Decode("options"))
        ));

        let mut game = plugin.create(&options_bytes()).unwrap();
        assert_eq!(game.deal_plan(), Err(RuleError::NoHand));
        assert_eq!(game.state(), Err(RuleError::NoHand));
        assert_eq!(
            game.apply(Seat(0), &action_bytes(HighCardAction::Show)),
            Err(RuleError::NoHand)
        );
        let one = SeatSet::first_n(1);
        let coins = CoinBalances::equal(one.iter(), Coins::new(100)).unwrap();
        assert!(matches!(
            game.new_hand(&one, &coins),
            Err(RuleError::Players(_))
        ));
    }

    #[test]
    fn plugin_plays_a_hand_through_bytes() {
        let registry: Vec<Box<dyn GamePlugin>> = vec![Box::new(RulesPlugin::new(HighCard))];
        let plugin = registry
            .iter()
            .find(|p| p.meta().id().as_str() == "high-card")
            .unwrap();
        let mut game = plugin.create(&options_bytes()).unwrap();
        let seats = SeatSet::first_n(2);
        let coins = CoinBalances::equal(seats.iter(), Coins::new(100)).unwrap();
        game.new_hand(&seats, &coins).unwrap();
        assert_eq!(game.deck(), Ok(DeckSpec::SINGLE));
        assert_eq!(game.deal_plan().unwrap().len(), 2);

        let own0: PrivateHand = [(SlotId(0), dealt(SlotId(0)))].into_iter().collect();
        let legal = game.legal_actions(Seat(0), &own0).unwrap();
        assert_eq!(
            legal,
            [
                action_bytes(HighCardAction::Show),
                action_bytes(HighCardAction::Fold)
            ]
        );

        // Failed steps leave the state untouched.
        let before = game.state().unwrap();
        assert_eq!(
            game.apply(Seat(1), &action_bytes(HighCardAction::Show)),
            Err(RuleError::NotYourTurn(Seat(1)))
        );
        assert_eq!(game.apply(Seat(0), &[9]), Err(RuleError::Decode("action")));
        assert_eq!(
            game.on_reveal(&reveal(&[SlotId(0)])),
            Err(RuleError::UnexpectedReveal)
        );
        assert_eq!(game.state().unwrap(), before);

        assert_eq!(
            game.apply(Seat(0), &legal[0]),
            Ok(vec![Effect::Reveal(vec![SlotId(0)])])
        );
        game.on_reveal(&reveal(&[SlotId(0)])).unwrap();
        let view: HighCardView =
            postcard::from_bytes(&game.view(Seat(1), &PrivateHand::new()).unwrap()).unwrap();
        assert_eq!(view.shown.get(&Seat(0)), Some(&dealt(SlotId(0))));
        assert_eq!(view.own_card, None);
        // An observer sees the shown card and no face-down one.
        let public: HighCardView =
            postcard::from_bytes(&game.public_view().unwrap().unwrap()).unwrap();
        assert_eq!(public, view);

        game.apply(Seat(1), &action_bytes(HighCardAction::Show))
            .unwrap();
        let effects = game.on_reveal(&reveal(&[SlotId(1)])).unwrap();
        assert_eq!(effects.last(), Some(&Effect::HandOver { game_over: false }));

        // State round-trips and is identical on a replaying peer.
        let state = game.state().unwrap();
        let mut replica = plugin.create(&options_bytes()).unwrap();
        replica.restore_state(&state).unwrap();
        assert_eq!(replica.state().unwrap(), state);
        assert_eq!(replica.restore_state(&[]), Err(RuleError::Decode("state")));
    }

    #[test]
    fn replay_is_deterministic() {
        let play = || {
            let mut game = RulesPlugin::new(HighCard).create(&options_bytes()).unwrap();
            let seats = SeatSet::first_n(3);
            let coins = CoinBalances::equal(seats.iter(), Coins::new(100)).unwrap();
            game.new_hand(&seats, &coins).unwrap();
            game.apply(Seat(0), &action_bytes(HighCardAction::Fold))
                .unwrap();
            game.apply(Seat(1), &action_bytes(HighCardAction::Show))
                .unwrap();
            game.on_reveal(&reveal(&[SlotId(1)])).unwrap();
            game.apply(Seat(2), &action_bytes(HighCardAction::Fold))
                .unwrap();
            game.state().unwrap()
        };
        assert_eq!(play(), play());
    }
}
