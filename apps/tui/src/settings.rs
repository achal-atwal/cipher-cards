//! The room settings form: on the Create screen, and for the host in the lobby.

use cipher_cards_core::{
    Coins, ConnectionLimit, GameMeta, RoomSettings, ShuffleRounds, StallTimeout,
};
use cipher_cards_registry::GameEntry;
use cipher_cards_session::presets::{
    expected_shuffle_time, soundness_bits, ShuffleChoice, ShufflePreset,
};

/// Rejoin timeouts offered, in seconds (FR-22).
pub const REJOIN_SECS: std::ops::RangeInclusive<u32> = 30..=300;
/// Step between offered rejoin timeouts.
pub const REJOIN_STEP: u32 = 30;
/// Step between offered stall timeouts, in seconds.
pub const STALL_STEP: u16 = 10;
/// Step between offered starting coins.
pub const COINS_STEP: u64 = 100;
/// Most starting coins offered.
pub const COINS_MAX: u64 = 100_000;

/// One row of the form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// The game.
    Game,
    /// The game's option with this index ([`GameEntry::fields`]).
    Option(usize),
    /// Shuffle security.
    Shuffle,
    /// Stall timeout.
    Stall,
    /// Rejoin timeout.
    Rejoin,
    /// Connection limit.
    Limit,
    /// Starting coins (coin games only).
    Coins,
}

/// Room settings being edited, one value per row; left/right change the focused row.
#[derive(Clone, Debug)]
pub struct SettingsForm {
    games: &'static [GameEntry],
    game: usize,
    options: Vec<usize>,
    /// Options no choice encodes to (another client's), kept until the game or an option
    /// changes.
    foreign_options: Option<Vec<u8>>,
    shuffle: Option<ShuffleRounds>,
    stall: StallTimeout,
    rejoin_secs: u32,
    limit: ConnectionLimit,
    coins: Coins,
    focus: usize,
}

impl SettingsForm {
    /// The defaults for the first of `games` (which must not be empty).
    pub fn new(games: &'static [GameEntry]) -> Self {
        let mut form = SettingsForm {
            games,
            game: 0,
            options: Vec::new(),
            foreign_options: None,
            shuffle: None,
            stall: StallTimeout::DEFAULT,
            rejoin_secs: 60,
            limit: ConnectionLimit::DEFAULT,
            coins: Coins::new(1000),
            focus: 0,
        };
        form.select_game(0);
        form
    }

    /// The form for a room's current settings; `None` if its game is not in `games`.
    pub fn from_settings(games: &'static [GameEntry], settings: &RoomSettings) -> Option<Self> {
        let game = games.iter().position(|e| e.meta().id() == &settings.game)?;
        let entry = &games[game];
        let (options, foreign_options) = match entry.decode(&settings.options) {
            Some(choices) => (choices, None),
            None => (entry.default_choices(), Some(settings.options.clone())),
        };
        Some(SettingsForm {
            games,
            game,
            options,
            foreign_options,
            shuffle: settings.shuffle_rounds,
            stall: settings.stall_timeout,
            rejoin_secs: settings.rejoin_timeout_secs,
            limit: settings.connection_limit,
            coins: settings.starting_coins,
            focus: 0,
        })
    }

    /// The selected game.
    pub fn entry(&self) -> &'static GameEntry {
        &self.games[self.game]
    }

    /// The selected game's description.
    pub fn meta(&self) -> GameMeta {
        self.entry().meta()
    }

    /// The rows shown, top to bottom.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::Game];
        rows.extend((0..self.entry().fields().len()).map(Row::Option));
        rows.extend([Row::Shuffle, Row::Stall, Row::Rejoin, Row::Limit]);
        if self.meta().uses_coins() {
            rows.push(Row::Coins);
        }
        rows
    }

    /// The focused row's index in [`rows`](Self::rows).
    pub fn focus(&self) -> usize {
        self.focus
    }

    /// Moves the focus by `delta` rows; `false` (and no move) past either end.
    pub fn move_focus(&mut self, delta: isize) -> bool {
        match self.focus.checked_add_signed(delta) {
            Some(f) if f < self.rows().len() => {
                self.focus = f;
                true
            }
            _ => false,
        }
    }

    /// Focuses the first (`false`) or last (`true`) row.
    pub fn focus_end(&mut self, last: bool) {
        self.focus = if last { self.rows().len() - 1 } else { 0 };
    }

    /// Changes the focused row's value one step down (`-1`) or up (`1`).
    pub fn change(&mut self, delta: i32) {
        let Some(row) = self.rows().get(self.focus).copied() else {
            return;
        };
        match row {
            Row::Game => {
                let n = self.games.len();
                let next = (self.game + n).wrapping_add_signed(delta as isize) % n;
                self.select_game(next);
            }
            Row::Option(i) => {
                let n = self.entry().fields()[i].choices.len();
                let next = (self.options[i] + n).wrapping_add_signed(delta as isize) % n;
                self.options[i] = next;
                self.foreign_options = None;
            }
            Row::Shuffle => {
                let meta = self.meta();
                let now = self.shuffle_choice().rounds();
                let next = if delta > 0 {
                    ShufflePreset::ALL.into_iter().find(|p| p.rounds() > now)
                } else {
                    ShufflePreset::ALL
                        .into_iter()
                        .rev()
                        .find(|p| p.rounds() < now)
                };
                if let Some(preset) = next {
                    self.shuffle = preset.setting_for(&meta);
                }
            }
            Row::Stall => {
                let secs = step_u16(self.stall.secs(), STALL_STEP, delta);
                let secs = secs.clamp(StallTimeout::MIN.secs(), StallTimeout::MAX.secs());
                self.stall = StallTimeout::new(secs).unwrap_or(self.stall);
            }
            Row::Rejoin => {
                let secs = if delta > 0 {
                    self.rejoin_secs.saturating_add(REJOIN_STEP)
                } else {
                    self.rejoin_secs.saturating_sub(REJOIN_STEP)
                };
                self.rejoin_secs = secs.clamp(*REJOIN_SECS.start(), *REJOIN_SECS.end());
            }
            Row::Limit => {
                let peers = if delta > 0 {
                    self.limit.peers().saturating_add(1)
                } else {
                    self.limit.peers().saturating_sub(1)
                };
                let peers = peers.clamp(self.meta().max_players(), ConnectionLimit::MAX.peers());
                self.limit = ConnectionLimit::new(peers).unwrap_or(self.limit);
            }
            Row::Coins => {
                let coins = if delta > 0 {
                    self.coins.get().saturating_add(COINS_STEP)
                } else {
                    self.coins.get().saturating_sub(COINS_STEP)
                };
                self.coins = Coins::new(coins.clamp(COINS_STEP, COINS_MAX));
            }
        }
    }

    fn select_game(&mut self, game: usize) {
        self.game = game;
        self.options = self.entry().default_choices();
        self.foreign_options = None;
        let floor = self.meta().max_players();
        if self.limit.peers() < floor {
            self.limit = ConnectionLimit::new(floor).unwrap_or(ConnectionLimit::MAX);
        }
    }

    /// The shuffle security the settings give the selected game.
    pub fn shuffle_choice(&self) -> ShuffleChoice {
        let rounds = self.shuffle.unwrap_or_else(|| self.meta().shuffle_rounds());
        ShufflePreset::of(rounds).map_or(ShuffleChoice::Custom(rounds), ShuffleChoice::Preset)
    }

    /// The settings, or why they cannot be built.
    pub fn settings(&self) -> Result<RoomSettings, String> {
        let options = match &self.foreign_options {
            Some(options) => options.clone(),
            None => self
                .entry()
                .encode(&self.options)
                .map_err(|e| e.to_string())?,
        };
        Ok(RoomSettings {
            game: self.meta().id().clone(),
            options,
            starting_coins: self.coins,
            rejoin_timeout_secs: self.rejoin_secs,
            shuffle_rounds: self.shuffle,
            stall_timeout: self.stall,
            connection_limit: self.limit,
        })
    }

    /// Each row's label, value and a hint, for a table of `players` (the expected shuffle
    /// time).
    pub fn lines(&self, players: u8) -> Vec<(String, String, String)> {
        let meta = self.meta();
        self.rows()
            .into_iter()
            .map(|row| match row {
                Row::Game => (
                    "Game".into(),
                    meta.name().to_owned(),
                    format!("{}-{} players", meta.min_players(), meta.max_players()),
                ),
                Row::Option(i) => {
                    let field = self.entry().fields()[i];
                    let value = match &self.foreign_options {
                        Some(_) => "Custom".to_owned(),
                        None => field.choices[self.options[i]].to_owned(),
                    };
                    (field.label.to_owned(), value, String::new())
                }
                Row::Shuffle => {
                    let choice = self.shuffle_choice();
                    let rounds = choice.rounds();
                    let mut value = choice.to_string();
                    if rounds == meta.shuffle_rounds() {
                        value.push_str(", game default");
                    }
                    let cards = self.entry().deck(&self.options).card_count();
                    let time = expected_shuffle_time(rounds, players.max(2), cards);
                    let hint = format!(
                        "cheat odds 2^-{}; shuffles take about {} for {} players",
                        soundness_bits(rounds),
                        seconds(time),
                        players.max(2)
                    );
                    ("Shuffle security".into(), value, hint)
                }
                Row::Stall => (
                    "Stall timeout".into(),
                    format!("{} s", self.stall.secs()),
                    "a player holding up the deal this long may be kicked".into(),
                ),
                Row::Rejoin => (
                    "Rejoin timeout".into(),
                    format!("{} s", self.rejoin_secs),
                    "a dropped player has this long to come back".into(),
                ),
                Row::Limit => (
                    "Connection limit".into(),
                    format!("{} peers", self.limit.peers()),
                    format!(
                        "players and watchers, the host included (at least {})",
                        meta.max_players()
                    ),
                ),
                Row::Coins => (
                    "Starting coins".into(),
                    self.coins.get().to_string(),
                    String::new(),
                ),
            })
            .collect()
    }
}

fn step_u16(value: u16, step: u16, delta: i32) -> u16 {
    if delta > 0 {
        value.saturating_add(step)
    } else {
        value.saturating_sub(step)
    }
}

/// "1.1 s", "12 s".
fn seconds(time: std::time::Duration) -> String {
    let tenths = time.as_millis().div_ceil(100);
    if tenths < 100 {
        format!("{}.{} s", tenths / 10, tenths % 10)
    } else {
        format!("{} s", tenths.div_ceil(10))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> SettingsForm {
        SettingsForm::new(cipher_cards_registry::all())
    }

    fn focus(form: &mut SettingsForm, row: Row) {
        form.focus = form.rows().iter().position(|r| *r == row).unwrap();
    }

    #[test]
    fn defaults_are_the_games_defaults() {
        let f = form();
        let s = f.settings().unwrap();
        assert_eq!(s.game.as_str(), "bluff");
        assert_eq!(s.shuffle_rounds, None);
        assert_eq!(s.stall_timeout, StallTimeout::DEFAULT);
        assert_eq!(s.connection_limit, ConnectionLimit::DEFAULT);
        assert_eq!(s.rejoin_timeout_secs, 60);
        assert_eq!(
            f.shuffle_choice(),
            ShuffleChoice::Preset(ShufflePreset::Low)
        );
        // Bluff uses no coins, so the row is hidden.
        assert!(!f.rows().contains(&Row::Coins));
        let lines = f.lines(10);
        let shuffle = lines.iter().find(|l| l.0 == "Shuffle security").unwrap();
        assert_eq!(shuffle.1, "Low (40 rounds), game default");
        assert!(
            shuffle.2.contains("2^-40") && shuffle.2.contains("1.1 s"),
            "{shuffle:?}"
        );
    }

    #[test]
    fn shuffle_presets_step_and_the_default_stores_none() {
        let mut f = form();
        focus(&mut f, Row::Shuffle);
        f.change(1);
        assert_eq!(
            f.settings().unwrap().shuffle_rounds.map(|r| r.get()),
            Some(80)
        );
        f.change(1);
        f.change(1);
        assert_eq!(
            f.settings().unwrap().shuffle_rounds.map(|r| r.get()),
            Some(256)
        );
        f.change(1);
        assert_eq!(
            f.shuffle_choice(),
            ShuffleChoice::Preset(ShufflePreset::Maximum)
        );
        for _ in 0..4 {
            f.change(-1);
        }
        assert_eq!(f.settings().unwrap().shuffle_rounds, None);
    }

    #[test]
    fn a_custom_count_is_shown_and_steps_to_the_nearest_preset() {
        let mut settings = form().settings().unwrap();
        settings.shuffle_rounds = Some(ShuffleRounds::new(100).unwrap());
        let mut f = SettingsForm::from_settings(cipher_cards_registry::all(), &settings).unwrap();
        assert_eq!(f.lines(4)[2].1, "Custom (100 rounds)");
        assert_eq!(f.settings().unwrap(), settings);
        focus(&mut f, Row::Shuffle);
        f.change(1);
        assert_eq!(
            f.shuffle_choice(),
            ShuffleChoice::Preset(ShufflePreset::High)
        );
        let mut f = SettingsForm::from_settings(cipher_cards_registry::all(), &settings).unwrap();
        focus(&mut f, Row::Shuffle);
        f.change(-1);
        assert_eq!(
            f.shuffle_choice(),
            ShuffleChoice::Preset(ShufflePreset::Medium)
        );
    }

    #[test]
    fn limits_stay_in_bounds() {
        let mut f = form();
        focus(&mut f, Row::Stall);
        for _ in 0..30 {
            f.change(1);
        }
        assert_eq!(f.settings().unwrap().stall_timeout, StallTimeout::MAX);
        for _ in 0..30 {
            f.change(-1);
        }
        assert_eq!(f.settings().unwrap().stall_timeout, StallTimeout::MIN);
        focus(&mut f, Row::Limit);
        for _ in 0..40 {
            f.change(-1);
        }
        // Never below a full Bluff table.
        assert_eq!(f.settings().unwrap().connection_limit.peers(), 10);
        for _ in 0..40 {
            f.change(1);
        }
        assert_eq!(f.settings().unwrap().connection_limit, ConnectionLimit::MAX);
        focus(&mut f, Row::Rejoin);
        for _ in 0..20 {
            f.change(1);
        }
        assert_eq!(f.settings().unwrap().rejoin_timeout_secs, 300);
    }

    #[test]
    fn game_options_round_trip() {
        let mut f = form();
        focus(&mut f, Row::Option(0));
        f.change(1);
        assert_eq!(f.lines(2)[1].1, "2 (104 cards)");
        let settings = f.settings().unwrap();
        let back = SettingsForm::from_settings(cipher_cards_registry::all(), &settings).unwrap();
        assert_eq!(back.settings().unwrap(), settings);
        // Two decks double the expected shuffle time.
        assert!(
            back.lines(10)[2].2.contains("2.2 s"),
            "{:?}",
            back.lines(10)
        );
        let mut foreign = settings;
        foreign.options = vec![7, 7];
        let f = SettingsForm::from_settings(cipher_cards_registry::all(), &foreign).unwrap();
        assert_eq!(f.lines(2)[1].1, "Custom");
        assert_eq!(f.settings().unwrap(), foreign);
    }

    #[test]
    fn seep_has_its_host_options() {
        let mut f = form();
        focus(&mut f, Row::Game);
        f.change(1);
        let lines = f.lines(2);
        let rows: Vec<(&str, &str)> = lines
            .iter()
            .map(|(label, value, _)| (label.as_str(), value.as_str()))
            .collect();
        for row in [
            ("Game", "Seep"),
            ("Lead for a baazi", "100 points"),
            ("Baazis to win", "1"),
            ("Under 9 points", "loses a baazi"),
            ("Scoring", "standard (10♦ scores 6)"),
            ("Houses", "any number"),
            ("Shuffle security", "Low (40 rounds), game default"),
        ] {
            assert!(rows.contains(&row), "{row:?} missing: {rows:?}");
        }
        assert!(!f.rows().contains(&Row::Coins));
        focus(&mut f, Row::Option(4));
        f.change(1);
        let settings = f.settings().unwrap();
        assert_eq!(settings.game.as_str(), "seep");
        let options: cipher_cards_seep::SeepOptions =
            postcard::from_bytes(&settings.options).unwrap();
        assert!(options.limited_houses);
        let back = SettingsForm::from_settings(cipher_cards_registry::all(), &settings).unwrap();
        assert_eq!(back.settings().unwrap(), settings);
    }

    #[test]
    fn seconds_round_up_to_tenths() {
        assert_eq!(seconds(std::time::Duration::from_millis(1081)), "1.1 s");
        assert_eq!(seconds(std::time::Duration::from_millis(40)), "0.1 s");
        assert_eq!(seconds(std::time::Duration::from_millis(12_300)), "13 s");
    }
}
