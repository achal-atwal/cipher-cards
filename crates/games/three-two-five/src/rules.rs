//! The 3-2-5 rules ([`ThreeTwoFive`]), its options, actions, state and per-seat view.

use std::collections::{BTreeMap, BTreeSet};

use cipher_cards_core::{
    Card, CardSet, CoinBalances, DealStep, DeckSpec, Effect, GameId, GameMeta, GameRules,
    MetaError, PrivateHand, Rank, Revealed, RuleError, RuleSource, RulesPlugin, Seat, SeatSet,
    ShuffleRounds, SlotId, Suit, Transfer,
};
use serde::{Deserialize, Serialize};

/// The ranks kept in every suit.
const RANKS: [Rank; 7] = [
    Rank::Eight,
    Rank::Nine,
    Rank::Ten,
    Rank::Jack,
    Rank::Queen,
    Rank::King,
    Rank::Ace,
];

const fn pack() -> [Card; 30] {
    let mut cards = [Card::new(Rank::Seven, Suit::Hearts); 30];
    cards[1] = Card::new(Rank::Seven, Suit::Spades);
    let mut i = 0;
    while i < 28 {
        cards[i + 2] = Card::new(RANKS[i % 7], Suit::ALL[i / 7]);
        i += 1;
    }
    cards
}

/// The 30-card pack: A K Q J 10 9 8 of every suit, plus the 7♥ and 7♠.
pub const DECK: DeckSpec = match CardSet::of(&pack()) {
    Ok(cards) => DeckSpec::Stripped { cards },
    Err(_) => unreachable!(),
};

/// Tricks in a deal (ten cards each).
pub const TRICKS: u8 = 10;

/// The match lengths a host may choose, in deals: whole turns of the three quotas.
pub const MATCH_LENGTHS: [u8; 3] = [3, 6, 9];

/// The cards each seat gets in each packet: five, then three, then two.
const PACKETS: [u16; 3] = [5, 3, 2];

/// What a player under quota gives a player over it in the next deal (see
/// `docs/games/three-two-five.md`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Exchange {
    /// The sources' rule: before play, each player over quota pulls a card blind from a
    /// player under quota for every trick over, giving one of its own back each time.
    #[default]
    Pull,
    /// No exchange between deals.
    None,
}

/// Host options. Each one is a choice flagged in `docs/games/three-two-five.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreeTwoFiveOptions {
    /// Deals in a match: one of [`MATCH_LENGTHS`].
    pub deals: u8,
    /// What falling short of a quota costs in the next deal.
    pub exchange: Exchange,
}

impl Default for ThreeTwoFiveOptions {
    fn default() -> Self {
        ThreeTwoFiveOptions {
            deals: 6,
            exchange: Exchange::Pull,
        }
    }
}

impl ThreeTwoFiveOptions {
    /// Postcard encoding, as passed to [`GamePlugin::create`](cipher_cards_core::GamePlugin::create).
    pub fn to_bytes(&self) -> Result<Vec<u8>, RuleError> {
        postcard::to_allocvec(self).map_err(|_| RuleError::Encode("options"))
    }

    fn check(&self) -> Result<(), RuleError> {
        if MATCH_LENGTHS.contains(&self.deals) {
            Ok(())
        } else {
            Err(RuleError::InvalidOptions(format!(
                "a match is 3, 6 or 9 deals, not {}",
                self.deals
            )))
        }
    }
}

/// A 3-2-5 move.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ThreeTwoFiveAction {
    /// The 5-seat names the trump suit after its first five cards.
    Trump(Suit),
    /// Play this card from your hand face up. Following suit is checked once it is up.
    Play(SlotId),
    /// Pull this face-down card, blind, from the hand of the player you pull from.
    Pull(SlotId),
    /// Give this card back face down after a pull: not the card just pulled, and from a suit
    /// you hold at least three of (checked once every card is up, at the end of the deal).
    Give(SlotId),
}

impl ThreeTwoFiveAction {
    /// Postcard encoding, as passed to [`GameInstance::apply`](cipher_cards_core::GameInstance::apply).
    pub fn to_bytes(&self) -> Result<Vec<u8>, RuleError> {
        postcard::to_allocvec(self).map_err(|_| RuleError::Encode("action"))
    }
}

/// The three seats of a deal by their quota (public).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chairs {
    /// Must take 5 tricks; names trump and leads the first trick.
    pub five: Seat,
    /// Must take 3 tricks.
    pub three: Seat,
    /// Deals and must take 2 tricks.
    pub dealer: Seat,
}

impl Chairs {
    fn new(seats: &SeatSet, dealer: Seat) -> Chairs {
        let five = seats.next_after(dealer).unwrap_or(dealer);
        let three = seats.next_after(five).unwrap_or(five);
        Chairs {
            five,
            three,
            dealer,
        }
    }

    /// The seats in deal and first-trick order: 5, 3, then the dealer.
    pub fn order(&self) -> [Seat; 3] {
        [self.five, self.three, self.dealer]
    }

    /// The tricks `seat` must take (0 for a seat not at the table).
    pub fn quota(&self, seat: Seat) -> u8 {
        match seat {
            s if s == self.five => 5,
            s if s == self.three => 3,
            s if s == self.dealer => 2,
            _ => 0,
        }
    }

    /// The next deal's chairs: the 5-seat deals.
    pub fn next(&self) -> Chairs {
        Chairs {
            five: self.three,
            three: self.dealer,
            dealer: self.five,
        }
    }
}

/// Cards `to` pulls from `from` before play in the current deal (public).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pull {
    /// The player who fell short of its quota; a card is pulled from its hand.
    pub from: Seat,
    /// The player who beat its quota; it pulls and gives a card back each time.
    pub to: Seat,
    /// Pulls still to make.
    pub cards: u8,
}

/// A card given back after a pull (public; its value is known once it is played).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Return {
    /// The puller, which gave the card.
    pub seat: Seat,
    /// The player pulled from, which got the card.
    pub to: Seat,
    /// The card pulled just before.
    pub pulled: SlotId,
    /// The card given back.
    pub slot: SlotId,
    /// The puller's hand when it gave the card, the given card included.
    pub hand: Vec<SlotId>,
}

/// The match so far, carried from deal to deal (public).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchScore {
    /// Deals finished.
    pub deals: u8,
    /// The dealer of the next deal (the current one, during a deal).
    pub dealer: Seat,
    /// Points (tricks) per seat over the finished deals.
    pub points: BTreeMap<Seat, u16>,
    /// The pulls of the next deal (the current one, during a deal), in the order they are made.
    pub pulls: Vec<Pull>,
}

impl MatchScore {
    fn new(seats: &SeatSet, dealer: Seat) -> MatchScore {
        MatchScore {
            deals: 0,
            dealer,
            points: seats.iter().map(|s| (s, 0)).collect(),
            pulls: Vec::new(),
        }
    }

    /// The seats with the most points (all of them at the start).
    pub fn leaders(&self) -> Vec<Seat> {
        let top = self.points.values().copied().max().unwrap_or(0);
        self.points
            .iter()
            .filter(|(_, &p)| p == top)
            .map(|(&s, _)| s)
            .collect()
    }
}

/// One card played to a trick (public).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Played {
    /// Seat that played it.
    pub seat: Seat,
    /// Its deck slot.
    pub slot: SlotId,
    /// The card.
    pub card: Card,
}

/// A finished trick (public).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrickResult {
    /// Its cards in play order.
    pub cards: Vec<Played>,
    /// Seat that played the winning card; it takes the trick and leads next.
    pub winner: Seat,
}

/// How a deal ended (public).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DealResult {
    /// The deal's chairs.
    pub chairs: Chairs,
    /// Tricks counted for each seat (after any penalty).
    pub tricks: BTreeMap<Seat, u8>,
    /// The seat that revoked, ending the deal early.
    pub revoke: Option<Seat>,
    /// Seats that gave back a card from a suit they held fewer than three of, found once
    /// every card was up; penalized like a revoke.
    pub bad_returns: Vec<Seat>,
    /// The match after the deal.
    pub after: MatchScore,
}

/// What the game is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    /// The 5-seat names trump.
    Trump,
    /// The seat to act pulls a card from the hand of the first pull's `from`.
    Pull,
    /// The seat to act gives a card back to the player it just pulled from.
    Give,
    /// The seat to act plays a card.
    Play,
    /// Waiting for the dealer to turn a card up.
    Dealing,
    /// The deal is over.
    Over,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    Trump,
    Pull,
    Give { pulled: SlotId },
    Play(Seat),
    Reveal { seat: Seat, slot: SlotId },
    Over,
}

/// Public 3-2-5 state for one deal. Which slots each seat holds is public; card values are
/// known only once played.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreeTwoFiveState {
    opts: ThreeTwoFiveOptions,
    seats: SeatSet,
    /// The match before this deal.
    start: MatchScore,
    last_deal: Option<DealResult>,
    chairs: Chairs,
    held: BTreeMap<Seat, BTreeSet<SlotId>>,
    trump: Option<Suit>,
    trick: Vec<Played>,
    taken: BTreeMap<Seat, u8>,
    /// Pulls still to make this deal, in order.
    pulls: Vec<Pull>,
    /// Cards given back this deal.
    returns: Vec<Return>,
    /// Cards played this deal.
    played: BTreeMap<SlotId, Card>,
    /// Suits each seat has shown it lacks this deal.
    voids: BTreeMap<Seat, BTreeSet<Suit>>,
    tricks: u8,
    last_trick: Option<TrickResult>,
    phase: Phase,
    result: Option<DealResult>,
}

/// What one seat sees.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreeTwoFiveView {
    /// Deals in the match.
    pub deals: u8,
    /// The match before this deal.
    pub score: MatchScore,
    /// The previous deal's result.
    pub last_deal: Option<DealResult>,
    /// This deal's chairs.
    pub chairs: Chairs,
    /// The seat's own cards.
    pub hand: BTreeMap<SlotId, Card>,
    /// Cards held by each seat.
    pub hand_sizes: BTreeMap<Seat, u16>,
    /// The trump suit, once named.
    pub trump: Option<Suit>,
    /// The current trick in play order.
    pub trick: Vec<Played>,
    /// The led suit, once a trick is led.
    pub led: Option<Suit>,
    /// Seat of the card winning the current trick so far.
    pub winning: Option<Seat>,
    /// Tricks counted for each seat this deal.
    pub taken: BTreeMap<Seat, u8>,
    /// Pulls still to make this deal, in order.
    pub pulls: Vec<Pull>,
    /// Cards given back after pulls this deal.
    pub returns: Vec<Return>,
    /// Suits each seat has shown it lacks this deal.
    pub voids: BTreeMap<Seat, BTreeSet<Suit>>,
    /// Seat to act.
    pub turn: Option<Seat>,
    /// What the game waits for.
    pub step: Step,
    /// Tricks finished this deal.
    pub tricks: u8,
    /// The last finished trick.
    pub last_trick: Option<TrickResult>,
    /// This deal's result, once it is over.
    pub result: Option<DealResult>,
}

/// The 3-2-5 rules (id `three-two-five`, exactly 3 players, no coins, 30 cards).
#[derive(Clone, Copy, Debug, Default)]
pub struct ThreeTwoFive;

impl ThreeTwoFive {
    /// The rules wrapped as a [`GamePlugin`](cipher_cards_core::GamePlugin).
    pub fn plugin() -> RulesPlugin<ThreeTwoFive> {
        RulesPlugin::new(ThreeTwoFive)
    }

    /// Published rules this implementation follows (also in `docs/games/three-two-five.md`).
    pub fn sources() -> Result<Vec<RuleSource>, MetaError> {
        Ok(vec![
            RuleSource::new(
                "pagat.com: 3-2-5",
                "https://www.pagat.com/quotawhist/3-2-5.html",
                "Base rules: the 30-card pack with the 7 of hearts and 7 of spades; quotas of \
                 5 (names trump after five cards and leads), 3 and 2 (the dealer); the deal \
                 of 5, then 3 and 2; follow suit with no duty to trump; one point per trick; \
                 the deal passing to the 5-seat; pulling cards and its order. Variants: \
                 high sevens, a turned-up trump, +5 for all ten tricks, transferring a trick \
                 instead of a card, the loser dealing.",
            )?,
            RuleSource::new(
                "Nepali Games: How to play 3-2-5",
                "https://nepali.games/325/how-to-play",
                "Confirms the pack, seats, deal and play; scores tricks minus quota over six \
                 deals (three or nine as settings), a multiple of three so the quotas come \
                 out even; lists owing a trick instead of a card: the first trick the debtor \
                 wins next hand goes to the player it owes.",
            )?,
            RuleSource::new(
                "chai.games Khel Kitab: Teen Do Paanch",
                "https://chai.games/khel-kitab/teen-do-paanch",
                "Confirms the pack, quotas, deal, play, one point per trick over three or six \
                 deals, and the pulls and their order; lists high sevens and quota scoring \
                 as house rules.",
            )?,
            RuleSource::new(
                "Card Games Cafe: 3-2-5",
                "https://cardgamescafe.com/rules/3-2-5-card-game",
                "Confirms the deal, play, one point per trick and the pull order by the new \
                 deal's seats, over a six-deal match.",
            )?,
        ])
    }
}

impl ThreeTwoFiveState {
    fn hand(&self, seat: Seat) -> impl Iterator<Item = SlotId> + '_ {
        self.held.get(&seat).into_iter().flatten().copied()
    }

    /// The seat whose card wins the current trick so far.
    fn winning(&self) -> Option<Seat> {
        let led = self.trick.first()?.card.suit;
        let strength = |c: Card| match c.suit {
            s if Some(s) == self.trump => (2, c.rank.value()),
            s if s == led => (1, c.rank.value()),
            _ => (0, 0),
        };
        let mut best: Option<&Played> = None;
        for p in &self.trick {
            if best.is_none_or(|b| strength(p.card) > strength(b.card)) {
                best = Some(p);
            }
        }
        best.map(|p| p.seat)
    }

    /// The slots of each packet after the first: 3 each, then 2 each, in chair order.
    fn rest_of_deal(&mut self) -> Vec<DealStep> {
        let mut next = PACKETS[0] * 3;
        let mut steps = Vec::new();
        for &size in &PACKETS[1..] {
            for seat in self.chairs.order() {
                for slot in (next..next + size).map(SlotId) {
                    self.held.entry(seat).or_default().insert(slot);
                    steps.push(DealStep::private(slot, seat));
                }
                next += size;
            }
        }
        steps
    }

    /// Moves `slot` from `from`'s hand to `to`'s.
    fn move_slot(&mut self, slot: SlotId, from: Seat, to: Seat) -> Effect {
        if let Some(h) = self.held.get_mut(&from) {
            h.remove(&slot);
        }
        self.held.entry(to).or_default().insert(slot);
        Effect::Transfer(vec![Transfer::new(slot, from, to)])
    }

    /// After the deal or a give: the next pull, or the 5-seat leads.
    fn next_pull(&mut self) {
        self.pulls.retain(|p| p.cards > 0);
        self.phase = if self.pulls.is_empty() {
            Phase::Play(self.chairs.five)
        } else {
            Phase::Pull
        };
    }

    /// Seats whose given-back card came from a suit they held fewer than three of. Known only
    /// once every card in the returns is up; unknown cards are not judged.
    fn bad_returns(&self) -> Vec<Seat> {
        let mut bad: Vec<Seat> = Vec::new();
        for r in &self.returns {
            let Some(suit) = self.played.get(&r.slot).map(|c| c.suit) else {
                continue;
            };
            let suits: Option<Vec<Suit>> = r
                .hand
                .iter()
                .map(|s| self.played.get(s).map(|c| c.suit))
                .collect();
            let Some(suits) = suits else {
                continue;
            };
            if suits.iter().filter(|&&s| s == suit).count() < 3 && !bad.contains(&r.seat) {
                bad.push(r.seat);
            }
        }
        bad
    }

    fn played(&mut self, seat: Seat, slot: SlotId, card: Card) -> Vec<Effect> {
        if let Some(h) = self.held.get_mut(&seat) {
            h.remove(&slot);
        }
        self.played.insert(slot, card);
        let p = Played { seat, slot, card };
        if self
            .voids
            .get(&seat)
            .is_some_and(|v| v.contains(&card.suit))
        {
            self.trick.push(p);
            return self.finish(Some(seat));
        }
        if let Some(led) = self.trick.first().map(|l| l.card.suit) {
            if card.suit != led {
                self.voids.entry(seat).or_default().insert(led);
            }
        }
        self.trick.push(p);
        if self.trick.len() < self.chairs.order().len() {
            self.phase = Phase::Play(self.seats.next_after(seat).unwrap_or(seat));
            return Vec::new();
        }
        let winner = self.winning().unwrap_or(seat);
        *self.taken.entry(winner).or_default() += 1;
        self.tricks += 1;
        self.last_trick = Some(TrickResult {
            cards: std::mem::take(&mut self.trick),
            winner,
        });
        if self.tricks == TRICKS {
            return self.finish(None);
        }
        self.phase = Phase::Play(winner);
        Vec::new()
    }

    /// Scores the deal (cut short by `revoke`'s revoke, if any) and works out the pulls of
    /// the next one. A full deal checks the cards given back: every card is up by then.
    fn finish(&mut self, revoke: Option<Seat>) -> Vec<Effect> {
        let chairs = self.chairs;
        let bad_returns = match revoke {
            Some(_) => Vec::new(),
            None => self.bad_returns(),
        };
        let penalized: Vec<Seat> = revoke.into_iter().chain(bad_returns.clone()).collect();
        let tricks: BTreeMap<Seat, u8> = chairs
            .order()
            .into_iter()
            .map(|s| {
                let won = self.taken.get(&s).copied().unwrap_or(0);
                let counted = if penalized.contains(&s) {
                    0
                } else if penalized.is_empty() {
                    won
                } else {
                    won.max(chairs.quota(s))
                };
                (s, counted)
            })
            .collect();
        let mut after = self.start.clone();
        for (&s, &t) in &tricks {
            *after.points.entry(s).or_default() += u16::from(t);
        }
        after.deals = after.deals.saturating_add(1);
        after.dealer = chairs.five;
        let game_over = after.deals >= self.opts.deals;
        after.pulls = match self.opts.exchange {
            Exchange::Pull if !game_over => pulls(chairs, &tricks),
            _ => Vec::new(),
        };
        self.result = Some(DealResult {
            chairs,
            tricks,
            revoke,
            bad_returns,
            after,
        });
        self.phase = Phase::Over;
        vec![Effect::HandOver { game_over }]
    }
}

/// The pulls of the deal after one with `chairs` and `tricks`: one card per trick over or
/// under quota. Players over quota pull in the next deal's order 5, 3, dealer, each from the
/// players under quota in the order dealer, 3, 5 (the sources' pull order).
fn pulls(chairs: Chairs, tricks: &BTreeMap<Seat, u8>) -> Vec<Pull> {
    let next = chairs.next();
    let diff =
        |s: Seat| i16::from(tricks.get(&s).copied().unwrap_or(0)) - i16::from(chairs.quota(s));
    let mut short: Vec<(Seat, u8)> = [next.dealer, next.three, next.five]
        .into_iter()
        .filter_map(|s| u8::try_from(-diff(s)).ok().map(|n| (s, n)))
        .filter(|&(_, n)| n > 0)
        .collect();
    let mut out = Vec::new();
    for to in next.order() {
        let mut over = u8::try_from(diff(to)).unwrap_or(0);
        for (from, owes) in short.iter_mut() {
            let n = over.min(*owes);
            if n > 0 {
                out.push(Pull {
                    from: *from,
                    to,
                    cards: n,
                });
                over -= n;
                *owes -= n;
            }
        }
    }
    out
}

fn illegal<T>(why: &str) -> Result<T, RuleError> {
    Err(RuleError::IllegalAction(why.into()))
}

/// A deal for `seats` continuing the match `start` (after `last_deal`), or with `None`
/// opening a match whose first dealer is the last seat.
fn deal(
    opts: &ThreeTwoFiveOptions,
    seats: &SeatSet,
    start: Option<MatchScore>,
    last_deal: Option<DealResult>,
) -> Result<ThreeTwoFiveState, RuleError> {
    opts.check()?;
    let order: Vec<Seat> = seats.iter().collect();
    let (Some(&last), 3) = (order.last(), order.len()) else {
        return Err(RuleError::InvalidOptions(format!(
            "3-2-5 is played by 3 players, not {}",
            order.len()
        )));
    };
    let start = start
        .filter(|m| seats.contains(m.dealer))
        .unwrap_or_else(|| MatchScore::new(seats, last));
    let chairs = Chairs::new(seats, start.dealer);
    let mut held: BTreeMap<Seat, BTreeSet<SlotId>> = BTreeMap::new();
    let mut next = 0;
    for seat in chairs.order() {
        held.insert(seat, (next..next + PACKETS[0]).map(SlotId).collect());
        next += PACKETS[0];
    }
    Ok(ThreeTwoFiveState {
        opts: *opts,
        seats: seats.clone(),
        pulls: start.pulls.clone(),
        returns: Vec::new(),
        played: BTreeMap::new(),
        start,
        last_deal,
        chairs,
        held,
        trump: None,
        trick: Vec::new(),
        taken: order.iter().map(|&s| (s, 0)).collect(),
        voids: BTreeMap::new(),
        tricks: 0,
        last_trick: None,
        phase: Phase::Trump,
        result: None,
    })
}

impl GameRules for ThreeTwoFive {
    type State = ThreeTwoFiveState;
    type Action = ThreeTwoFiveAction;
    type View = ThreeTwoFiveView;
    type Options = ThreeTwoFiveOptions;

    fn meta(&self) -> GameMeta {
        let meta = GameId::new("three-two-five").and_then(|id| {
            // No coins ride on hidden cards, so the 40-round floor is enough by default.
            Ok(GameMeta::new(id, "3-2-5", 3, 3, false, DECK)?
                .with_sources(ThreeTwoFive::sources()?)
                .with_shuffle_rounds(ShuffleRounds::MIN))
        });
        match meta {
            Ok(meta) => meta,
            Err(err) => unreachable!("constant 3-2-5 meta is valid: {err}"),
        }
    }

    fn new_hand(
        &self,
        opts: &ThreeTwoFiveOptions,
        seats: &SeatSet,
        _coins: &CoinBalances,
    ) -> Result<ThreeTwoFiveState, RuleError> {
        deal(opts, seats, None, None)
    }

    /// The match goes on from the previous deal's result, or from where that deal started
    /// if it was aborted. A changed seat set starts a new match.
    fn next_hand(
        &self,
        opts: &ThreeTwoFiveOptions,
        prev: &ThreeTwoFiveState,
        seats: &SeatSet,
        _coins: &CoinBalances,
    ) -> Result<ThreeTwoFiveState, RuleError> {
        if prev.seats != *seats {
            return deal(opts, seats, None, None);
        }
        let carried = prev
            .result
            .as_ref()
            .map_or_else(|| prev.start.clone(), |r| r.after.clone());
        let last = prev.result.as_ref().or(prev.last_deal.as_ref()).cloned();
        deal(opts, seats, Some(carried), last)
    }

    fn deck(&self, _s: &ThreeTwoFiveState) -> DeckSpec {
        DECK
    }

    fn deal_plan(&self, s: &ThreeTwoFiveState) -> Vec<DealStep> {
        s.chairs
            .order()
            .into_iter()
            .flat_map(|seat| s.hand(seat).map(move |slot| DealStep::private(slot, seat)))
            .collect()
    }

    fn legal_actions(
        &self,
        s: &ThreeTwoFiveState,
        seat: Seat,
        own: &PrivateHand,
    ) -> Vec<ThreeTwoFiveAction> {
        match s.phase {
            Phase::Trump if seat == s.chairs.five => Suit::ALL
                .into_iter()
                .map(ThreeTwoFiveAction::Trump)
                .collect(),
            Phase::Pull => match s.pulls.first() {
                Some(p) if p.to == seat => s.hand(p.from).map(ThreeTwoFiveAction::Pull).collect(),
                _ => Vec::new(),
            },
            Phase::Give { pulled } if s.pulls.first().is_some_and(|p| p.to == seat) => {
                let known: Vec<(SlotId, Card)> = s
                    .hand(seat)
                    .filter_map(|slot| own.get(slot).map(|c| (slot, c)))
                    .collect();
                let count = |suit: Suit| known.iter().filter(|(_, c)| c.suit == suit).count();
                let slots: Vec<SlotId> = if known.is_empty() {
                    s.hand(seat).filter(|&slot| slot != pulled).collect()
                } else {
                    known
                        .iter()
                        .filter(|&&(slot, c)| slot != pulled && count(c.suit) >= 3)
                        .map(|&(slot, _)| slot)
                        .collect()
                };
                slots.into_iter().map(ThreeTwoFiveAction::Give).collect()
            }
            Phase::Play(turn) if turn == seat => {
                let known: Vec<(SlotId, Card)> = s
                    .hand(seat)
                    .filter_map(|slot| own.get(slot).map(|c| (slot, c)))
                    .collect();
                let led = s.trick.first().map(|p| p.card.suit);
                let follow: Vec<SlotId> = known
                    .iter()
                    .filter(|(_, c)| Some(c.suit) == led)
                    .map(|&(slot, _)| slot)
                    .collect();
                let slots: Vec<SlotId> = match (follow.is_empty(), known.is_empty()) {
                    (false, _) => follow,
                    (true, false) => known.iter().map(|&(slot, _)| slot).collect(),
                    (true, true) => s.hand(seat).collect(),
                };
                slots.into_iter().map(ThreeTwoFiveAction::Play).collect()
            }
            _ => Vec::new(),
        }
    }

    fn apply(
        &self,
        s: &mut ThreeTwoFiveState,
        seat: Seat,
        a: &ThreeTwoFiveAction,
    ) -> Result<Vec<Effect>, RuleError> {
        if !s.seats.contains(seat) {
            return Err(RuleError::UnknownSeat(seat));
        }
        match (s.phase, a) {
            (Phase::Over, _) => Err(RuleError::HandOver),
            (Phase::Reveal { .. }, _) => illegal("waiting for the dealer"),
            (Phase::Trump, _) if seat != s.chairs.five => Err(RuleError::NotYourTurn(seat)),
            (Phase::Play(turn), _) if turn != seat => Err(RuleError::NotYourTurn(seat)),
            (Phase::Pull | Phase::Give { .. }, _)
                if s.pulls.first().is_none_or(|p| p.to != seat) =>
            {
                Err(RuleError::NotYourTurn(seat))
            }
            (Phase::Trump, ThreeTwoFiveAction::Trump(suit)) => {
                s.trump = Some(*suit);
                s.next_pull();
                Ok(vec![Effect::Deal(s.rest_of_deal())])
            }
            (Phase::Pull, ThreeTwoFiveAction::Pull(slot)) => {
                let Some(&Pull { from, .. }) = s.pulls.first() else {
                    return illegal("no pull is due");
                };
                if !s.hand(from).any(|h| h == *slot) {
                    return illegal("pull a card from the hand you pull from");
                }
                s.phase = Phase::Give { pulled: *slot };
                Ok(vec![s.move_slot(*slot, from, seat)])
            }
            (Phase::Give { pulled }, ThreeTwoFiveAction::Give(slot)) => {
                let Some(&Pull { from, .. }) = s.pulls.first() else {
                    return illegal("no pull is due");
                };
                if *slot == pulled {
                    return illegal("give back another card than the one just pulled");
                }
                if !s.hand(seat).any(|h| h == *slot) {
                    return illegal("give a card from your hand");
                }
                s.returns.push(Return {
                    seat,
                    to: from,
                    pulled,
                    slot: *slot,
                    hand: s.hand(seat).collect(),
                });
                if let Some(p) = s.pulls.first_mut() {
                    p.cards -= 1;
                }
                let effect = s.move_slot(*slot, seat, from);
                s.next_pull();
                Ok(vec![effect])
            }
            (Phase::Play(_), ThreeTwoFiveAction::Play(slot)) => {
                if !s.hand(seat).any(|h| h == *slot) {
                    return illegal("play a card from your hand");
                }
                s.phase = Phase::Reveal { seat, slot: *slot };
                Ok(vec![Effect::Reveal(vec![*slot])])
            }
            _ => illegal(&format!("{a:?} is not possible now")),
        }
    }

    fn on_reveal(
        &self,
        s: &mut ThreeTwoFiveState,
        cards: &Revealed,
    ) -> Result<Vec<Effect>, RuleError> {
        let Phase::Reveal { seat, slot } = s.phase else {
            return Err(RuleError::UnexpectedReveal);
        };
        let card = cards.get(slot).ok_or(RuleError::MissingCard(slot))?;
        if cards.len() != 1 {
            return Err(RuleError::UnexpectedReveal);
        }
        Ok(s.played(seat, slot, card))
    }

    fn view(&self, s: &ThreeTwoFiveState, seat: Seat, own: &PrivateHand) -> ThreeTwoFiveView {
        look(s, Some(seat), own)
    }

    fn public_view(&self, s: &ThreeTwoFiveState) -> Option<ThreeTwoFiveView> {
        Some(look(s, None, &PrivateHand::new()))
    }
}

/// What `seat` sees with its private cards `own`, or, for `None`, what an observer without
/// a seat sees: the same public state with no hand.
fn look(s: &ThreeTwoFiveState, seat: Option<Seat>, own: &PrivateHand) -> ThreeTwoFiveView {
    let size = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    let (turn, step) = match s.phase {
        Phase::Trump => (Some(s.chairs.five), Step::Trump),
        Phase::Pull => (s.pulls.first().map(|p| p.to), Step::Pull),
        Phase::Give { .. } => (s.pulls.first().map(|p| p.to), Step::Give),
        Phase::Play(t) => (Some(t), Step::Play),
        Phase::Reveal { .. } => (None, Step::Dealing),
        Phase::Over => (None, Step::Over),
    };
    ThreeTwoFiveView {
        deals: s.opts.deals,
        score: s.start.clone(),
        last_deal: s.last_deal.clone(),
        chairs: s.chairs,
        hand: seat
            .into_iter()
            .flat_map(|seat| s.hand(seat))
            .filter_map(|slot| own.get(slot).map(|card| (slot, card)))
            .collect(),
        hand_sizes: s.held.iter().map(|(&st, h)| (st, size(h.len()))).collect(),
        trump: s.trump,
        trick: s.trick.clone(),
        led: s.trick.first().map(|p| p.card.suit),
        winning: s.winning(),
        taken: s.taken.clone(),
        pulls: s.pulls.clone(),
        returns: s.returns.clone(),
        voids: s
            .voids
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(&st, v)| (st, v.clone()))
            .collect(),
        turn,
        step,
        tricks: s.tricks,
        last_trick: s.last_trick.clone(),
        result: s.result.clone(),
    }
}

#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;
