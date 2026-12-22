//! Card values, deal scoring and the running match score (baazi).

use std::collections::BTreeMap;

use cipher_cards_core::{Card, Rank, Seat, SlotId, Suit};
use serde::{Deserialize, Serialize};

/// Sweep bonus in the middle of a deal.
pub const SWEEP: u16 = 50;
/// A team scoring fewer points than this in a deal loses a baazi at once (if enabled).
pub const MINIMUM_POINTS: u16 = 9;
/// Cards a team must capture, more than half the pack, for the majority bonus.
const MAJORITY_CARDS: usize = 27;
/// The majority bonus in [`Scoring::CardMajority`].
const MAJORITY_BONUS: u16 = 4;

/// Capture value: ace 1, 2–10 face value, jack 11, queen 12, king 13.
pub fn capture_value(card: Card) -> u8 {
    match card.rank {
        Rank::Ace => 1,
        rank => rank.value(),
    }
}

/// How captured cards score. Both total 100 points per deal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scoring {
    /// Pagat's main rules: spades score their capture value, the other aces 1, 10♦ 6; a
    /// sweep on the first play scores 25.
    #[default]
    Standard,
    /// Pagat's "scoring variation" (Karan Juneja's page): 10♦ scores 2 and the team with
    /// more than 26 cards scores 4; a sweep on the first play scores the full 50.
    CardMajority,
}

impl Scoring {
    /// Points `card` is worth when captured.
    pub fn card_points(self, card: Card) -> u16 {
        match (card.suit, card.rank) {
            (Suit::Spades, _) => u16::from(capture_value(card)),
            (_, Rank::Ace) => 1,
            (Suit::Diamonds, Rank::Ten) => match self {
                Scoring::Standard => 6,
                Scoring::CardMajority => 2,
            },
            _ => 0,
        }
    }

    /// A sweep's bonus: `first` is the deal's first play, `last` its last.
    pub fn sweep_points(self, first: bool, last: bool) -> u16 {
        match (last, first, self) {
            (true, _, _) => 0,
            (false, true, Scoring::Standard) => SWEEP / 2,
            _ => SWEEP,
        }
    }
}

/// One of the two sides. With four players the partners sit opposite each other: seats in
/// even positions of the seat order (the bidder's side) are [`Team::A`]. With two players
/// each player is a side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Team {
    /// The side of the first seat (the first deal's bidder).
    A,
    /// The other side (the first deal's dealer).
    B,
}

impl Team {
    /// Index into per-team arrays: A is 0, B is 1.
    pub const fn index(self) -> usize {
        match self {
            Team::A => 0,
            Team::B => 1,
        }
    }

    /// The other side.
    pub const fn other(self) -> Team {
        match self {
            Team::A => Team::B,
            Team::B => Team::A,
        }
    }

    /// The side of the seat at `position` in seat order.
    pub const fn of_position(position: usize) -> Team {
        if position.is_multiple_of(2) {
            Team::A
        } else {
            Team::B
        }
    }
}

/// A sweep: `seat` cleared the floor on play `play` (0-based) for `points`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sweep {
    /// Seat that swept.
    pub seat: Seat,
    /// Play number in the deal, from 0.
    pub play: u8,
    /// Bonus scored (0 on the deal's last play).
    pub points: u16,
}

/// A finished deal's score.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DealResult {
    /// Cards each team captured, by [`Team::index`] (left-over loose cards included).
    pub captured: [BTreeMap<SlotId, Card>; 2],
    /// Cards no team scores: loose cards left when nobody captured, and houses left on the
    /// floor by both sides.
    pub unclaimed: BTreeMap<SlotId, Card>,
    /// Values of houses still on the floor at the end, which happens only if an owner broke
    /// the keep-a-card rule; their cards went to the side that owned none of them.
    pub forfeited_houses: Vec<u8>,
    /// Points for captured cards (majority bonus included).
    pub card_points: [u16; 2],
    /// Sweep bonuses.
    pub sweep_points: [u16; 2],
    /// Card points plus sweep bonuses.
    pub totals: [u16; 2],
    /// The match after this deal, starting from level (see [`SeepMatch`]).
    pub after: SeepMatch,
    /// The baazi this deal decided, if any.
    pub baazi: Option<Team>,
    /// Who deals next under the match rules.
    pub next_dealer: Seat,
}

/// Card and sweep points of a finished deal: `(card_points, sweep_points, totals)`.
pub(crate) fn score_deal(
    scoring: Scoring,
    captured: &[BTreeMap<SlotId, Card>; 2],
    sweeps: &[Vec<Sweep>; 2],
) -> ([u16; 2], [u16; 2], [u16; 2]) {
    let mut cards = [0u16; 2];
    let mut bonus = [0u16; 2];
    for team in [Team::A, Team::B] {
        let t = team.index();
        cards[t] = captured[t]
            .values()
            .map(|&c| scoring.card_points(c))
            .sum::<u16>();
        if scoring == Scoring::CardMajority && captured[t].len() >= MAJORITY_CARDS {
            cards[t] += MAJORITY_BONUS;
        }
        bonus[t] = sweeps[t]
            .iter()
            .fold(0u16, |sum, s| sum.saturating_add(s.points));
    }
    let totals = [
        cards[0].saturating_add(bonus[0]),
        cards[1].saturating_add(bonus[1]),
    ];
    (cards, bonus, totals)
}

/// Host-set match rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchRules {
    /// Lead that wins a baazi (pagat: 100).
    pub target_lead: u16,
    /// A side scoring under [`MINIMUM_POINTS`] in a deal loses a baazi at once.
    pub minimum_points: bool,
}

/// The running score between the sides across deals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeepMatch {
    /// Accumulated score difference: positive when [`Team::A`] leads.
    pub lead: i32,
    /// Baazis won by each side.
    pub baazis: [u16; 2],
    /// Seat that dealt the last deal.
    pub dealer: Seat,
}

impl SeepMatch {
    /// A level match whose first deal is dealt by `dealer`.
    pub const fn new(dealer: Seat) -> Self {
        SeepMatch {
            lead: 0,
            baazis: [0, 0],
            dealer,
        }
    }

    /// Records a deal's `totals` (by [`Team::index`]). `order` is the seat order. Returns
    /// the baazi it decided, if any, and updates the lead (reset after a baazi) and the
    /// dealer:
    /// - the dealer deals again while their side is behind or level, and otherwise the deal
    ///   passes to the next seat;
    /// - after a baazi the deal goes to the partner of whoever would have dealt, counting
    ///   the baazi winner as the leading side.
    pub fn record(&mut self, totals: [u16; 2], rules: MatchRules, order: &[Seat]) -> Option<Team> {
        let position = order.iter().position(|&s| s == self.dealer).unwrap_or(0);
        let dealer_team = Team::of_position(position);
        let short = [Team::A, Team::B]
            .into_iter()
            .find(|t| rules.minimum_points && totals[t.index()] < MINIMUM_POINTS);
        let baazi = match short {
            Some(loser) => Some(loser.other()),
            None => {
                self.lead += i32::from(totals[0]) - i32::from(totals[1]);
                (self.lead.unsigned_abs() >= u32::from(rules.target_lead))
                    .then_some(if self.lead > 0 { Team::A } else { Team::B })
            }
        };
        let dealer_leads = match baazi {
            Some(winner) => winner == dealer_team,
            None => match dealer_team {
                Team::A => self.lead > 0,
                Team::B => self.lead < 0,
            },
        };
        let len = order.len().max(1);
        let candidate = if dealer_leads {
            (position + 1) % len
        } else {
            position
        };
        let pick = match baazi {
            Some(_) => (candidate + 2) % len,
            None => candidate,
        };
        self.dealer = order.get(pick).copied().unwrap_or(self.dealer);
        if let Some(winner) = baazi {
            self.lead = 0;
            self.baazis[winner.index()] += 1;
        }
        baazi
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: MatchRules = MatchRules {
        target_lead: 100,
        minimum_points: true,
    };

    #[test]
    fn card_values_and_points_total_100() {
        let deck = cipher_cards_core::DeckSpec::SINGLE.cards();
        assert_eq!(capture_value(Card::new(Rank::Ace, Suit::Clubs)), 1);
        assert_eq!(capture_value(Card::new(Rank::King, Suit::Clubs)), 13);
        for scoring in [Scoring::Standard, Scoring::CardMajority] {
            let points: u16 = deck.iter().map(|&c| scoring.card_points(c)).sum();
            let bonus = match scoring {
                Scoring::Standard => 0,
                Scoring::CardMajority => MAJORITY_BONUS,
            };
            assert_eq!(points + bonus, 100, "{scoring:?}");
        }
        let scoring_cards = deck
            .iter()
            .filter(|&&c| Scoring::Standard.card_points(c) > 0)
            .count();
        assert_eq!(scoring_cards, 17);
        assert_eq!(Scoring::Standard.sweep_points(true, false), 25);
        assert_eq!(Scoring::CardMajority.sweep_points(true, false), 50);
        assert_eq!(Scoring::Standard.sweep_points(false, false), 50);
        assert_eq!(Scoring::Standard.sweep_points(false, true), 0);
    }

    #[test]
    fn deal_scores_add_sweeps_and_the_majority_bonus() {
        let deck = cipher_cards_core::DeckSpec::SINGLE.cards();
        let mut captured = [BTreeMap::new(), BTreeMap::new()];
        for (i, &card) in deck.iter().enumerate() {
            captured[usize::from(i >= 30)].insert(SlotId(i as u16), card);
        }
        let sweep = Sweep {
            seat: Seat(1),
            play: 5,
            points: 50,
        };
        let sweeps = [Vec::new(), vec![sweep]];
        let (cards, bonus, totals) = score_deal(Scoring::Standard, &captured, &sweeps);
        assert_eq!(cards[0] + cards[1], 100);
        assert_eq!(bonus, [0, 50]);
        assert_eq!(totals, [cards[0], cards[1] + 50]);
        let (cards, _, _) = score_deal(Scoring::CardMajority, &captured, &sweeps);
        assert_eq!(cards[0] + cards[1], 100);
    }

    /// Pagat's worked examples: players North, West, South, East in play order.
    #[test]
    fn pagat_match_examples() {
        let order = [Seat(0), Seat(1), Seat(2), Seat(3)];
        let (north, west, south, east) = (Seat(0), Seat(1), Seat(2), Seat(3));
        let ns = |diff: u16| [50 + diff / 2, 50 - diff / 2];
        let ew = |diff: u16| [50 - diff / 2, 50 + diff / 2];

        let mut m = SeepMatch::new(north);
        assert_eq!(m.record(ns(20), RULES, &order), None);
        assert_eq!((m.lead, m.dealer), (20, west));
        assert_eq!(m.record(ns(36), RULES, &order), None);
        assert_eq!((m.lead, m.dealer), (56, west));
        assert_eq!(m.record(ew(42), RULES, &order), None);
        assert_eq!((m.lead, m.dealer), (14, west));
        assert_eq!(m.record(ew(66), RULES, &order), None);
        assert_eq!((m.lead, m.dealer), (-52, south));
        assert_eq!(m.record(ew(54), RULES, &order), Some(Team::B));
        assert_eq!((m.lead, m.dealer, m.baazis), (0, north, [0, 1]));

        // Second example: North-South lead by 10, East deals, East-West win by 124.
        let mut m = SeepMatch {
            lead: 10,
            baazis: [0, 0],
            dealer: east,
        };
        assert_eq!(m.record([13, 137], RULES, &order), Some(Team::B));
        assert_eq!(m.dealer, south);

        // Third example: North-South lead by 99 but score only 5: an instant baazi.
        let mut m = SeepMatch {
            lead: 99,
            baazis: [0, 0],
            dealer: east,
        };
        assert_eq!(m.record([5, 92], RULES, &order), Some(Team::B));
        assert_eq!((m.lead, m.dealer), (0, south));
        let lenient = MatchRules {
            minimum_points: false,
            ..RULES
        };
        let mut m = SeepMatch {
            lead: 99,
            baazis: [0, 0],
            dealer: east,
        };
        assert_eq!(m.record([5, 92], lenient, &order), None);
        assert_eq!(m.lead, 12);
    }

    #[test]
    fn two_player_match() {
        let order = [Seat(0), Seat(1)];
        let mut m = SeepMatch::new(Seat(1));
        assert_eq!(m.record([40, 60], RULES, &order), None);
        assert_eq!((m.lead, m.dealer), (-20, Seat(0)));
        assert_eq!(m.record([10, 140], RULES, &order), Some(Team::B));
        // Seat 0's side lost: the deal would stay with seat 0, then goes to its "partner",
        // which with two players is seat 0 itself.
        assert_eq!(m.dealer, Seat(0));
    }
}
