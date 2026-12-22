//! Static description of a game ([`GameMeta`]), its identifier ([`GameId`]) and the
//! sources its rules follow ([`RuleSource`]).

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::deck::DeckSpec;

/// Fewest players any game may allow (requirements §4: all games need at least 2).
pub const MIN_PLAYERS: u8 = 2;

/// Rounds of the mental-poker shuffle proof (cut-and-choose: soundness `2^-k`, cost linear
/// in `k`). Each game declares a default ([`GameMeta::shuffle_rounds`]); the host may
/// override it in the lobby ([`RoomSettings::shuffle_rounds`](crate::RoomSettings)); the
/// effective value ([`Room::shuffle_rounds`](crate::Room::shuffle_rounds)) reaches every
/// dealer, so all peers prove and verify with the same `k`.
///
/// Always within [`MIN`](Self::MIN)`..=`[`MAX`](Self::MAX), checked on construction and
/// on deserialization. Serialized as a `u16`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct ShuffleRounds(u16);

impl ShuffleRounds {
    /// Hard floor: `2^-40` soundness. Fiat–Shamir grinding costs about `2^k` shuffles
    /// during the hand, so fewer rounds are unsafe even for low-stakes games.
    pub const MIN: ShuffleRounds = ShuffleRounds(40);
    /// Recommended default (`2^-80`), for games without a lower declared default.
    pub const DEFAULT: ShuffleRounds = ShuffleRounds(80);
    /// Cap on verifier work.
    pub const MAX: ShuffleRounds = ShuffleRounds(256);

    /// `rounds`, if within [`MIN`](Self::MIN)`..=`[`MAX`](Self::MAX).
    pub fn new(rounds: u16) -> Result<Self, MetaError> {
        if (Self::MIN.0..=Self::MAX.0).contains(&rounds) {
            Ok(ShuffleRounds(rounds))
        } else {
            Err(MetaError::ShuffleRounds(rounds))
        }
    }

    /// The round count.
    pub const fn get(self) -> u16 {
        self.0
    }
}

impl Default for ShuffleRounds {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u16> for ShuffleRounds {
    type Error = MetaError;

    fn try_from(rounds: u16) -> Result<Self, Self::Error> {
        ShuffleRounds::new(rounds)
    }
}

impl From<ShuffleRounds> for u16 {
    fn from(rounds: ShuffleRounds) -> Self {
        rounds.0
    }
}

impl fmt::Display for ShuffleRounds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} rounds", self.0)
    }
}

/// How long a hand's mental-poker dealing may wait on a seat before the other seats may
/// kick it for stalling ([`RoomSettings::stall_timeout`](crate::RoomSettings)). Data only:
/// the room never reads a clock; each session times stalls itself.
///
/// Always within [`MIN`](Self::MIN)`..=`[`MAX`](Self::MAX) seconds, checked on
/// construction and on deserialization. Serialized as a `u16` of seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct StallTimeout(u16);

impl StallTimeout {
    /// Hard floor: one stage of a slow, large hand (a 104-card shuffle at 256 rounds, its
    /// proof and its verification, on a slow device) must fit with room to spare.
    pub const MIN: StallTimeout = StallTimeout(30);
    /// Default: one minute.
    pub const DEFAULT: StallTimeout = StallTimeout(60);
    /// Cap: a stalling seat holds the table for at most three minutes per stage.
    pub const MAX: StallTimeout = StallTimeout(180);

    /// `secs` seconds, if within [`MIN`](Self::MIN)`..=`[`MAX`](Self::MAX).
    pub fn new(secs: u16) -> Result<Self, MetaError> {
        if (Self::MIN.0..=Self::MAX.0).contains(&secs) {
            Ok(StallTimeout(secs))
        } else {
            Err(MetaError::StallTimeout(secs))
        }
    }

    /// The timeout in seconds.
    pub const fn secs(self) -> u16 {
        self.0
    }
}

impl Default for StallTimeout {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u16> for StallTimeout {
    type Error = MetaError;

    fn try_from(secs: u16) -> Result<Self, Self::Error> {
        StallTimeout::new(secs)
    }
}

impl From<StallTimeout> for u16 {
    fn from(timeout: StallTimeout) -> Self {
        timeout.0
    }
}

impl fmt::Display for StallTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} s", self.0)
    }
}

/// How many peers a room holds at once
/// ([`RoomSettings::connection_limit`](crate::RoomSettings)), counted like seats: the host
/// itself plus every peer connected to it, players (seated or pending), joiners still
/// syncing and spectators alike, each counted once however many connections it opens.
/// It caps the host's fan-out; seats are capped by [`GameMeta`] and
/// [`MAX_SEATS`](crate::MAX_SEATS). Data only: the room never sees connections; the
/// network layer enforces it, keeping a place for every seated player who is away so a
/// spectator cannot take it.
///
/// Always within [`MIN`](Self::MIN)`..=`[`MAX`](Self::MAX), checked on construction and
/// on deserialization, and never below the room's game's
/// [`max_players`](GameMeta::max_players) ([`check`](Self::check)), so a full table always
/// fits. Serialized as a `u8`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct ConnectionLimit(u8);

impl ConnectionLimit {
    /// Hard floor of the type: the smallest table ([`MIN_PLAYERS`]). A room's own floor
    /// is its game's [`max_players`](GameMeta::max_players) ([`check`](Self::check)).
    pub const MIN: ConnectionLimit = ConnectionLimit(MIN_PLAYERS);
    /// Default: a full table ([`MAX_SEATS`](crate::MAX_SEATS)) plus 7 spectators.
    pub const DEFAULT: ConnectionLimit = ConnectionLimit(17);
    /// Cap, the host included: the host uploads every logged message (a shuffle can be
    /// about 1 MiB) to every other peer.
    pub const MAX: ConnectionLimit = ConnectionLimit(32);

    /// `peers`, if within [`MIN`](Self::MIN)`..=`[`MAX`](Self::MAX).
    pub fn new(peers: u8) -> Result<Self, MetaError> {
        if (Self::MIN.0..=Self::MAX.0).contains(&peers) {
            Ok(ConnectionLimit(peers))
        } else {
            Err(MetaError::ConnectionLimit(peers))
        }
    }

    /// The limit in peers, the host included.
    pub const fn peers(self) -> u8 {
        self.0
    }

    /// Refuses a limit below `meta`'s [`max_players`](GameMeta::max_players): a full table
    /// of that game must fit.
    pub fn check(self, meta: &GameMeta) -> Result<(), MetaError> {
        if self.0 < meta.max_players() {
            return Err(MetaError::ConnectionLimitBelowPlayers {
                limit: self.0,
                max_players: meta.max_players(),
            });
        }
        Ok(())
    }
}

impl Default for ConnectionLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u8> for ConnectionLimit {
    type Error = MetaError;

    fn try_from(peers: u8) -> Result<Self, Self::Error> {
        ConnectionLimit::new(peers)
    }
}

impl From<ConnectionLimit> for u8 {
    fn from(limit: ConnectionLimit) -> Self {
        limit.0
    }
}

impl fmt::Display for ConnectionLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} peers", self.0)
    }
}

/// Errors from building a [`GameMeta`] or checking a player count against it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Error)]
pub enum MetaError {
    /// Game ids are non-empty and use only `a-z`, `0-9` and `-`.
    #[error("invalid game id {0:?}: use non-empty lowercase a-z, 0-9 and '-'")]
    InvalidGameId(String),
    /// The display name is empty.
    #[error("game display name is empty")]
    EmptyName,
    /// `min_players` is below [`MIN_PLAYERS`] or above `max_players`.
    #[error("invalid player range {min}..={max} (minimum is {MIN_PLAYERS})")]
    InvalidPlayerRange {
        /// Declared minimum.
        min: u8,
        /// Declared maximum.
        max: u8,
    },
    /// Fewer players than the game needs.
    #[error("{count} players is too few (minimum {min})")]
    TooFewPlayers {
        /// Players present.
        count: usize,
        /// Game minimum.
        min: u8,
    },
    /// More players than the game allows.
    #[error("{count} players is too many (maximum {max})")]
    TooManyPlayers {
        /// Players present.
        count: usize,
        /// Game maximum.
        max: u8,
    },
    /// A rule source without a title or with a URL that is not `http(s)://`.
    #[error("invalid rule source {0:?}: needs a title and an http(s) URL")]
    InvalidRuleSource(String),
    /// A shuffle round count outside [`ShuffleRounds::MIN`]`..=`[`ShuffleRounds::MAX`].
    #[error("{0} shuffle rounds is outside 40..=256")]
    ShuffleRounds(u16),
    /// A stall timeout outside [`StallTimeout::MIN`]`..=`[`StallTimeout::MAX`] seconds.
    #[error("a {0} s stall timeout is outside 30..=180 s")]
    StallTimeout(u16),
    /// A connection limit outside [`ConnectionLimit::MIN`]`..=`[`ConnectionLimit::MAX`].
    #[error("a limit of {0} peers is outside 2..=32")]
    ConnectionLimit(u8),
    /// A connection limit below the game's maximum player count.
    #[error("a limit of {limit} peers cannot hold a full table of {max_players} players")]
    ConnectionLimitBelowPlayers {
        /// The limit, in peers.
        limit: u8,
        /// The game's maximum player count.
        max_players: u8,
    },
}

/// Stable, machine-readable game identifier, e.g. `bluff` or `teen-patti`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct GameId(String);

impl GameId {
    /// Validates and wraps `id`.
    pub fn new(id: impl Into<String>) -> Result<Self, MetaError> {
        let id = id.into();
        let valid = !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if valid {
            Ok(GameId(id))
        } else {
            Err(MetaError::InvalidGameId(id))
        }
    }

    /// The id as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for GameId {
    type Error = MetaError;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        GameId::new(id)
    }
}

impl From<GameId> for String {
    fn from(id: GameId) -> Self {
        id.0
    }
}

impl fmt::Display for GameId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A published description of a game's rules that an implementation follows, for UIs to cite
/// (title, link, and what was taken from it or how the implementation differs).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "RuleSourceFields")]
pub struct RuleSource {
    title: String,
    url: String,
    note: String,
}

/// Unvalidated mirror of [`RuleSource`] for deserialization; field order must match.
#[derive(Deserialize)]
struct RuleSourceFields {
    title: String,
    url: String,
    note: String,
}

impl TryFrom<RuleSourceFields> for RuleSource {
    type Error = MetaError;

    fn try_from(f: RuleSourceFields) -> Result<Self, Self::Error> {
        RuleSource::new(f.title, f.url, f.note)
    }
}

impl RuleSource {
    /// Builds a source. `title` must be non-blank and `url` must start with `https://` or
    /// `http://`; `note` may be empty.
    pub fn new(
        title: impl Into<String>,
        url: impl Into<String>,
        note: impl Into<String>,
    ) -> Result<Self, MetaError> {
        let (title, url, note) = (title.into(), url.into(), note.into());
        let url_ok = ["https://", "http://"]
            .iter()
            .any(|scheme| url.len() > scheme.len() && url.starts_with(scheme));
        if title.trim().is_empty() || !url_ok {
            return Err(MetaError::InvalidRuleSource(format!("{title} <{url}>")));
        }
        Ok(RuleSource { title, url, note })
    }

    /// Title of the page or book, e.g. `pagat.com: I Doubt It`.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Link to the source.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// What the implementation takes from this source, or how it differs.
    pub fn note(&self) -> &str {
        &self.note
    }
}

/// What the room and UIs need to know about a game before a hand starts.
///
/// Invariants (checked by [`new`](Self::new) and on deserialization): valid id, non-empty
/// name, `MIN_PLAYERS <= min_players <= max_players`, valid [`RuleSource`]s.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "GameMetaFields")]
pub struct GameMeta {
    id: GameId,
    name: String,
    min_players: u8,
    max_players: u8,
    uses_coins: bool,
    deck: DeckSpec,
    sources: Vec<RuleSource>,
    shuffle_rounds: ShuffleRounds,
}

/// Unvalidated mirror of [`GameMeta`] for deserialization; field order must match.
#[derive(Deserialize)]
struct GameMetaFields {
    id: GameId,
    name: String,
    min_players: u8,
    max_players: u8,
    uses_coins: bool,
    deck: DeckSpec,
    sources: Vec<RuleSource>,
    shuffle_rounds: ShuffleRounds,
}

impl TryFrom<GameMetaFields> for GameMeta {
    type Error = MetaError;

    fn try_from(f: GameMetaFields) -> Result<Self, Self::Error> {
        GameMeta::new(
            f.id,
            f.name,
            f.min_players,
            f.max_players,
            f.uses_coins,
            f.deck,
        )
        .map(|meta| {
            meta.with_sources(f.sources)
                .with_shuffle_rounds(f.shuffle_rounds)
        })
    }
}

impl GameMeta {
    /// Builds and validates a game description, with no rule sources (add them with
    /// [`with_sources`](Self::with_sources)).
    pub fn new(
        id: GameId,
        name: impl Into<String>,
        min_players: u8,
        max_players: u8,
        uses_coins: bool,
        deck: DeckSpec,
    ) -> Result<Self, MetaError> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err(MetaError::EmptyName);
        }
        if min_players < MIN_PLAYERS || min_players > max_players {
            return Err(MetaError::InvalidPlayerRange {
                min: min_players,
                max: max_players,
            });
        }
        Ok(GameMeta {
            id,
            name,
            min_players,
            max_players,
            uses_coins,
            deck,
            sources: Vec::new(),
            shuffle_rounds: ShuffleRounds::DEFAULT,
        })
    }

    /// The same description citing `sources` (already validated by [`RuleSource::new`]).
    pub fn with_sources(mut self, sources: Vec<RuleSource>) -> Self {
        self.sources = sources;
        self
    }

    /// The same description with another default shuffle round count (the default is
    /// [`ShuffleRounds::DEFAULT`]).
    pub fn with_shuffle_rounds(mut self, rounds: ShuffleRounds) -> Self {
        self.shuffle_rounds = rounds;
        self
    }

    /// Stable game identifier.
    pub fn id(&self) -> &GameId {
        &self.id
    }

    /// Human-readable name, e.g. `Teen Patti`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Fewest players needed to start or continue.
    pub fn min_players(&self) -> u8 {
        self.min_players
    }

    /// Most players allowed.
    pub fn max_players(&self) -> u8 {
        self.max_players
    }

    /// Whether the game uses virtual coins (FR-14).
    pub fn uses_coins(&self) -> bool {
        self.uses_coins
    }

    /// Default deck; host options may select another (e.g. Bluff with 104 cards).
    pub fn deck(&self) -> DeckSpec {
        self.deck
    }

    /// Published rules this implementation follows, in citation order; shown by UIs next to
    /// the game's rules doc (`docs/games/<id>.md`). Empty for test games.
    pub fn sources(&self) -> &[RuleSource] {
        &self.sources
    }

    /// Default mental-poker shuffle proof rounds for this game, used unless the host
    /// overrides it in the lobby. Low-stakes games may declare the floor (Bluff: 40);
    /// games where hidden cards decide coins keep [`ShuffleRounds::DEFAULT`] (poker: 80).
    pub fn shuffle_rounds(&self) -> ShuffleRounds {
        self.shuffle_rounds
    }

    /// Checks that `count` players fits `min_players..=max_players`.
    pub fn check_players(&self, count: usize) -> Result<(), MetaError> {
        if count < usize::from(self.min_players) {
            Err(MetaError::TooFewPlayers {
                count,
                min: self.min_players,
            })
        } else if count > usize::from(self.max_players) {
            Err(MetaError::TooManyPlayers {
                count,
                max: self.max_players,
            })
        } else {
            Ok(())
        }
    }
}

impl fmt::Display for GameMeta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}", self.name, self.min_players)?;
        if self.max_players != self.min_players {
            write!(f, "–{}", self.max_players)?;
        }
        f.write_str(" players)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bluff() -> GameMeta {
        GameMeta::new(
            GameId::new("bluff").unwrap(),
            "Bluff",
            2,
            10,
            false,
            DeckSpec::SINGLE,
        )
        .unwrap()
    }

    #[test]
    fn game_id_validation() {
        assert_eq!(GameId::new("teen-patti").unwrap().as_str(), "teen-patti");
        assert!(GameId::new("seep2").is_ok());
        for bad in ["", "Bluff", "teen patti", "poker!", "ñ"] {
            assert_eq!(
                GameId::new(bad),
                Err(MetaError::InvalidGameId(bad.to_owned()))
            );
        }
    }

    #[test]
    fn meta_validation() {
        let id = || GameId::new("x").unwrap();
        assert_eq!(
            GameMeta::new(id(), " ", 2, 4, false, DeckSpec::SINGLE),
            Err(MetaError::EmptyName)
        );
        assert_eq!(
            GameMeta::new(id(), "X", 1, 4, false, DeckSpec::SINGLE),
            Err(MetaError::InvalidPlayerRange { min: 1, max: 4 })
        );
        assert_eq!(
            GameMeta::new(id(), "X", 5, 4, false, DeckSpec::SINGLE),
            Err(MetaError::InvalidPlayerRange { min: 5, max: 4 })
        );
        assert!(GameMeta::new(id(), "X", 2, 2, true, DeckSpec::DOUBLE).is_ok());
    }

    #[test]
    fn accessors() {
        let m = bluff();
        assert_eq!(m.id().as_str(), "bluff");
        assert_eq!(m.name(), "Bluff");
        assert_eq!((m.min_players(), m.max_players()), (2, 10));
        assert!(!m.uses_coins());
        assert_eq!(m.deck(), DeckSpec::SINGLE);
        assert!(m.sources().is_empty());
    }

    #[test]
    fn rule_sources() {
        let src =
            RuleSource::new("pagat.com: Cheat", "https://www.pagat.com/x.html", "base").unwrap();
        assert_eq!(
            (src.title(), src.url(), src.note()),
            ("pagat.com: Cheat", "https://www.pagat.com/x.html", "base")
        );
        for (title, url) in [(" ", "https://a.b"), ("T", "ftp://a.b"), ("T", "https://")] {
            assert!(matches!(
                RuleSource::new(title, url, ""),
                Err(MetaError::InvalidRuleSource(_))
            ));
        }
        let m = bluff().with_sources(vec![src.clone()]);
        assert_eq!(m.sources(), [src]);
        let bytes = postcard::to_allocvec(&m).unwrap();
        assert_eq!(postcard::from_bytes::<GameMeta>(&bytes).unwrap(), m);
    }

    #[test]
    fn player_count_check() {
        let m = bluff();
        assert_eq!(
            m.check_players(1),
            Err(MetaError::TooFewPlayers { count: 1, min: 2 })
        );
        assert_eq!(m.check_players(2), Ok(()));
        assert_eq!(m.check_players(10), Ok(()));
        assert_eq!(
            m.check_players(11),
            Err(MetaError::TooManyPlayers { count: 11, max: 10 })
        );
    }

    #[test]
    fn display() {
        assert_eq!(bluff().to_string(), "Bluff (2–10 players)");
        let duel = GameMeta::new(
            GameId::new("duel").unwrap(),
            "Duel",
            2,
            2,
            false,
            DeckSpec::SINGLE,
        )
        .unwrap();
        assert_eq!(duel.to_string(), "Duel (2 players)");
        assert_eq!(
            MetaError::TooFewPlayers { count: 1, min: 3 }.to_string(),
            "1 players is too few (minimum 3)"
        );
    }

    #[test]
    fn serde_round_trip() {
        let m = bluff();
        let bytes = postcard::to_allocvec(&m).unwrap();
        assert_eq!(postcard::from_bytes::<GameMeta>(&bytes).unwrap(), m);

        let id = GameId::new("teen-patti").unwrap();
        let bytes = postcard::to_allocvec(&id).unwrap();
        assert_eq!(postcard::from_bytes::<GameId>(&bytes).unwrap(), id);
    }

    #[test]
    fn deserializing_invalid_meta_fails() {
        #[derive(Serialize)]
        struct Raw<'a>(
            &'a str,
            &'a str,
            u8,
            u8,
            bool,
            DeckSpec,
            Vec<(&'a str, &'a str, &'a str)>,
            u16,
        );
        let raw = |id, min, max, sources, rounds| {
            postcard::to_allocvec(&Raw(
                id,
                "X",
                min,
                max,
                false,
                DeckSpec::SINGLE,
                sources,
                rounds,
            ))
            .unwrap()
        };
        let ok = postcard::from_bytes::<GameMeta>(&raw("x", 2, 4, vec![], 48)).unwrap();
        assert_eq!(ok.shuffle_rounds().get(), 48);
        assert!(postcard::from_bytes::<GameMeta>(&raw("x", 4, 2, vec![], 80)).is_err());
        assert!(postcard::from_bytes::<GameMeta>(&raw("X!", 2, 4, vec![], 80)).is_err());
        let bad_source = vec![("T", "not a url", "")];
        assert!(postcard::from_bytes::<GameMeta>(&raw("x", 2, 4, bad_source, 80)).is_err());
        for rounds in [0, 39, 257] {
            assert!(postcard::from_bytes::<GameMeta>(&raw("x", 2, 4, vec![], rounds)).is_err());
        }
    }

    #[test]
    fn shuffle_rounds_are_bounded() {
        assert_eq!(ShuffleRounds::new(40), Ok(ShuffleRounds::MIN));
        assert_eq!(ShuffleRounds::new(256), Ok(ShuffleRounds::MAX));
        assert_eq!(ShuffleRounds::default(), ShuffleRounds::DEFAULT);
        assert_eq!(ShuffleRounds::DEFAULT.get(), 80);
        for bad in [0, 39, 257, u16::MAX] {
            assert_eq!(ShuffleRounds::new(bad), Err(MetaError::ShuffleRounds(bad)));
            let bytes = postcard::to_allocvec(&bad).unwrap();
            assert!(postcard::from_bytes::<ShuffleRounds>(&bytes).is_err());
        }
        let k = ShuffleRounds::new(64).unwrap();
        let bytes = postcard::to_allocvec(&k).unwrap();
        assert_eq!(bytes, postcard::to_allocvec(&64u16).unwrap());
        assert_eq!(postcard::from_bytes::<ShuffleRounds>(&bytes), Ok(k));
        assert_eq!(k.to_string(), "64 rounds");
        assert_eq!(
            MetaError::ShuffleRounds(12).to_string(),
            "12 shuffle rounds is outside 40..=256"
        );
        // A game's default: the recommended one unless it declares another.
        assert_eq!(bluff().shuffle_rounds(), ShuffleRounds::DEFAULT);
        let low = bluff().with_shuffle_rounds(ShuffleRounds::MIN);
        assert_eq!(low.shuffle_rounds(), ShuffleRounds::MIN);
        let bytes = postcard::to_allocvec(&low).unwrap();
        assert_eq!(postcard::from_bytes::<GameMeta>(&bytes).unwrap(), low);
    }
}
