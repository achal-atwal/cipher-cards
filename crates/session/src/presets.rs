//! Shuffle-security presets for room settings screens (architecture §9), shared by every
//! frontend so they all offer the same choices.
//!
//! `core` accepts any round count in `ShuffleRounds::MIN..=MAX`; the presets are only what
//! frontends offer. A room with another count (from another client) shows as
//! [`ShuffleChoice::Custom`].

use std::fmt;
use std::time::Duration;

use cipher_cards_core::{GameMeta, RoomSettings, ShuffleRounds};

/// A shuffle-security preset: a fixed count of cut-and-choose proof rounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShufflePreset {
    /// 40 rounds, the floor (Bluff's default).
    Low,
    /// 80 rounds (the default of other games).
    Medium,
    /// 128 rounds.
    High,
    /// 256 rounds, the most `core` allows.
    Maximum,
}

/// Proving and checking one round of one shuffle of one card, on the development VM (the
/// M2 benchmarks: a 52-card, 40-round shuffle and its check take about 109 ms).
const MICROS_PER_CARD_ROUND: u64 = 52;

impl ShufflePreset {
    /// Every preset, weakest first.
    pub const ALL: [ShufflePreset; 4] = [
        ShufflePreset::Low,
        ShufflePreset::Medium,
        ShufflePreset::High,
        ShufflePreset::Maximum,
    ];

    /// The preset's round count.
    pub fn rounds(self) -> ShuffleRounds {
        let rounds = match self {
            ShufflePreset::Low => 40,
            ShufflePreset::Medium => 80,
            ShufflePreset::High => 128,
            ShufflePreset::Maximum => 256,
        };
        ShuffleRounds::new(rounds).unwrap_or(ShuffleRounds::MIN)
    }

    /// The preset's name.
    pub fn label(self) -> &'static str {
        match self {
            ShufflePreset::Low => "Low",
            ShufflePreset::Medium => "Medium",
            ShufflePreset::High => "High",
            ShufflePreset::Maximum => "Maximum",
        }
    }

    /// The preset with exactly `rounds`, if any.
    pub fn of(rounds: ShuffleRounds) -> Option<ShufflePreset> {
        Self::ALL.into_iter().find(|p| p.rounds() == rounds)
    }

    /// Whether this preset is the game's default.
    pub fn is_default_for(self, meta: &GameMeta) -> bool {
        self.rounds() == meta.shuffle_rounds()
    }

    /// The `RoomSettings::shuffle_rounds` value for choosing this preset: `None` for the
    /// game's default, so the room keeps following the game.
    pub fn setting_for(self, meta: &GameMeta) -> Option<ShuffleRounds> {
        (!self.is_default_for(meta)).then(|| self.rounds())
    }
}

impl fmt::Display for ShufflePreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// What a room's shuffle security shows as: a preset, or another count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShuffleChoice {
    /// One of the presets.
    Preset(ShufflePreset),
    /// A count no preset has (set by another client).
    Custom(ShuffleRounds),
}

impl ShuffleChoice {
    /// The room's effective rounds for its game, as a choice.
    pub fn of(settings: &RoomSettings, meta: &GameMeta) -> ShuffleChoice {
        let rounds = settings.shuffle_rounds_for(meta);
        ShufflePreset::of(rounds).map_or(ShuffleChoice::Custom(rounds), ShuffleChoice::Preset)
    }

    /// The round count.
    pub fn rounds(self) -> ShuffleRounds {
        match self {
            ShuffleChoice::Preset(p) => p.rounds(),
            ShuffleChoice::Custom(r) => r,
        }
    }
}

impl fmt::Display for ShuffleChoice {
    /// "Low (40 rounds)" or "Custom (100 rounds)".
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ShuffleChoice::Preset(p) => write!(f, "{p} ({} rounds)", p.rounds().get()),
            ShuffleChoice::Custom(r) => write!(f, "Custom ({} rounds)", r.get()),
        }
    }
}

/// The chance a cheating shuffler goes undetected with `rounds`, as the exponent `k` of
/// `2^-k`.
pub fn soundness_bits(rounds: ShuffleRounds) -> u16 {
    rounds.get()
}

/// About how long a hand's shuffles take with `players` seats and `cards` cards: every
/// seat shuffles once in turn and the next checks it, on a desktop core like the
/// benchmark VM's (slower devices take a few times longer).
pub fn expected_shuffle_time(rounds: ShuffleRounds, players: u8, cards: u16) -> Duration {
    let micros = u64::from(players) * u64::from(cards) * u64::from(rounds.get());
    Duration::from_micros(micros * MICROS_PER_CARD_ROUND)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cipher_cards_core::testing::HighCard;
    use cipher_cards_core::{ConnectionLimit, GamePlugin, StallTimeout};

    fn meta(default: ShuffleRounds) -> GameMeta {
        HighCard::plugin().meta().with_shuffle_rounds(default)
    }

    fn settings(rounds: Option<u16>) -> RoomSettings {
        RoomSettings {
            game: cipher_cards_core::GameId::new("high-card").unwrap(),
            options: Vec::new(),
            starting_coins: cipher_cards_core::Coins::new(0),
            rejoin_timeout_secs: 60,
            shuffle_rounds: rounds.map(|r| ShuffleRounds::new(r).unwrap()),
            stall_timeout: StallTimeout::DEFAULT,
            connection_limit: ConnectionLimit::DEFAULT,
        }
    }

    #[test]
    fn presets_match_the_docs() {
        let rounds: Vec<u16> = ShufflePreset::ALL
            .iter()
            .map(|p| p.rounds().get())
            .collect();
        assert_eq!(rounds, [40, 80, 128, 256]);
        assert_eq!(ShufflePreset::Low.rounds(), ShuffleRounds::MIN);
        assert_eq!(ShufflePreset::Maximum.rounds(), ShuffleRounds::MAX);
        assert_eq!(ShufflePreset::Medium.rounds(), ShuffleRounds::DEFAULT);
        assert_eq!(soundness_bits(ShufflePreset::High.rounds()), 128);
    }

    #[test]
    fn the_game_default_is_stored_as_none() {
        let bluff_like = meta(ShuffleRounds::MIN);
        assert!(ShufflePreset::Low.is_default_for(&bluff_like));
        assert_eq!(ShufflePreset::Low.setting_for(&bluff_like), None);
        assert_eq!(
            ShufflePreset::Medium.setting_for(&bluff_like),
            Some(ShuffleRounds::DEFAULT)
        );
        let other = meta(ShuffleRounds::DEFAULT);
        assert_eq!(ShufflePreset::Medium.setting_for(&other), None);
        assert_eq!(
            ShufflePreset::Low.setting_for(&other),
            Some(ShuffleRounds::MIN)
        );
    }

    #[test]
    fn choices_show_presets_or_custom_counts() {
        let m = meta(ShuffleRounds::MIN);
        let low = ShuffleChoice::of(&settings(None), &m);
        assert_eq!(low, ShuffleChoice::Preset(ShufflePreset::Low));
        assert_eq!(low.to_string(), "Low (40 rounds)");
        let high = ShuffleChoice::of(&settings(Some(128)), &m);
        assert_eq!(high, ShuffleChoice::Preset(ShufflePreset::High));
        let custom = ShuffleChoice::of(&settings(Some(100)), &m);
        assert_eq!(custom.to_string(), "Custom (100 rounds)");
        assert_eq!(custom.rounds().get(), 100);
    }

    #[test]
    fn expected_times_follow_the_benchmarks() {
        // M2 benchmarks, 10 seats: 52 cards take 1.1 s at 40 rounds and 2.1 s at 80; 104
        // cards at 128 rounds 6.8 s.
        let ms = |r: u16, cards| {
            expected_shuffle_time(ShuffleRounds::new(r).unwrap(), 10, cards).as_millis()
        };
        assert_eq!(ms(40, 52), 1081);
        assert_eq!(ms(80, 52), 2163);
        assert_eq!(ms(128, 104), 6922);
    }
}
