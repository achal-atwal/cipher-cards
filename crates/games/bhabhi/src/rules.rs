//! The Bhabhi rules ([`Bhabhi`]), its options, actions, state and per-seat view.

use std::collections::{BTreeMap, BTreeSet};

use cipher_cards_core::{
    Card, CoinBalances, DealStep, DeckSpec, Effect, GameId, GameMeta, GameRules, MetaError,
    PrivateHand, Rank, Revealed, RuleError, RuleSource, RulesPlugin, Seat, SeatSet, ShuffleRounds,
    SlotId, Suit, Transfer,
};
use serde::{Deserialize, Serialize};

/// The card that opens the game.
pub const OPENER: Card = Card::new(Rank::Ace, Suit::Spades);

/// What a player whose last card wins a clean trick does (pagat's variants; see
/// `docs/games/bhabhi.md`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LastCard {
    /// Draw one card at random from the waste pile (as it was before the trick just won)
    /// and lead it; the dealers pick it. With no such card, draw from the next player.
    #[default]
    Waste,
    /// Draw one face-down card, blind, from the next player who has cards, and lead it.
    DrawNext,
    /// Get away anyway while at least two other players are in; otherwise draw from the
    /// waste pile.
    GetAway,
}

/// Host options. Each one is a variant flagged in `docs/games/bhabhi.md`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BhabhiOptions {
    /// The rule for a last card that wins a clean trick.
    pub last_card: LastCard,
    /// Pagat's "taking cards": the leader may take the whole hand of the next player still
    /// in, who gets away ([`BhabhiAction::Take`]).
    pub take_hand: bool,
}

impl BhabhiOptions {
    /// Postcard encoding, as passed to [`GamePlugin::create`](cipher_cards_core::GamePlugin::create).
    pub fn to_bytes(&self) -> Result<Vec<u8>, RuleError> {
        postcard::to_allocvec(self).map_err(|_| RuleError::Encode("options"))
    }
}

/// A Bhabhi move. Each card is checked once it is face up.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum BhabhiAction {
    /// Play this card from your hand face up: the A♠ to open, a lead, or a follow (a card of
    /// another suit than the lead is a thulla).
    Play(SlotId),
    /// With the lead and no cards, draw this face-down card from the next player's hand; it
    /// is turned up as your lead.
    Draw(SlotId),
    /// With the lead, before leading (host option `take_hand`, at least three players in,
    /// once per trick): take every card of the next player still in, who gets away. The
    /// face-down cards are handed over privately; then you lead.
    Take,
}

impl BhabhiAction {
    /// Postcard encoding, as passed to [`GameInstance::apply`](cipher_cards_core::GameInstance::apply).
    pub fn to_bytes(&self) -> Result<Vec<u8>, RuleError> {
        postcard::to_allocvec(self).map_err(|_| RuleError::Encode("action"))
    }
}

/// One card played to a trick (public).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Played {
    /// Seat that played it (for a drawn lead, the seat that drew it).
    pub seat: Seat,
    /// Its deck slot.
    pub slot: SlotId,
    /// The card.
    pub card: Card,
}

/// How a trick ended (public).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrickEnd {
    /// The first trick: always to the waste pile.
    Opening,
    /// Everyone followed suit: to the waste pile.
    Discarded,
    /// `thulla` could not follow; `by`, with the highest card of the led suit, picked it up.
    PickedUp {
        /// Seat that picked the trick up.
        by: Seat,
        /// Seat that played the thulla.
        thulla: Seat,
    },
    /// `by` played a suit it had shown it lacked, and picked the trick up as a penalty.
    Revoke {
        /// Seat that revoked.
        by: Seat,
    },
}

/// The last finished trick (public).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrickResult {
    /// Its cards in play order.
    pub cards: Vec<Played>,
    /// How it ended.
    pub end: TrickEnd,
}

/// A whole hand taken before a trick (public).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Take {
    /// The leader, which took the cards.
    pub by: Seat,
    /// The player whose hand was taken; it got away.
    pub from: Seat,
    /// Cards taken.
    pub cards: u16,
    /// Tricks finished when it took them (a seat takes at most once before a trick).
    pub trick: u16,
}

/// What the game is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    /// The holder of the A♠ opens (no seat is named: only that player knows).
    Open,
    /// The seat to act leads any card.
    Lead,
    /// The seat to act follows suit, or plays a thulla.
    Follow,
    /// The seat to act has the lead and no cards: it draws from `from`'s hand.
    Draw {
        /// Seat it draws from.
        from: Seat,
    },
    /// Waiting for the dealer to turn a card up, or to pick one from the waste pile.
    Dealing,
    /// The game is over.
    Over,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    Open,
    Lead(Seat),
    Follow(Seat),
    Draw {
        seat: Seat,
        from: Seat,
    },
    /// Waiting for `slot`, played or drawn (from `from`) by `seat`, to be turned up.
    Reveal {
        seat: Seat,
        slot: SlotId,
        from: Option<Seat>,
    },
    /// Waiting for the dealers to pick `seat`'s lead from the waste pile.
    Pick {
        seat: Seat,
    },
    Over {
        loser: Seat,
    },
}

/// Public Bhabhi state. Which slots each seat holds is public; card values are known only
/// once played face up or picked up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BhabhiState {
    opts: BhabhiOptions,
    deck: DeckSpec,
    seats: SeatSet,
    held: BTreeMap<Seat, BTreeSet<SlotId>>,
    /// Cards in hands that everyone has seen (picked up, or a false opening).
    known: BTreeMap<SlotId, Card>,
    /// Suits each seat has shown it lacks (by a thulla) since it last picked up.
    voids: BTreeMap<Seat, BTreeSet<Suit>>,
    trick: Vec<Played>,
    /// The current trick's lead was drawn from another hand.
    drawn: bool,
    waste: BTreeMap<SlotId, Card>,
    /// Seats that got away, in order.
    away: Vec<Seat>,
    tricks: u16,
    last_trick: Option<TrickResult>,
    last_take: Option<Take>,
    phase: Phase,
}

/// What one seat sees.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BhabhiView {
    /// The seat's own cards (dealt to it, or picked up).
    pub hand: BTreeMap<SlotId, Card>,
    /// Cards held by each seat.
    pub hand_sizes: BTreeMap<Seat, u16>,
    /// Cards in each seat's hand that everyone has seen (picked up from a trick).
    pub known_held: BTreeMap<Seat, BTreeMap<SlotId, Card>>,
    /// The current trick in play order.
    pub trick: Vec<Played>,
    /// The led suit, once a trick is led.
    pub led: Option<Suit>,
    /// Seat of the highest card of the led suit so far.
    pub highest: Option<Seat>,
    /// The current trick's lead was drawn from another hand.
    pub drawn_lead: bool,
    /// Whether this is the first trick (spades must be followed but nothing stops it).
    pub opening: bool,
    /// Suits each seat has shown it lacks since it last picked up.
    pub voids: BTreeMap<Seat, BTreeSet<Suit>>,
    /// Seat to act, if one is named.
    pub turn: Option<Seat>,
    /// What the game waits for.
    pub step: Step,
    /// Cards in the waste pile (out of play).
    pub waste: u16,
    /// Seats that got away, in order.
    pub away: Vec<Seat>,
    /// Tricks finished.
    pub tricks: u16,
    /// The last finished trick.
    pub last_trick: Option<TrickResult>,
    /// The last whole hand taken.
    pub last_take: Option<Take>,
    /// The last player holding cards, once the game is over.
    pub loser: Option<Seat>,
}

/// The Bhabhi rules (id `bhabhi`, 3–10 players, no coins, one 52-card pack).
#[derive(Clone, Copy, Debug, Default)]
pub struct Bhabhi;

impl Bhabhi {
    /// The rules wrapped as a [`GamePlugin`](cipher_cards_core::GamePlugin).
    pub fn plugin() -> RulesPlugin<Bhabhi> {
        RulesPlugin::new(Bhabhi)
    }

    /// Published rules this implementation follows (also in `docs/games/bhabhi.md`).
    pub fn sources() -> Result<Vec<RuleSource>, MetaError> {
        Ok(vec![
            RuleSource::new(
                "pagat.com: Getaway",
                "https://www.pagat.com/inflation/getaway.html",
                "Base rules: the A of spades opens and the first trick always goes to the \
                 waste pile; follow suit, a thulla (tochoo) stops the trick and the highest \
                 card of the led suit picks it up, clean tricks go to the waste pile; getting \
                 away, the last card that wins a clean trick, the two-player rules. \
                 Variants: two packs, drawing from the next player's hand, getting away with \
                 the power. Taking the next player's cards before a trick. Notes that the \
                 name Bhabhi is offensive.",
            )?,
            RuleSource::new(
                "Thulaa: How to play Bhabhi",
                "https://thulaa.com/how-to-play",
                "Confirms the main rules; lists the last-card variants (get away anyway, \
                 draw from the waste pile or from the next player) and two decks for seven \
                 or more players; prefers a neutral word for the loser.",
            )?,
            RuleSource::new(
                "chai.games Khel Kitab: Bhabhi / Get Away",
                "https://chai.games/khel-kitab/bhabhi",
                "Confirms the opening trick, the stopping thulla and the last-card draw; its \
                 house rules list drawing from another player's hand, getting away while \
                 three or more remain, and taking the next player's hand.",
            )?,
        ])
    }
}

impl BhabhiState {
    fn hand(&self, seat: Seat) -> impl Iterator<Item = SlotId> + '_ {
        self.held.get(&seat).into_iter().flatten().copied()
    }

    fn hand_len(&self, seat: Seat) -> usize {
        self.held.get(&seat).map_or(0, BTreeSet::len)
    }

    fn in_game(&self, seat: Seat) -> bool {
        self.seats.contains(seat) && !self.away.contains(&seat)
    }

    /// Seats still in the game, in seat order.
    fn active(&self) -> Vec<Seat> {
        self.seats.iter().filter(|&s| self.in_game(s)).collect()
    }

    /// The next seat after `after` still in the game.
    fn next_in(&self, after: Seat) -> Option<Seat> {
        let start = self.seats.next_after(after)?;
        self.seats
            .turn_order_from(start)
            .find(|&s| s != after && self.in_game(s))
    }

    fn opening(&self) -> bool {
        self.tricks == 0
    }

    /// The seat to play next to the current trick, or `None` once everyone in has played.
    fn next_follower(&self) -> Option<Seat> {
        let leader = self.trick.first()?.seat;
        self.seats
            .turn_order_from(leader)
            .filter(|&s| self.in_game(s))
            .nth(self.trick.len())
    }

    /// The player of the highest card of the led suit (the first of equal cards).
    fn highest(&self) -> Option<Seat> {
        let led = self.trick.first()?.card.suit;
        let mut best: Option<&Played> = None;
        for p in self.trick.iter().filter(|p| p.card.suit == led) {
            if best.is_none_or(|b| p.card.rank.value() > b.card.rank.value()) {
                best = Some(p);
            }
        }
        best.map(|p| p.seat)
    }

    /// A card's face, for the seat holding `slot`, if known.
    fn known_card(&self, slot: SlotId, own: &PrivateHand) -> Option<Card> {
        own.get(slot).or_else(|| self.known.get(&slot).copied())
    }

    /// The slots a draw from `from` may take: the ones nobody has seen, if any.
    fn drawable(&self, from: Seat) -> Vec<SlotId> {
        let unknown: Vec<SlotId> = self
            .hand(from)
            .filter(|slot| !self.known.contains_key(slot))
            .collect();
        if unknown.is_empty() {
            self.hand(from).collect()
        } else {
            unknown
        }
    }

    /// The waste pile a last card draws from: everything but the trick just won.
    fn pickable(&self) -> Vec<SlotId> {
        let just_won: BTreeSet<SlotId> = self
            .last_trick
            .iter()
            .flat_map(|t| t.cards.iter().map(|p| p.slot))
            .collect();
        self.waste
            .keys()
            .filter(|slot| !just_won.contains(slot))
            .copied()
            .collect()
    }

    /// `seat` may take the next player's hand now: the option is on, it has the lead before
    /// leading, at least three players are in (with two, taking would lose at once), and it
    /// has not taken before this trick.
    fn may_take(&self, seat: Seat) -> bool {
        self.opts.take_hand
            && self.phase == Phase::Lead(seat)
            && self.active().len() >= 3
            && self
                .last_take
                .is_none_or(|t| t.by != seat || t.trick != self.tricks)
    }

    /// `seat` takes every card of the next player still in, which gets away. Cards nobody
    /// has seen are handed over face down; picked-up ones are public and just change hands.
    fn take(&mut self, seat: Seat) -> Result<Vec<Effect>, RuleError> {
        if !self.may_take(seat) {
            return illegal("you may not take a hand now");
        }
        let Some(from) = self.next_in(seat) else {
            return illegal("nobody to take from");
        };
        let slots: Vec<SlotId> = self.hand(from).collect();
        self.held.insert(from, BTreeSet::new());
        self.held
            .entry(seat)
            .or_default()
            .extend(slots.iter().copied());
        self.away.push(from);
        // The taken cards are hidden, so the taker may now hold any suit it showed it lacked.
        self.voids.remove(&seat);
        self.voids.remove(&from);
        self.last_take = Some(Take {
            by: seat,
            from,
            cards: u16::try_from(slots.len()).unwrap_or(u16::MAX),
            trick: self.tricks,
        });
        let moves: Vec<Transfer> = slots
            .into_iter()
            .filter(|slot| !self.known.contains_key(slot))
            .map(|slot| Transfer::new(slot, from, seat))
            .collect();
        Ok(if moves.is_empty() {
            Vec::new()
        } else {
            vec![Effect::Transfer(moves)]
        })
    }

    /// Ends the game: everyone still in but `loser` got away.
    fn over(&mut self, loser: Seat) -> Vec<Effect> {
        for s in self.active() {
            if s != loser {
                self.away.push(s);
            }
        }
        self.phase = Phase::Over { loser };
        vec![Effect::HandOver { game_over: true }]
    }

    /// Ends the current trick with `end`; `cards` leave the table to `pile_to` (a seat's
    /// hand, or the waste pile for `None`).
    fn close_trick(&mut self, end: TrickEnd, pile_to: Option<Seat>) {
        let cards = std::mem::take(&mut self.trick);
        match pile_to {
            Some(seat) => {
                let voids = self.voids.entry(seat).or_default();
                for p in &cards {
                    voids.remove(&p.card.suit);
                }
                self.held
                    .entry(seat)
                    .or_default()
                    .extend(cards.iter().map(|p| p.slot));
                self.known.extend(cards.iter().map(|p| (p.slot, p.card)));
            }
            None => self.waste.extend(cards.iter().map(|p| (p.slot, p.card))),
        }
        self.drawn = false;
        self.tricks = self.tricks.saturating_add(1);
        self.last_trick = Some(TrickResult { cards, end });
    }

    /// After a trick: empty hands get away, then `leader` leads, draws or gets away.
    fn settle(&mut self, leader: Seat) -> Vec<Effect> {
        for s in self.active() {
            if s != leader && self.hand_len(s) == 0 {
                self.away.push(s);
            }
        }
        let others: Vec<Seat> = self.active().into_iter().filter(|&s| s != leader).collect();
        if others.is_empty() {
            return self.over(leader);
        }
        if self.hand_len(leader) > 0 {
            self.phase = Phase::Lead(leader);
            return Vec::new();
        }
        if self.opts.last_card == LastCard::GetAway && others.len() >= 2 {
            self.away.push(leader);
            if let Some(next) = self.next_in(leader) {
                self.phase = Phase::Lead(next);
            }
            return Vec::new();
        }
        let pile = self.pickable();
        if self.opts.last_card != LastCard::DrawNext && !pile.is_empty() {
            self.phase = Phase::Pick { seat: leader };
            return vec![Effect::Pick(pile)];
        }
        match self.next_in(leader) {
            Some(from) => self.phase = Phase::Draw { seat: leader, from },
            None => return self.over(leader),
        }
        Vec::new()
    }

    /// Plays `card` (at `slot`) by `seat`, taken from `from`'s hand for a drawn lead.
    fn played(&mut self, seat: Seat, slot: SlotId, card: Card, from: Option<Seat>) -> Vec<Effect> {
        let holder = from.unwrap_or(seat);
        if let Some(h) = self.held.get_mut(&holder) {
            h.remove(&slot);
        }
        self.known.remove(&slot);
        let p = Played { seat, slot, card };

        if let Some(from) = from {
            if self.hand_len(from) == 0 {
                self.away.push(from);
            }
            return self.drawn_lead(p);
        }

        if self.opening() && self.trick.is_empty() {
            if card != OPENER {
                // A false opening: the card is shown and stays in the hand.
                self.held.entry(seat).or_default().insert(slot);
                self.known.insert(slot, card);
                self.phase = Phase::Open;
                return Vec::new();
            }
            self.trick = vec![p];
            return self.next_or(|s| s.end_opening());
        }

        if self
            .voids
            .get(&seat)
            .is_some_and(|v| v.contains(&card.suit))
        {
            self.trick.push(p);
            self.close_trick(TrickEnd::Revoke { by: seat }, Some(seat));
            return self.settle(seat);
        }

        let Some(led) = self.trick.first().map(|l| l.card.suit) else {
            self.trick = vec![p];
            self.drawn = false;
            return self.next_or(|s| s.end_clean());
        };
        self.trick.push(p);
        if card.suit == led {
            if self.opening() {
                return self.next_or(|s| s.end_opening());
            }
            return self.next_or(|s| s.end_clean());
        }
        self.voids.entry(seat).or_default().insert(led);
        if self.opening() {
            return self.next_or(|s| s.end_opening());
        }
        self.end_thulla(seat)
    }

    /// Leads `p`, drawn from another hand or the waste pile.
    fn drawn_lead(&mut self, p: Played) -> Vec<Effect> {
        self.trick = vec![p];
        self.drawn = true;
        match self.next_follower() {
            Some(next) if next != p.seat => {
                self.phase = Phase::Follow(next);
                Vec::new()
            }
            _ => self.over(p.seat),
        }
    }

    /// The next follower's turn, or `end` once everyone in has played.
    fn next_or(&mut self, end: impl FnOnce(&mut Self) -> Vec<Effect>) -> Vec<Effect> {
        match self.next_follower() {
            Some(next) => {
                self.phase = Phase::Follow(next);
                Vec::new()
            }
            None => end(self),
        }
    }

    fn end_opening(&mut self) -> Vec<Effect> {
        let opener = self.trick.first().map_or(Seat(0), |p| p.seat);
        self.close_trick(TrickEnd::Opening, None);
        self.settle(opener)
    }

    fn end_clean(&mut self) -> Vec<Effect> {
        let winner = self.highest().unwrap_or(Seat(0));
        self.close_trick(TrickEnd::Discarded, None);
        self.settle(winner)
    }

    fn end_thulla(&mut self, thulla: Seat) -> Vec<Effect> {
        let by = self.highest().unwrap_or(thulla);
        let lost = self.drawn && self.active().len() == 2;
        self.close_trick(TrickEnd::PickedUp { by, thulla }, Some(by));
        if lost {
            // Pagat's two-player rule: the other player could always avoid the lead.
            return self.over(by);
        }
        self.settle(by)
    }
}

fn illegal<T>(why: &str) -> Result<T, RuleError> {
    Err(RuleError::IllegalAction(why.into()))
}

impl GameRules for Bhabhi {
    type State = BhabhiState;
    type Action = BhabhiAction;
    type View = BhabhiView;
    type Options = BhabhiOptions;

    fn meta(&self) -> GameMeta {
        let meta = GameId::new("bhabhi").and_then(|id| {
            // No coins ride on hidden cards, so the 40-round floor is enough by default, and
            // the whole deck is dealt at once to up to ten seats, the slowest deal there is.
            Ok(GameMeta::new(id, "Bhabhi", 3, 10, false, DeckSpec::SINGLE)?
                .with_sources(Bhabhi::sources()?)
                .with_shuffle_rounds(ShuffleRounds::MIN))
        });
        match meta {
            Ok(meta) => meta,
            Err(err) => unreachable!("constant Bhabhi meta is valid: {err}"),
        }
    }

    fn new_hand(
        &self,
        opts: &BhabhiOptions,
        seats: &SeatSet,
        _coins: &CoinBalances,
    ) -> Result<BhabhiState, RuleError> {
        let deck = DeckSpec::SINGLE;
        let order: Vec<Seat> = seats.iter().collect();
        if order.len() < 2 {
            return Err(RuleError::InvalidOptions(
                "Bhabhi needs at least 2 players".into(),
            ));
        }
        let mut held: BTreeMap<Seat, BTreeSet<SlotId>> =
            order.iter().map(|&s| (s, BTreeSet::new())).collect();
        for (slot, seat) in deck.slots().zip(order.iter().cycle()) {
            held.entry(*seat).or_default().insert(slot);
        }
        Ok(BhabhiState {
            opts: *opts,
            deck,
            seats: seats.clone(),
            held,
            known: BTreeMap::new(),
            voids: BTreeMap::new(),
            trick: Vec::new(),
            drawn: false,
            waste: BTreeMap::new(),
            away: Vec::new(),
            tricks: 0,
            last_trick: None,
            last_take: None,
            phase: Phase::Open,
        })
    }

    fn deck(&self, s: &BhabhiState) -> DeckSpec {
        s.deck
    }

    fn deal_plan(&self, s: &BhabhiState) -> Vec<DealStep> {
        let mut steps: Vec<DealStep> = s
            .held
            .iter()
            .flat_map(|(&seat, slots)| slots.iter().map(move |&slot| DealStep::private(slot, seat)))
            .collect();
        steps.sort_by_key(|step| step.slot);
        steps
    }

    fn legal_actions(&self, s: &BhabhiState, seat: Seat, own: &PrivateHand) -> Vec<BhabhiAction> {
        match s.phase {
            Phase::Open => s
                .hand(seat)
                .filter(|&slot| s.known_card(slot, own) == Some(OPENER))
                .take(1)
                .map(BhabhiAction::Play)
                .collect(),
            Phase::Lead(lead) if lead == seat => {
                let mut actions: Vec<BhabhiAction> = s.hand(seat).map(BhabhiAction::Play).collect();
                if s.may_take(seat) {
                    actions.push(BhabhiAction::Take);
                }
                actions
            }
            Phase::Follow(turn) if turn == seat => {
                let led = s.trick.first().map(|p| p.card.suit);
                let follow: Vec<SlotId> = s
                    .hand(seat)
                    .filter(|&slot| s.known_card(slot, own).map(|c| c.suit) == led)
                    .collect();
                let slots = if follow.is_empty() {
                    s.hand(seat).collect()
                } else {
                    follow
                };
                slots.into_iter().map(BhabhiAction::Play).collect()
            }
            Phase::Draw { seat: d, from } if d == seat => s
                .drawable(from)
                .into_iter()
                .map(BhabhiAction::Draw)
                .collect(),
            _ => Vec::new(),
        }
    }

    fn apply(
        &self,
        s: &mut BhabhiState,
        seat: Seat,
        a: &BhabhiAction,
    ) -> Result<Vec<Effect>, RuleError> {
        if !s.seats.contains(seat) {
            return Err(RuleError::UnknownSeat(seat));
        }
        let (slot, from) = match (s.phase, a) {
            (Phase::Over { .. }, _) => return Err(RuleError::HandOver),
            (Phase::Reveal { .. } | Phase::Pick { .. }, _) => {
                return illegal("waiting for the dealer")
            }
            (Phase::Lead(turn) | Phase::Follow(turn), _) if turn != seat => {
                return Err(RuleError::NotYourTurn(seat))
            }
            (Phase::Draw { seat: d, .. }, _) if d != seat => {
                return Err(RuleError::NotYourTurn(seat))
            }
            (Phase::Open | Phase::Lead(_) | Phase::Follow(_), BhabhiAction::Play(slot)) => {
                if !s.hand(seat).any(|h| h == *slot) {
                    return illegal("play a card from your hand");
                }
                if s.phase == Phase::Open && s.known.get(slot).is_some_and(|&c| c != OPENER) {
                    return illegal("open with the A of spades");
                }
                (*slot, None)
            }
            (_, BhabhiAction::Take) => return s.take(seat),
            (Phase::Draw { from, .. }, BhabhiAction::Draw(slot)) => {
                if !s.drawable(from).contains(slot) {
                    return illegal("draw a face-down card from the next player's hand");
                }
                (*slot, Some(from))
            }
            _ => return illegal(&format!("{a:?} is not possible now")),
        };
        if let Some(&card) = s.known.get(&slot) {
            return Ok(s.played(seat, slot, card, from));
        }
        s.phase = Phase::Reveal { seat, slot, from };
        Ok(vec![Effect::Reveal(vec![slot])])
    }

    fn on_reveal(&self, s: &mut BhabhiState, cards: &Revealed) -> Result<Vec<Effect>, RuleError> {
        if let Phase::Pick { seat } = s.phase {
            let mut picked = cards.iter();
            let (Some((slot, card)), None) = (picked.next(), picked.next()) else {
                return Err(RuleError::UnexpectedReveal);
            };
            if !s.pickable().contains(&slot) || s.waste.get(&slot) != Some(&card) {
                return Err(RuleError::UnexpectedReveal);
            }
            s.waste.remove(&slot);
            return Ok(s.drawn_lead(Played { seat, slot, card }));
        }
        let Phase::Reveal { seat, slot, from } = s.phase else {
            return Err(RuleError::UnexpectedReveal);
        };
        let card = cards.get(slot).ok_or(RuleError::MissingCard(slot))?;
        if cards.len() != 1 {
            return Err(RuleError::UnexpectedReveal);
        }
        Ok(s.played(seat, slot, card, from))
    }

    fn view(&self, s: &BhabhiState, seat: Seat, own: &PrivateHand) -> BhabhiView {
        look(s, Some(seat), own)
    }

    fn public_view(&self, s: &BhabhiState) -> Option<BhabhiView> {
        Some(look(s, None, &PrivateHand::new()))
    }
}

/// What `seat` sees with its private cards `own`, or, for `None`, what an observer without
/// a seat sees: the same public state with no hand.
fn look(s: &BhabhiState, seat: Option<Seat>, own: &PrivateHand) -> BhabhiView {
    let size = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    let (turn, step) = match s.phase {
        Phase::Open => (None, Step::Open),
        Phase::Lead(t) => (Some(t), Step::Lead),
        Phase::Follow(t) => (Some(t), Step::Follow),
        Phase::Draw { seat, from } => (Some(seat), Step::Draw { from }),
        Phase::Reveal { .. } | Phase::Pick { .. } => (None, Step::Dealing),
        Phase::Over { .. } => (None, Step::Over),
    };
    BhabhiView {
        hand: seat
            .into_iter()
            .flat_map(|seat| s.hand(seat))
            .filter_map(|slot| s.known_card(slot, own).map(|card| (slot, card)))
            .collect(),
        hand_sizes: s.held.iter().map(|(&st, h)| (st, size(h.len()))).collect(),
        known_held: s
            .held
            .iter()
            .map(|(&st, h)| {
                let known = h
                    .iter()
                    .filter_map(|slot| s.known.get(slot).map(|&c| (*slot, c)))
                    .collect();
                (st, known)
            })
            .collect(),
        trick: s.trick.clone(),
        led: s.trick.first().map(|p| p.card.suit),
        highest: s.highest(),
        drawn_lead: s.drawn,
        opening: s.opening(),
        voids: s
            .voids
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(&st, v)| (st, v.clone()))
            .collect(),
        turn,
        step,
        waste: size(s.waste.len()),
        away: s.away.clone(),
        tricks: s.tricks,
        last_trick: s.last_trick.clone(),
        last_take: s.last_take,
        loser: match s.phase {
            Phase::Over { loser } => Some(loser),
            _ => None,
        },
    }
}

#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;
