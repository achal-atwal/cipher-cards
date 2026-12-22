//! The games this build can play, for frontends and nodes.
//!
//! [`all`] lists one [`GameEntry`] per game crate: its plugin plus a description of its host
//! options as a few fields with fixed choices ([`OptionField`]), so a frontend can draw the
//! room settings for any game without knowing its options type. Adding a game is one entry
//! in [`ENTRIES`] and one dependency line in this crate's `Cargo.toml`; frontends and nodes
//! pick it up from here.

use cipher_cards_bhabhi::{Bhabhi, BhabhiOptions, LastCard};
use cipher_cards_bluff::{Bluff, BluffOptions};
use cipher_cards_core::{Card, DeckSpec, GameId, GameMeta, GamePlugin, Rank, RuleError, Suit};
use cipher_cards_seep::{Scoring, Seep, SeepOptions};
use cipher_cards_three_two_five::{
    Exchange, ThreeTwoFive, ThreeTwoFiveOptions, DECK as THIRTY_CARDS,
};

/// One host option of a game, as a fixed list of choices (the first is the default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OptionField {
    /// What the option is, e.g. "Decks".
    pub label: &'static str,
    /// The choices, e.g. "1 (52 cards)"; never empty.
    pub choices: &'static [&'static str],
}

/// How a frontend orders a player's hand for the game: presentation only, the rules never
/// see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandOrder {
    /// By value, low to high, suits ♣ ♦ ♥ ♠ breaking ties.
    Rank {
        /// The ace sorts below the two (it counts 1), instead of above the king.
        ace_low: bool,
    },
    /// Grouped by suit ♠ ♥ ♣ ♦ (colours alternate), low to high within a suit, ace high.
    Suit,
}

impl HandOrder {
    /// The sort key of `card`: hands show cards in ascending key order.
    pub fn key(self, card: Card) -> (u8, u8) {
        match self {
            HandOrder::Rank { ace_low } => {
                let value = match card.rank {
                    Rank::Ace if ace_low => 1,
                    rank => rank.value(),
                };
                (value, card.suit.index())
            }
            HandOrder::Suit => {
                let group = match card.suit {
                    Suit::Spades => 0,
                    Suit::Hearts => 1,
                    Suit::Clubs => 2,
                    Suit::Diamonds => 3,
                };
                (group, card.rank.value())
            }
        }
    }

    /// Sorts `cards` into this order, by `tie` among equal cards (two decks).
    pub fn sort<T: Ord>(self, cards: &mut [(Card, T)]) {
        cards.sort_by(|(a, x), (b, y)| self.key(*a).cmp(&self.key(*b)).then(x.cmp(y)));
    }
}

/// A game this build can play: its plugin and how to build its options.
#[derive(Clone, Copy)]
pub struct GameEntry {
    plugin: fn() -> Box<dyn GamePlugin>,
    fields: &'static [OptionField],
    encode: fn(&[usize]) -> Result<Vec<u8>, RuleError>,
    deck: fn(&[usize]) -> DeckSpec,
    teams: fn(usize) -> usize,
    hand_order: HandOrder,
}

impl std::fmt::Debug for GameEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GameEntry")
            .field("game", self.meta().id())
            .field("fields", &self.fields)
            .finish_non_exhaustive()
    }
}

/// Option combinations [`GameEntry::decode`] tries at most.
const MAX_COMBINATIONS: usize = 4096;

impl GameEntry {
    /// A fresh plugin of the game, for a node's setup.
    pub fn plugin(&self) -> Box<dyn GamePlugin> {
        (self.plugin)()
    }

    /// The game's description.
    pub fn meta(&self) -> GameMeta {
        self.plugin().meta()
    }

    /// The host options, in the order [`encode`](Self::encode) takes their choices.
    pub fn fields(&self) -> &'static [OptionField] {
        self.fields
    }

    /// The default choice of every field (the first of each).
    pub fn default_choices(&self) -> Vec<usize> {
        vec![0; self.fields.len()]
    }

    /// The encoded options (`RoomSettings::options`) for one choice index per field.
    pub fn encode(&self, choices: &[usize]) -> Result<Vec<u8>, RuleError> {
        let valid = choices.len() == self.fields.len()
            && choices
                .iter()
                .zip(self.fields)
                .all(|(&c, f)| c < f.choices.len());
        if !valid {
            return Err(RuleError::InvalidOptions(format!(
                "choices {choices:?} do not fit the options of {}",
                self.meta().id()
            )));
        }
        (self.encode)(choices)
    }

    /// The encoded default options.
    pub fn default_options(&self) -> Result<Vec<u8>, RuleError> {
        self.encode(&self.default_choices())
    }

    /// The choices that encode to `options`, if any: how a frontend shows the options of a
    /// room it did not set up. `None` for options no combination of choices gives (another
    /// client's, say).
    pub fn decode(&self, options: &[u8]) -> Option<Vec<usize>> {
        let mut choices = self.default_choices();
        for _ in 0..MAX_COMBINATIONS {
            if self.encode(&choices).ok().as_deref() == Some(options) {
                return Some(choices);
            }
            // The next combination, counting with one digit per field.
            let mut carried = true;
            for (choice, field) in choices.iter_mut().zip(self.fields) {
                *choice += 1;
                if *choice < field.choices.len() {
                    carried = false;
                    break;
                }
                *choice = 0;
            }
            if carried {
                return None;
            }
        }
        None
    }

    /// The deck these choices play with (for the expected shuffle time).
    pub fn deck(&self, choices: &[usize]) -> DeckSpec {
        (self.deck)(choices)
    }

    /// How many partnerships `players` seated players form: 0 when everyone plays alone.
    /// With `k` teams, the player at position `p` in seat order is on team `p % k`, so
    /// moving players between seats changes the partnerships.
    pub fn teams(&self, players: usize) -> usize {
        (self.teams)(players)
    }

    /// The team (0-based) of the player at `position` in seat order among `players`, or
    /// `None` when the game has no teams at that count.
    pub fn team_of(&self, position: usize, players: usize) -> Option<usize> {
        match self.teams(players) {
            0 => None,
            k => Some(position % k),
        }
    }

    /// How frontends order a hand of this game.
    pub fn hand_order(&self) -> HandOrder {
        self.hand_order
    }
}

/// Every game, in the order frontends list them. Add a game with one entry here.
pub static ENTRIES: &[GameEntry] = &[
    GameEntry {
        plugin: || Box::new(Bluff::plugin()),
        fields: &[OptionField {
            label: "Decks",
            choices: &["1 (52 cards)", "2 (104 cards)"],
        }],
        encode: |choices| bluff_options(choices).to_bytes(),
        deck: |choices| bluff_options(choices).deck().unwrap_or(DeckSpec::SINGLE),
        teams: |_| 0,
        // Claims name a rank, so a player looks for runs of one value.
        hand_order: HandOrder::Rank { ace_low: false },
    },
    GameEntry {
        plugin: || Box::new(Seep::plugin()),
        fields: SEEP_FIELDS,
        encode: |choices| seep_options(choices).to_bytes(),
        deck: |_| DeckSpec::SINGLE,
        teams: |players| if players == 4 { 2 } else { 0 },
        // Captures add values with the ace as 1, so the hand reads as those sums.
        hand_order: HandOrder::Rank { ace_low: true },
    },
    GameEntry {
        plugin: || Box::new(Bhabhi::plugin()),
        fields: &[
            OptionField {
                label: "Last card wins a clean trick",
                choices: &[
                    "draw from the waste pile",
                    "draw from the next player",
                    "get away",
                ],
            },
            OptionField {
                label: "Taking the next hand",
                choices: &["not allowed", "the leader may take it"],
            },
        ],
        encode: |choices| bhabhi_options(choices).to_bytes(),
        deck: |_| DeckSpec::SINGLE,
        teams: |_| 0,
        // Players must follow the led suit, so they look for a suit, then its lowest card.
        hand_order: HandOrder::Suit,
    },
    GameEntry {
        plugin: || Box::new(ThreeTwoFive::plugin()),
        fields: &[
            OptionField {
                label: "Deals in a match",
                choices: &["6", "3", "9"],
            },
            OptionField {
                label: "Under quota",
                choices: &["pull cards next deal", "no exchange"],
            },
        ],
        encode: |choices| three_two_five_options(choices).to_bytes(),
        deck: |_| THIRTY_CARDS,
        teams: |_| 0,
        // Players must follow the led suit and count their trumps, so they look for suits.
        hand_order: HandOrder::Suit,
    },
];

/// Seep's host options, in [`seep_options`]'s order.
const SEEP_FIELDS: &[OptionField] = &[
    OptionField {
        label: "Lead for a baazi",
        choices: &["100 points", "50 points", "150 points", "200 points"],
    },
    OptionField {
        label: "Baazis to win",
        choices: &["1", "2", "3", "5"],
    },
    OptionField {
        label: "Under 9 points",
        choices: &["loses a baazi", "no penalty"],
    },
    OptionField {
        label: "Scoring",
        choices: &[
            "standard (10♦ scores 6)",
            "card majority (10♦ 2, 4 for 27+ cards)",
        ],
    },
    OptionField {
        label: "Houses",
        choices: &["any number", "at most two"],
    },
];

const SEEP_LEADS: [u16; 4] = [100, 50, 150, 200];
const SEEP_BAAZIS: [u8; 4] = [1, 2, 3, 5];

fn seep_options(choices: &[usize]) -> SeepOptions {
    let pick = |i: usize| choices.get(i).copied().unwrap_or(0);
    let defaults = SeepOptions::default();
    SeepOptions {
        target_lead: SEEP_LEADS
            .get(pick(0))
            .copied()
            .unwrap_or(defaults.target_lead),
        baazis: SEEP_BAAZIS.get(pick(1)).copied().unwrap_or(defaults.baazis),
        minimum_points: pick(2) == 0,
        scoring: if pick(3) == 1 {
            Scoring::CardMajority
        } else {
            Scoring::Standard
        },
        limited_houses: pick(4) == 1,
    }
}

fn bluff_options(choices: &[usize]) -> BluffOptions {
    match choices {
        [1] => BluffOptions { decks: 2 },
        _ => BluffOptions::default(),
    }
}

fn bhabhi_options(choices: &[usize]) -> BhabhiOptions {
    let pick = |i: usize| choices.get(i).copied().unwrap_or(0);
    BhabhiOptions {
        last_card: match pick(0) {
            1 => LastCard::DrawNext,
            2 => LastCard::GetAway,
            _ => LastCard::Waste,
        },
        take_hand: pick(1) == 1,
    }
}

const THREE_TWO_FIVE_DEALS: [u8; 3] = [6, 3, 9];

fn three_two_five_options(choices: &[usize]) -> ThreeTwoFiveOptions {
    let pick = |i: usize| choices.get(i).copied().unwrap_or(0);
    let defaults = ThreeTwoFiveOptions::default();
    ThreeTwoFiveOptions {
        deals: THREE_TWO_FIVE_DEALS
            .get(pick(0))
            .copied()
            .unwrap_or(defaults.deals),
        exchange: if pick(1) == 1 {
            Exchange::None
        } else {
            Exchange::Pull
        },
    }
}

/// Every game this build can play.
pub fn all() -> &'static [GameEntry] {
    ENTRIES
}

/// The game with this id.
pub fn get(id: &GameId) -> Option<&'static GameEntry> {
    ENTRIES.iter().find(|e| e.meta().id() == id)
}

/// A fresh plugin of every game, for `net::NodeSetup`.
pub fn plugins() -> Vec<Box<dyn GamePlugin>> {
    ENTRIES.iter().map(GameEntry::plugin).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_is_consistent() {
        let mut ids = std::collections::BTreeSet::new();
        for entry in all() {
            let meta = entry.meta();
            assert!(
                ids.insert(meta.id().clone()),
                "duplicate game {}",
                meta.id()
            );
            assert_eq!(get(meta.id()).map(GameEntry::meta), Some(meta.clone()));
            assert!(entry.fields().iter().all(|f| !f.choices.is_empty()));
            // Every combination's options create the game, and decode back to it.
            let mut seen = std::collections::BTreeSet::new();
            let mut choices = entry.default_choices();
            loop {
                let options = entry.encode(&choices).unwrap();
                entry.plugin().create(&options).unwrap();
                assert!(seen.insert(options.clone()), "two choices encode alike");
                assert_eq!(entry.decode(&options), Some(choices.clone()));
                let Some(i) =
                    (0..choices.len()).find(|&i| choices[i] + 1 < entry.fields()[i].choices.len())
                else {
                    break;
                };
                choices[i] += 1;
                choices[..i].fill(0);
            }
        }
        assert_eq!(plugins().len(), all().len());
    }

    #[test]
    fn bluff_options_and_decks() {
        let bluff = get(&GameId::new("bluff").unwrap()).unwrap();
        assert_eq!(bluff.fields()[0].label, "Decks");
        assert_eq!(
            bluff.default_options().unwrap(),
            BluffOptions::default().to_bytes().unwrap()
        );
        assert_eq!(bluff.deck(&[0]), DeckSpec::SINGLE);
        assert_eq!(bluff.deck(&[1]), DeckSpec::DOUBLE);
        assert_eq!(
            bluff.decode(&BluffOptions { decks: 2 }.to_bytes().unwrap()),
            Some(vec![1])
        );
        assert_eq!(bluff.decode(&[9, 9]), None);
        assert!(bluff.encode(&[2]).is_err());
        assert!(bluff.encode(&[]).is_err());
        assert!(get(&GameId::new("no-such-game").unwrap()).is_none());
    }

    #[test]
    fn seep_options_follow_the_choices() {
        let seep = get(&GameId::new("seep").unwrap()).unwrap();
        assert_eq!(
            seep.default_options().unwrap(),
            SeepOptions::default().to_bytes().unwrap()
        );
        let labels: Vec<&str> = seep.fields().iter().map(|f| f.label).collect();
        assert_eq!(
            labels,
            [
                "Lead for a baazi",
                "Baazis to win",
                "Under 9 points",
                "Scoring",
                "Houses"
            ]
        );
        let custom = SeepOptions {
            target_lead: 50,
            baazis: 3,
            minimum_points: false,
            scoring: Scoring::CardMajority,
            limited_houses: true,
        };
        assert_eq!(
            seep.encode(&[1, 2, 1, 1, 1]).unwrap(),
            custom.to_bytes().unwrap()
        );
        assert_eq!(
            seep.decode(&custom.to_bytes().unwrap()),
            Some(vec![1, 2, 1, 1, 1])
        );
        assert_eq!(seep.deck(&[0; 5]), DeckSpec::SINGLE);
        assert_eq!(seep.meta().max_players(), 4);
    }

    #[test]
    fn partnerships_follow_seat_order() {
        let seep = get(&GameId::new("seep").unwrap()).unwrap();
        assert_eq!(seep.teams(2), 0);
        assert_eq!(seep.team_of(1, 2), None);
        assert_eq!(seep.teams(4), 2);
        for position in 0..4 {
            assert_eq!(
                seep.team_of(position, 4),
                Some(cipher_cards_seep::Team::of_position(position).index())
            );
        }
        let bluff = get(&GameId::new("bluff").unwrap()).unwrap();
        assert!((2..=10).all(|n| bluff.teams(n) == 0));
        let bhabhi = get(&GameId::new("bhabhi").unwrap()).unwrap();
        assert!((3..=10).all(|n| bhabhi.teams(n) == 0));
        let three_two_five = get(&GameId::new("three-two-five").unwrap()).unwrap();
        assert_eq!(three_two_five.teams(3), 0);
    }

    #[test]
    fn three_two_five_options_follow_the_choices() {
        let game = get(&GameId::new("three-two-five").unwrap()).unwrap();
        assert_eq!(
            game.default_options().unwrap(),
            ThreeTwoFiveOptions::default().to_bytes().unwrap()
        );
        let labels: Vec<&str> = game.fields().iter().map(|f| f.label).collect();
        assert_eq!(labels, ["Deals in a match", "Under quota"]);
        let custom = ThreeTwoFiveOptions {
            deals: 9,
            exchange: Exchange::None,
        };
        assert_eq!(game.encode(&[2, 1]).unwrap(), custom.to_bytes().unwrap());
        assert_eq!(game.decode(&custom.to_bytes().unwrap()), Some(vec![2, 1]));
        assert_eq!(game.deck(&[0, 0]), THIRTY_CARDS);
        assert_eq!(game.deck(&[0, 0]).card_count(), 30);
        assert_eq!(game.meta().name(), "3-2-5");
        assert_eq!(
            (game.meta().min_players(), game.meta().max_players()),
            (3, 3)
        );
    }

    #[test]
    fn bhabhi_options_follow_the_choices() {
        let bhabhi = get(&GameId::new("bhabhi").unwrap()).unwrap();
        assert_eq!(
            bhabhi.default_options().unwrap(),
            BhabhiOptions::default().to_bytes().unwrap()
        );
        let labels: Vec<&str> = bhabhi.fields().iter().map(|f| f.label).collect();
        assert_eq!(
            labels,
            ["Last card wins a clean trick", "Taking the next hand"]
        );
        for (choice, last_card) in [
            (0, LastCard::Waste),
            (1, LastCard::DrawNext),
            (2, LastCard::GetAway),
        ] {
            for (take, take_hand) in [(0, false), (1, true)] {
                let opts = BhabhiOptions {
                    last_card,
                    take_hand,
                }
                .to_bytes()
                .unwrap();
                assert_eq!(bhabhi.encode(&[choice, take]).unwrap(), opts);
                assert_eq!(bhabhi.decode(&opts), Some(vec![choice, take]));
                assert_eq!(bhabhi.deck(&[choice, take]), DeckSpec::SINGLE);
            }
        }
        assert_eq!(
            (bhabhi.meta().min_players(), bhabhi.meta().max_players()),
            (3, 10)
        );
    }

    #[test]
    fn hands_sort_in_each_games_order() {
        use Rank::{Ace, King, Ten, Two};
        use Suit::{Clubs, Diamonds, Hearts, Spades};
        let hand = || {
            [
                (Ace, Spades),
                (Two, Hearts),
                (King, Clubs),
                (Ace, Diamonds),
                (Two, Spades),
                (Ten, Hearts),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, (rank, suit))| (Card::new(rank, suit), i))
            .collect::<Vec<_>>()
        };
        let shown = |order: HandOrder| {
            let mut cards = hand();
            order.sort(&mut cards);
            cards
                .into_iter()
                .map(|(c, _)| c.to_string())
                .collect::<Vec<_>>()
        };
        let order_of = |id: &str| get(&GameId::new(id).unwrap()).unwrap().hand_order();
        assert_eq!(
            shown(order_of("bluff")),
            ["2♥", "2♠", "10♥", "K♣", "A♦", "A♠"]
        );
        assert_eq!(
            shown(order_of("seep")),
            ["A♦", "A♠", "2♥", "2♠", "10♥", "K♣"]
        );
        assert_eq!(
            shown(order_of("bhabhi")),
            ["2♠", "A♠", "2♥", "10♥", "K♣", "A♦"]
        );
        assert_eq!(order_of("three-two-five"), HandOrder::Suit);
        // Equal cards (two decks) keep their tie order.
        let five = Card::new(Rank::Five, Clubs);
        let mut two = vec![(five, 3), (five, 1)];
        HandOrder::Suit.sort(&mut two);
        assert_eq!(two, [(five, 1), (five, 3)]);
    }

    /// The links UIs show are the sources each game's rules doc cites, in the same order.
    #[test]
    fn rule_sources_match_the_rules_docs() {
        let docs = [
            ("bluff", include_str!("../../../docs/games/bluff.md")),
            ("seep", include_str!("../../../docs/games/seep.md")),
            ("bhabhi", include_str!("../../../docs/games/bhabhi.md")),
            (
                "three-two-five",
                include_str!("../../../docs/games/three-two-five.md"),
            ),
        ];
        assert_eq!(docs.len(), all().len());
        for (id, doc) in docs {
            let meta = get(&GameId::new(id).unwrap()).unwrap().meta();
            let cited = doc.split("## Sources").nth(1).unwrap_or_default();
            let urls: Vec<&str> = cited
                .split("](")
                .skip(1)
                .filter_map(|rest| rest.split_once(") ").or(rest.split_once(")\n")))
                .map(|(url, _)| url)
                .collect();
            let shown: Vec<&str> = meta.sources().iter().map(|s| s.url()).collect();
            assert!(!shown.is_empty(), "{id} cites no sources");
            assert_eq!(shown, urls, "{id}");
        }
    }
}
