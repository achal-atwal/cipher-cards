//! The Seep rules ([`Seep`]), its options, actions, state and per-seat view.

use std::collections::{BTreeMap, BTreeSet};

use cipher_cards_core::{
    Card, CoinBalances, DealStep, DeckSpec, Effect, GameId, GameMeta, GameRules, MetaError,
    PrivateHand, Revealed, RuleError, RuleSource, RulesPlugin, Seat, SeatSet, ShuffleRounds,
    SlotId,
};
use serde::{Deserialize, Serialize};

use crate::floor::{is_maximal, packings, partitions, Floor, House, Loose, Mask, HOUSE_VALUES};
use crate::score::{
    capture_value, score_deal, DealResult, MatchRules, Scoring, SeepMatch, Sweep, Team,
};

/// Cards the bidder sees before bidding, and cards first put on the floor.
const FIRST: u16 = 4;
/// Cards dealt to a seat in one go.
const PACKET: u16 = 4;
/// Plays in a deal: every card except the four first floor cards.
pub const PLAYS: u8 = 48;
/// With two players, plays before the second hands are dealt.
const HALF: u8 = 24;

/// Host options (requirements §4: target score). Each one is a variant flagged in
/// `docs/games/seep.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeepOptions {
    /// Lead that wins a baazi (pagat: 100). 1 to 1000.
    pub target_lead: u16,
    /// A side scoring fewer than 9 points in a deal loses a baazi at once (pagat).
    pub minimum_points: bool,
    /// Card and first-sweep scoring.
    pub scoring: Scoring,
    /// At most two houses on the floor at once (pagat's "Limited houses" variant).
    pub limited_houses: bool,
    /// Baazis a side must win to end the game. 1 to 20.
    pub baazis: u8,
}

impl Default for SeepOptions {
    fn default() -> Self {
        SeepOptions {
            target_lead: 100,
            minimum_points: true,
            scoring: Scoring::Standard,
            limited_houses: false,
            baazis: 1,
        }
    }
}

impl SeepOptions {
    /// Postcard encoding, as passed to [`GamePlugin::create`](cipher_cards_core::GamePlugin::create).
    pub fn to_bytes(&self) -> Result<Vec<u8>, RuleError> {
        postcard::to_allocvec(self).map_err(|_| RuleError::Encode("options"))
    }

    /// The match rules these options set.
    pub fn match_rules(&self) -> MatchRules {
        MatchRules {
            target_lead: self.target_lead,
            minimum_points: self.minimum_points,
        }
    }

    fn check(&self) -> Result<(), RuleError> {
        if !(1..=1000).contains(&self.target_lead) {
            return Err(RuleError::InvalidOptions(format!(
                "target lead must be 1 to 1000, got {}",
                self.target_lead
            )));
        }
        if !(1..=20).contains(&self.baazis) {
            return Err(RuleError::InvalidOptions(format!(
                "baazis to win must be 1 to 20, got {}",
                self.baazis
            )));
        }
        Ok(())
    }
}

/// How the played card starts a house.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Base {
    /// Together with these loose cards (none when the card itself is the house value).
    Loose(BTreeSet<SlotId>),
    /// Added to the ordinary house of this value, breaking it into a higher one.
    Break(u8),
}

/// A Seep move.
///
/// A turn takes two actions: [`Play`](SeepAction::Play) puts a card face up, then the same
/// seat says what it does with [`Capture`](SeepAction::Capture),
/// [`Build`](SeepAction::Build) or [`Throw`](SeepAction::Throw), checked against the now
/// public card.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SeepAction {
    /// The bidder bids for a house of this value (9 to 13), holding a card of it.
    Bid(u8),
    /// The bidder holds no card above 8: show the four cards and redeal.
    ThrowIn,
    /// Play this card face up.
    Play(SlotId),
    /// Pick up with the played card: these loose cards (whole sets adding up to its value,
    /// as many as fit) and the house of its value, if there is one.
    Capture {
        /// Loose cards taken.
        loose: BTreeSet<SlotId>,
    },
    /// Make, break into, cement or add to the house of `value`.
    Build {
        /// House value, 9 to 13.
        value: u8,
        /// How the played card makes one copy of the value.
        base: Base,
        /// Further loose cards making whole sets of the value, added to the house.
        extra: BTreeSet<SlotId>,
    },
    /// Leave the played card on the floor as a loose card (only when it captures nothing).
    Throw,
}

impl SeepAction {
    /// Postcard encoding, as passed to [`GameInstance::apply`](cipher_cards_core::GameInstance::apply).
    pub fn to_bytes(&self) -> Result<Vec<u8>, RuleError> {
        postcard::to_allocvec(self).map_err(|_| RuleError::Encode("action"))
    }
}

/// The most recent play (public).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastMove {
    /// Seat that played.
    pub seat: Seat,
    /// Card played.
    pub card: Card,
    /// What it did with it.
    pub action: SeepAction,
    /// Cards picked up, the played card included (empty unless a capture).
    pub captured: BTreeMap<SlotId, Card>,
    /// Sweep bonus scored, if the capture cleared the floor.
    pub sweep: Option<u16>,
}

/// What the seat to act is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    /// The bidder bids or throws in.
    Bid,
    /// A seat plays a card face up.
    Play,
    /// The seat says what the played card does.
    Resolve {
        /// The played card's slot.
        slot: SlotId,
        /// The played card.
        card: Card,
    },
    /// Waiting for the dealer.
    Dealing,
    /// The bidder could not bid: the deal is void and the cards are shuffled again.
    Redeal,
    /// The deal is over.
    Over,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    Bid,
    /// Waiting for the bidder's thrown-in cards.
    ThrowIn,
    /// Waiting for the floor to be turned up.
    Floor,
    Turn(Seat),
    /// Waiting for the played card.
    Card {
        seat: Seat,
        slot: SlotId,
    },
    Resolve {
        seat: Seat,
        slot: SlotId,
        card: Card,
    },
    Redeal,
    Over,
}

/// A checked move, in terms of the floor it was checked against.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    Capture {
        loose: Mask,
        house: bool,
    },
    Build {
        value: u8,
        base: Mask,
        broken: Option<u8>,
        extra: Mask,
        owners: SeatSet,
        cemented: bool,
    },
    Throw,
}

/// Public Seep deal state. Which slots each seat holds is public; card values are known
/// only once played face up, turned up on the floor or shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeepState {
    opts: SeepOptions,
    seats: SeatSet,
    /// Seat order; sides are fixed by position in it.
    order: Vec<Seat>,
    /// The match before this deal; its dealer deals this one.
    start: SeepMatch,
    /// The match's most recent scored deal before this one.
    last_deal: Option<DealResult>,
    dealer: Seat,
    bidder: Seat,
    held: BTreeMap<Seat, BTreeSet<SlotId>>,
    shown: BTreeMap<SlotId, Card>,
    bid: Option<u8>,
    floor: Floor,
    captured: [BTreeMap<SlotId, Card>; 2],
    sweeps: [Vec<Sweep>; 2],
    last_capture: Option<Seat>,
    last_move: Option<LastMove>,
    plays: u8,
    next_slot: u16,
    phase: Phase,
    result: Option<DealResult>,
}

/// What one seat sees.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeepView {
    /// Seats in play order, starting with the bidder.
    pub order: Vec<Seat>,
    /// The match before this deal: running lead, baazis won and this deal's dealer.
    pub score: SeepMatch,
    /// The match's most recent scored deal before this one, to show while this one starts.
    pub last_deal: Option<DealResult>,
    /// The seats of each side, by [`Team::index`].
    pub teams: [Vec<Seat>; 2],
    /// The viewer's side, if it is seated.
    pub team: Option<Team>,
    /// Seat that dealt.
    pub dealer: Seat,
    /// Seat that bids and plays first.
    pub bidder: Seat,
    /// The bid, once made.
    pub bid: Option<u8>,
    /// The viewer's own cards.
    pub hand: BTreeMap<SlotId, Card>,
    /// Cards held by each seat.
    pub hand_sizes: BTreeMap<Seat, u16>,
    /// The bidder's cards, if it threw in while holding a card above 8 (then it must bid).
    pub shown: BTreeMap<SlotId, Card>,
    /// The table.
    pub floor: Floor,
    /// Cards each side has captured so far (face down; counts only).
    pub captured: [u16; 2],
    /// Sweeps so far by side.
    pub sweeps: [Vec<Sweep>; 2],
    /// Seat that captured last (takes the loose cards left at the end).
    pub last_capture: Option<Seat>,
    /// The most recent play.
    pub last_move: Option<LastMove>,
    /// Seat to act, if any.
    pub turn: Option<Seat>,
    /// What that seat is doing.
    pub step: Step,
    /// Plays made so far, out of [`PLAYS`].
    pub plays: u8,
    /// The score, once the deal is over.
    pub result: Option<DealResult>,
}

/// The Seep rules (id `seep`, 2 or 4 players, no coins, 52 cards).
#[derive(Clone, Copy, Debug, Default)]
pub struct Seep;

impl Seep {
    /// The rules wrapped as a [`GamePlugin`](cipher_cards_core::GamePlugin).
    pub fn plugin() -> RulesPlugin<Seep> {
        RulesPlugin::new(Seep)
    }

    /// Published rules this implementation follows (also in `docs/games/seep.md`).
    pub fn sources() -> Result<Vec<RuleSource>, MetaError> {
        Ok(vec![
            RuleSource::new(
                "pagat.com: Seep",
                "https://www.pagat.com/fishing/seep.html",
                "Base rules (the 100-point northern Indian game): four players in fixed \
                 partnerships, the bid of 9 to 13 from the first four cards with a redeal \
                 when no card is above 8, building, breaking and cementing houses and \
                 their owners, compulsory captures of every matching set, sweeps (50, 25 \
                 on the first play, 0 on the last), card points (spades, aces, 10 of \
                 diamonds: 100), the 9-point minimum, the 100-point baazi and dealer \
                 rotation. Variants: the two-player game, limited houses, and the \
                 scoring variation (10 of diamonds 2, 4 for the card majority).",
            )?,
            RuleSource::new(
                "Seep Station: Seep card game rules",
                "https://seepstation.com/rules",
                "Confirms the 100-point rules (it follows pagat) and that captures are \
                 compulsory and maximal; counts the 9-point minimum in card points only; \
                 describes the two-player game as two hands of twelve each with the \
                 floor carried across.",
            )?,
            RuleSource::new(
                "GameRules.com: Seep",
                "https://gamerules.com/rules/seep-card-game/",
                "Restates the same deal, bid, houses, sweep values and scoring, and the \
                 9-point minimum.",
            )?,
        ])
    }
}

impl SeepState {
    fn team(&self, seat: Seat) -> Team {
        Team::of_position(self.order.iter().position(|&s| s == seat).unwrap_or(0))
    }

    fn hand(&self, seat: Seat) -> impl Iterator<Item = SlotId> + '_ {
        self.held.get(&seat).into_iter().flatten().copied()
    }

    /// Seats in play order, starting with the bidder.
    fn play_order(&self) -> Vec<Seat> {
        let at = self
            .order
            .iter()
            .position(|&s| s == self.bidder)
            .unwrap_or(0);
        let mut order = self.order.clone();
        order.rotate_left(at);
        order
    }

    /// Deals `rounds` packets of four to every seat in play order from the bidder, skipping
    /// the bidder's first packet if `bidder_has_one`.
    fn deal_rounds(&mut self, rounds: u16, bidder_has_one: bool) -> Vec<DealStep> {
        let mut steps = Vec::new();
        let order = self.play_order();
        for round in 0..rounds {
            for &seat in &order {
                if bidder_has_one && round == 0 && seat == self.bidder {
                    continue;
                }
                for slot in (self.next_slot..self.next_slot + PACKET).map(SlotId) {
                    self.held.entry(seat).or_default().insert(slot);
                    steps.push(DealStep::private(slot, seat));
                }
                self.next_slot += PACKET;
            }
        }
        steps
    }

    /// The values of `seat`'s known cards other than `except`.
    fn kept(&self, seat: Seat, own: &PrivateHand, except: Option<SlotId>) -> BTreeSet<u8> {
        self.hand(seat)
            .filter(|&slot| Some(slot) != except)
            .filter_map(|slot| own.get(slot).or_else(|| self.shown.get(&slot).copied()))
            .map(capture_value)
            .collect()
    }

    /// Checks what `seat` does with the played `card`, against public information only.
    fn validate(&self, seat: Seat, card: Card, action: &SeepAction) -> Result<Outcome, RuleError> {
        let cv = capture_value(card);
        let loose = Loose::new(&self.floor);
        let first_bid = if self.plays == 0 { self.bid } else { None };
        match action {
            SeepAction::Capture { loose: taken } => {
                if first_bid.is_some_and(|bid| bid != cv) {
                    return illegal("the first play must use the bid value");
                }
                let mask = loose_mask(&loose, taken)?;
                let groups = loose.groups(loose.all(), cv);
                if !partitions(&groups, mask) {
                    return illegal("captured cards must make sets of the played card's value");
                }
                if !is_maximal(&groups, mask) {
                    return illegal("a capture takes every set the card can take");
                }
                let house = self.floor.houses.contains_key(&cv);
                if mask == 0 && !house {
                    return illegal("nothing to capture");
                }
                Ok(Outcome::Capture { loose: mask, house })
            }
            SeepAction::Throw => {
                if first_bid.is_some_and(|bid| bid != cv) {
                    return illegal("the first play must use the bid value");
                }
                if self.floor.houses.contains_key(&cv) || !loose.groups(loose.all(), cv).is_empty()
                {
                    return illegal("a card that can capture must capture");
                }
                Ok(Outcome::Throw)
            }
            SeepAction::Build { value, base, extra } => {
                if first_bid.is_some_and(|bid| bid != *value) {
                    return illegal("the first house must be of the bid value");
                }
                self.validate_build(seat, cv, *value, base, extra, &loose)
            }
            _ => illegal("say what the played card does"),
        }
    }

    fn validate_build(
        &self,
        seat: Seat,
        cv: u8,
        value: u8,
        base: &Base,
        extra: &BTreeSet<SlotId>,
        loose: &Loose,
    ) -> Result<Outcome, RuleError> {
        if !HOUSE_VALUES.contains(&value) || cv > value {
            return illegal("a house is worth 9 to 13 and at least the played card");
        }
        let (base, broken) = match base {
            Base::Loose(slots) => {
                let mask = loose_mask(loose, slots)?;
                if loose.sum(mask) + u32::from(cv) != u32::from(value) {
                    return illegal("the played card and its loose cards must make the value");
                }
                (mask, None)
            }
            Base::Break(h) => {
                let Some(house) = self.floor.houses.get(h) else {
                    return illegal("no such house");
                };
                if house.cemented {
                    return illegal("a cemented house cannot be broken");
                }
                if house.owners.contains(seat) {
                    return illegal("you cannot break your own house");
                }
                if u16::from(*h) + u16::from(cv) != u16::from(value) {
                    return illegal("the house and the played card must make the value");
                }
                (0, Some(*h))
            }
        };
        let rest = loose.all() & !base;
        let extra = loose_mask(loose, extra)?;
        if extra & base != 0 {
            return illegal("a card cannot be used twice");
        }
        let groups = loose.groups(rest, value);
        if !partitions(&groups, extra) {
            return illegal("added loose cards must make sets of the house value");
        }
        if loose.of_value(value) & rest & !extra != 0 {
            return illegal("a loose card of the house value joins the house");
        }
        let existing = self.floor.houses.get(&value);
        if existing.is_none() {
            if !is_maximal(&groups, extra) {
                return illegal("every loose set of the value joins a new house");
            }
            if base == 0 && broken.is_none() && extra == 0 {
                return illegal("a house needs two or more cards");
            }
            if self.opts.limited_houses && broken.is_none() && self.floor.houses.len() >= 2 {
                return illegal("at most two houses may be on the floor");
            }
        }
        let team = self.team(seat);
        let owners = match existing {
            Some(h) if h.owners.iter().any(|o| self.team(o) == team) => h.owners.clone(),
            Some(h) => {
                let mut owners = h.owners.clone();
                owners.insert(seat);
                owners
            }
            None => [seat].into_iter().collect(),
        };
        Ok(Outcome::Build {
            value,
            base,
            broken,
            extra,
            owners,
            cemented: existing.is_some() || extra != 0,
        })
    }

    /// Every move public information allows for `card`.
    fn public_moves(&self, seat: Seat, card: Card) -> Vec<(SeepAction, Outcome)> {
        let cv = capture_value(card);
        let loose = Loose::new(&self.floor);
        let all = loose.all();
        let mut candidates = BTreeSet::new();
        for mask in packings(&loose.groups(all, cv), true) {
            candidates.insert(SeepAction::Capture {
                loose: loose.slots(mask),
            });
        }
        candidates.insert(SeepAction::Throw);
        for value in HOUSE_VALUES.filter(|&v| v >= cv) {
            let mut bases: Vec<(Base, Mask)> = if value == cv {
                vec![(Base::Loose(BTreeSet::new()), 0)]
            } else {
                loose
                    .groups(all, value - cv)
                    .into_iter()
                    .map(|m| (Base::Loose(loose.slots(m)), m))
                    .collect()
            };
            bases.extend(
                self.floor
                    .houses
                    .keys()
                    .filter(|&&h| u16::from(h) + u16::from(cv) == u16::from(value))
                    .map(|&h| (Base::Break(h), 0)),
            );
            let maximal = !self.floor.houses.contains_key(&value);
            for (base, mask) in bases {
                for extra in packings(&loose.groups(all & !mask, value), maximal) {
                    candidates.insert(SeepAction::Build {
                        value,
                        base: base.clone(),
                        extra: loose.slots(extra),
                    });
                }
            }
        }
        candidates
            .into_iter()
            .filter_map(|a| self.validate(seat, card, &a).ok().map(|o| (a, o)))
            .collect()
    }

    /// Moves that also keep `seat` holding a card of every house it owns (`kept` is the
    /// rest of its hand), which only its own device can check.
    fn private_moves(
        &self,
        seat: Seat,
        slot: SlotId,
        card: Card,
        kept: &BTreeSet<u8>,
    ) -> Vec<SeepAction> {
        self.public_moves(seat, card)
            .into_iter()
            .filter(|(_, outcome)| {
                let mut floor = self.floor.clone();
                apply(&mut floor, slot, card, outcome);
                floor
                    .houses
                    .values()
                    .filter(|h| h.owners.contains(seat))
                    .all(|h| kept.contains(&h.value))
            })
            .map(|(action, _)| action)
            .collect()
    }

    fn commit(
        &mut self,
        seat: Seat,
        slot: SlotId,
        card: Card,
        action: &SeepAction,
        outcome: &Outcome,
    ) -> Vec<Effect> {
        let team = self.team(seat).index();
        let first = self.plays == 0;
        self.plays += 1;
        let last = self.plays == PLAYS;
        let captured = apply(&mut self.floor, slot, card, outcome);
        let mut sweep = None;
        if !captured.is_empty() {
            self.last_capture = Some(seat);
            if self.floor.is_empty() {
                let points = self.opts.scoring.sweep_points(first, last);
                self.sweeps[team].push(Sweep {
                    seat,
                    play: self.plays - 1,
                    points,
                });
                sweep = Some(points);
            }
            self.captured[team].extend(captured.iter().map(|(&s, &c)| (s, c)));
        }
        self.last_move = Some(LastMove {
            seat,
            card,
            action: action.clone(),
            captured,
            sweep,
        });
        let mut effects = Vec::new();
        if first {
            effects.push(Effect::Deal(self.deal_rounds(3, true)));
        }
        if self.order.len() == 2 && self.plays == HALF {
            effects.push(Effect::Deal(self.deal_rounds(3, false)));
        }
        if last {
            effects.extend(self.finish());
        } else {
            self.phase = Phase::Turn(self.seats.next_after(seat).unwrap_or(seat));
        }
        effects
    }

    /// Ends the deal: left-over loose cards go to the side that captured last, and the
    /// deal is scored.
    fn finish(&mut self) -> Vec<Effect> {
        let mut unclaimed = BTreeMap::new();
        let loose = std::mem::take(&mut self.floor.loose);
        match self.last_capture {
            Some(seat) => self.captured[self.team(seat).index()].extend(loose),
            None => unclaimed.extend(loose),
        }
        let mut forfeited_houses = Vec::new();
        for (value, house) in std::mem::take(&mut self.floor.houses) {
            forfeited_houses.push(value);
            let teams: BTreeSet<Team> = house.owners.iter().map(|o| self.team(o)).collect();
            match (teams.contains(&Team::A), teams.contains(&Team::B)) {
                (true, false) => self.captured[Team::B.index()].extend(house.cards),
                (false, true) => self.captured[Team::A.index()].extend(house.cards),
                _ => unclaimed.extend(house.cards),
            }
        }
        let (card_points, sweep_points, totals) =
            score_deal(self.opts.scoring, &self.captured, &self.sweeps);
        let mut after = self.start;
        let baazi = after.record(totals, self.opts.match_rules(), &self.order);
        let game_over =
            baazi.is_some_and(|w| after.baazis[w.index()] >= u16::from(self.opts.baazis));
        self.result = Some(DealResult {
            captured: self.captured.clone(),
            unclaimed,
            forfeited_houses,
            card_points,
            sweep_points,
            totals,
            after,
            baazi,
            next_dealer: after.dealer,
        });
        self.phase = Phase::Over;
        vec![Effect::HandOver { game_over }]
    }
}

/// Carries out a checked move on `floor`; returns the cards captured (none unless a
/// capture).
fn apply(floor: &mut Floor, slot: SlotId, card: Card, outcome: &Outcome) -> BTreeMap<SlotId, Card> {
    let loose = Loose::new(floor);
    let take = |floor: &mut Floor, mask: Mask, into: &mut BTreeMap<SlotId, Card>| {
        for s in loose.slots(mask) {
            if let Some(c) = floor.loose.remove(&s) {
                into.insert(s, c);
            }
        }
    };
    match outcome {
        Outcome::Capture { loose: mask, house } => {
            let mut taken = BTreeMap::from([(slot, card)]);
            take(floor, *mask, &mut taken);
            if *house {
                if let Some(h) = floor.houses.remove(&capture_value(card)) {
                    taken.extend(h.cards);
                }
            }
            taken
        }
        Outcome::Build {
            value,
            base,
            broken,
            extra,
            owners,
            cemented,
        } => {
            let mut cards = BTreeMap::from([(slot, card)]);
            take(floor, base | extra, &mut cards);
            for v in broken.iter().chain([value]) {
                if let Some(h) = floor.houses.remove(v) {
                    cards.extend(h.cards);
                }
            }
            floor.houses.insert(
                *value,
                House {
                    value: *value,
                    cards,
                    cemented: *cemented,
                    owners: owners.clone(),
                },
            );
            BTreeMap::new()
        }
        Outcome::Throw => {
            floor.loose.insert(slot, card);
            BTreeMap::new()
        }
    }
}

fn illegal<T>(why: &str) -> Result<T, RuleError> {
    Err(RuleError::IllegalAction(why.into()))
}

fn loose_mask(loose: &Loose, slots: &BTreeSet<SlotId>) -> Result<Mask, RuleError> {
    loose
        .mask(slots)
        .ok_or_else(|| RuleError::IllegalAction("not a loose card on the floor".into()))
}

/// The revealed cards, which must be exactly `expected`.
fn expect(cards: &Revealed, expected: &[SlotId]) -> Result<Vec<(SlotId, Card)>, RuleError> {
    if let Some(&missing) = expected.iter().find(|&&slot| !cards.contains(slot)) {
        return Err(RuleError::MissingCard(missing));
    }
    if cards.len() != expected.len() {
        return Err(RuleError::UnexpectedReveal);
    }
    Ok(cards.iter().collect())
}

fn floor_slots() -> impl Iterator<Item = SlotId> {
    (FIRST..2 * FIRST).map(SlotId)
}

/// A deal for `seats` continuing the match `start` (after `last_deal`), or with `None`
/// opening a match whose first dealer is the last seat.
fn deal(
    opts: &SeepOptions,
    seats: &SeatSet,
    start: Option<SeepMatch>,
    last_deal: Option<DealResult>,
) -> Result<SeepState, RuleError> {
    opts.check()?;
    let order: Vec<Seat> = seats.iter().collect();
    let (Some(&last), 2 | 4) = (order.last(), order.len()) else {
        return Err(RuleError::InvalidOptions(format!(
            "Seep is played by 2 or 4 players, not {}",
            order.len()
        )));
    };
    let start = start
        .filter(|m| seats.contains(m.dealer))
        .unwrap_or(SeepMatch::new(last));
    let dealer = start.dealer;
    let bidder = seats.next_after(dealer).unwrap_or(dealer);
    let mut held: BTreeMap<Seat, BTreeSet<SlotId>> =
        order.iter().map(|&s| (s, BTreeSet::new())).collect();
    held.insert(bidder, (0..FIRST).map(SlotId).collect());
    Ok(SeepState {
        opts: *opts,
        seats: seats.clone(),
        order,
        start,
        last_deal,
        dealer,
        bidder,
        held,
        shown: BTreeMap::new(),
        bid: None,
        floor: Floor::default(),
        captured: [BTreeMap::new(), BTreeMap::new()],
        sweeps: [Vec::new(), Vec::new()],
        last_capture: None,
        last_move: None,
        plays: 0,
        next_slot: 2 * FIRST,
        phase: Phase::Bid,
        result: None,
    })
}

impl GameRules for Seep {
    type State = SeepState;
    type Action = SeepAction;
    type View = SeepView;
    type Options = SeepOptions;

    fn meta(&self) -> GameMeta {
        let meta = GameId::new("seep").and_then(|id| {
            // No coins ride on hidden cards, and a bidder without a card above 8 forces a
            // fresh shuffle in about one deal in seven, so the 40-round floor is the default.
            Ok(GameMeta::new(id, "Seep", 2, 4, false, DeckSpec::SINGLE)?
                .with_sources(Seep::sources()?)
                .with_shuffle_rounds(ShuffleRounds::MIN))
        });
        match meta {
            Ok(meta) => meta,
            Err(err) => unreachable!("constant Seep meta is valid: {err}"),
        }
    }

    fn new_hand(
        &self,
        opts: &SeepOptions,
        seats: &SeatSet,
        _coins: &CoinBalances,
    ) -> Result<SeepState, RuleError> {
        deal(opts, seats, None, None)
    }

    /// The match goes on from the previous deal's result, or from where that deal started
    /// if it was thrown in or aborted. A changed seat set starts a new match: the sides
    /// are no longer the same.
    fn next_hand(
        &self,
        opts: &SeepOptions,
        prev: &SeepState,
        seats: &SeatSet,
        _coins: &CoinBalances,
    ) -> Result<SeepState, RuleError> {
        if prev.seats != *seats {
            return deal(opts, seats, None, None);
        }
        let carried = prev.result.as_ref().map_or(prev.start, |r| r.after);
        let last = prev.result.as_ref().or(prev.last_deal.as_ref()).cloned();
        deal(opts, seats, Some(carried), last)
    }

    fn deal_plan(&self, s: &SeepState) -> Vec<DealStep> {
        s.hand(s.bidder)
            .map(|slot| DealStep::private(slot, s.bidder))
            .collect()
    }

    fn legal_actions(&self, s: &SeepState, seat: Seat, own: &PrivateHand) -> Vec<SeepAction> {
        let known = |slot: SlotId| own.get(slot).or_else(|| s.shown.get(&slot).copied());
        match s.phase {
            Phase::Bid if seat == s.bidder => {
                let cards: Vec<Card> = s.hand(seat).filter_map(known).collect();
                let mut actions: Vec<SeepAction> = HOUSE_VALUES
                    .filter(|&v| cards.is_empty() || cards.iter().any(|&c| capture_value(c) == v))
                    .map(SeepAction::Bid)
                    .collect();
                let can_bid = cards.iter().any(|&c| capture_value(c) > 8);
                if s.shown.is_empty() && (cards.is_empty() || !can_bid) {
                    actions.push(SeepAction::ThrowIn);
                }
                actions
            }
            Phase::Turn(turn) if turn == seat => {
                let held: Vec<SlotId> = s.hand(seat).collect();
                let playable: Vec<SlotId> = held
                    .iter()
                    .copied()
                    .filter(|&slot| match known(slot) {
                        None => true,
                        Some(card) => {
                            let kept = s.kept(seat, own, Some(slot));
                            !s.private_moves(seat, slot, card, &kept).is_empty()
                        }
                    })
                    .collect();
                let slots = if playable.is_empty() { held } else { playable };
                slots.into_iter().map(SeepAction::Play).collect()
            }
            Phase::Resolve {
                seat: turn,
                slot,
                card,
            } if turn == seat => {
                let private = s.private_moves(seat, slot, card, &s.kept(seat, own, None));
                if !private.is_empty() {
                    return private;
                }
                let public: Vec<SeepAction> = s
                    .public_moves(seat, card)
                    .into_iter()
                    .map(|(a, _)| a)
                    .collect();
                if public.is_empty() {
                    vec![SeepAction::Throw]
                } else {
                    public
                }
            }
            _ => Vec::new(),
        }
    }

    fn apply(
        &self,
        s: &mut SeepState,
        seat: Seat,
        a: &SeepAction,
    ) -> Result<Vec<Effect>, RuleError> {
        if !s.seats.contains(seat) {
            return Err(RuleError::UnknownSeat(seat));
        }
        match (s.phase, a) {
            (Phase::Over | Phase::Redeal, _) => Err(RuleError::HandOver),
            (Phase::ThrowIn | Phase::Floor | Phase::Card { .. }, _) => {
                illegal("waiting for the dealer")
            }
            (Phase::Bid, _) if seat != s.bidder => Err(RuleError::NotYourTurn(seat)),
            (Phase::Turn(turn) | Phase::Resolve { seat: turn, .. }, _) if turn != seat => {
                Err(RuleError::NotYourTurn(seat))
            }
            (Phase::Bid, SeepAction::Bid(value)) => {
                if !HOUSE_VALUES.contains(value) {
                    return illegal("bid 9 to 13");
                }
                if !s.shown.is_empty() && !s.shown.values().any(|&c| capture_value(c) == *value) {
                    return illegal("bid a value among the shown cards");
                }
                s.bid = Some(*value);
                s.phase = Phase::Floor;
                Ok(vec![Effect::Deal(
                    floor_slots().map(DealStep::public).collect(),
                )])
            }
            (Phase::Bid, SeepAction::ThrowIn) if s.shown.is_empty() => {
                s.phase = Phase::ThrowIn;
                Ok(vec![Effect::Reveal(s.hand(seat).collect())])
            }
            (Phase::Turn(_), SeepAction::Play(slot)) => {
                let held = s.held.entry(seat).or_default();
                if !held.remove(slot) {
                    return illegal("play a card from your hand");
                }
                if let Some(&card) = s.shown.get(slot) {
                    s.phase = Phase::Resolve {
                        seat,
                        slot: *slot,
                        card,
                    };
                    return Ok(Vec::new());
                }
                s.phase = Phase::Card { seat, slot: *slot };
                Ok(vec![Effect::Reveal(vec![*slot])])
            }
            (Phase::Resolve { slot, card, .. }, _) => {
                let outcome = match s.validate(seat, card, a) {
                    Ok(outcome) => outcome,
                    Err(_) if *a == SeepAction::Throw && s.public_moves(seat, card).is_empty() => {
                        Outcome::Throw
                    }
                    Err(err) => return Err(err),
                };
                Ok(s.commit(seat, slot, card, a, &outcome))
            }
            _ => illegal(&format!("{a:?} is not possible now")),
        }
    }

    fn on_reveal(&self, s: &mut SeepState, cards: &Revealed) -> Result<Vec<Effect>, RuleError> {
        match s.phase {
            Phase::ThrowIn => {
                let expected: Vec<SlotId> = s.hand(s.bidder).collect();
                s.shown = expect(cards, &expected)?.into_iter().collect();
                if s.shown.values().any(|&c| capture_value(c) > 8) {
                    // Thrown in while able to bid: the cards stay shown and it must bid.
                    s.phase = Phase::Bid;
                    Ok(Vec::new())
                } else {
                    s.phase = Phase::Redeal;
                    Ok(vec![Effect::HandOver { game_over: false }])
                }
            }
            Phase::Floor => {
                let expected: Vec<SlotId> = floor_slots().collect();
                s.floor.loose = expect(cards, &expected)?.into_iter().collect();
                s.phase = Phase::Turn(s.bidder);
                Ok(Vec::new())
            }
            Phase::Card { seat, slot } => {
                let [(_, card)] = expect(cards, &[slot])?[..] else {
                    return Err(RuleError::UnexpectedReveal);
                };
                s.phase = Phase::Resolve { seat, slot, card };
                Ok(Vec::new())
            }
            _ => Err(RuleError::UnexpectedReveal),
        }
    }

    fn view(&self, s: &SeepState, seat: Seat, own: &PrivateHand) -> SeepView {
        look(s, Some(seat), own)
    }

    fn public_view(&self, s: &SeepState) -> Option<SeepView> {
        Some(look(s, None, &PrivateHand::new()))
    }
}

/// What `seat` sees with its private cards `own`, or, for `None`, what an observer without
/// a seat sees: the same public state with no hand.
fn look(s: &SeepState, seat: Option<Seat>, own: &PrivateHand) -> SeepView {
    let size = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    let (turn, step) = match s.phase {
        Phase::Bid => (Some(s.bidder), Step::Bid),
        Phase::Turn(t) => (Some(t), Step::Play),
        Phase::Resolve { seat, slot, card } => (Some(seat), Step::Resolve { slot, card }),
        Phase::ThrowIn | Phase::Floor | Phase::Card { .. } => (None, Step::Dealing),
        Phase::Redeal => (None, Step::Redeal),
        Phase::Over => (None, Step::Over),
    };
    let mut teams = [Vec::new(), Vec::new()];
    for &st in &s.order {
        teams[s.team(st).index()].push(st);
    }
    SeepView {
        order: s.play_order(),
        score: s.start,
        last_deal: s.last_deal.clone(),
        teams,
        team: seat
            .filter(|&seat| s.seats.contains(seat))
            .map(|seat| s.team(seat)),
        dealer: s.dealer,
        bidder: s.bidder,
        bid: s.bid,
        hand: seat
            .into_iter()
            .flat_map(|seat| s.hand(seat))
            .filter_map(|slot| {
                own.get(slot)
                    .or_else(|| s.shown.get(&slot).copied())
                    .map(|card| (slot, card))
            })
            .collect(),
        hand_sizes: s.held.iter().map(|(&st, h)| (st, size(h.len()))).collect(),
        shown: s.shown.clone(),
        floor: s.floor.clone(),
        captured: [size(s.captured[0].len()), size(s.captured[1].len())],
        sweeps: s.sweeps.clone(),
        last_capture: s.last_capture,
        last_move: s.last_move.clone(),
        turn,
        step,
        plays: s.plays,
        result: s.result.clone(),
    }
}

#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;
