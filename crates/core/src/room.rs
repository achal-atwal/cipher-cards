//! The [`Room`] state machine: lobby, hands, pauses, aborts and the end of a game.
//!
//! A room is driven entirely by explicit inputs (method calls). It does no I/O, reads no
//! clock and draws no randomness: drops, rejoins and timeouts arrive as inputs from the
//! session, and dealt or revealed cards arrive from the dealer through
//! [`Room::dealer_done`]. Every input either succeeds completely or returns an error and
//! leaves the room unchanged, so all peers feeding the same inputs reach the same state.
//!
//! ```text
//! Lobby ──start──▶ Dealing ──deal done──▶ Playing ──HandOver──▶ Dealing (next hand)
//!                     │                      │  └──game over / host ends──▶ Ended
//!                     └──── drop ──▶ Paused ◀┘
//!                       rejoin ◀──┘    │ timeout / kick / leave
//!                                      ▼
//!                                 HandAborted ──next_hand──▶ Dealing
//!                                      └── too few players ──▶ Ended
//! ```

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::coins::{CoinBalances, CoinError, Coins};
use crate::deck::SlotId;
use crate::hash::{Digest, ROOM_STATE_CONTEXT};
use crate::meta::{ConnectionLimit, GameId, GameMeta, MetaError, ShuffleRounds, StallTimeout};
use crate::name::{DisplayName, SeatName};
use crate::plugin::{GameInstance, GamePlugin};
use crate::rules::{DealStep, DealTarget, Effect, Revealed, RuleError, Transfer};
use crate::seat::{Seat, SeatSet};

/// Most seats a room can have, whatever the game (FR-4).
pub const MAX_SEATS: u8 = 10;

/// Host-set room settings (FR-5). Changeable only in the lobby.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RoomSettings {
    /// Game to play; must match the plugin passed to [`Room::start`].
    pub game: GameId,
    /// Postcard-encoded game options (house rules), decoded by the game plugin at start.
    pub options: Vec<u8>,
    /// Coins every seat starts with in coin-based games (FR-15); ignored otherwise.
    pub starting_coins: Coins,
    /// Rejoin timeout in seconds (FR-22). Data only: the room never reads a clock; the
    /// session enforces it and reports expiry through [`Room::timeout`].
    pub rejoin_timeout_secs: u32,
    /// Host override of the game's default mental-poker shuffle rounds
    /// ([`GameMeta::shuffle_rounds`]); `None` uses the default. Lobby-only like every
    /// setting, so it is logged, in the state hash and the same on every peer.
    pub shuffle_rounds: Option<ShuffleRounds>,
    /// How long a hand's dealing may wait on a seat before that seat may be kicked for
    /// stalling. Data only like `rejoin_timeout_secs`: the session enforces it. Lobby-only
    /// like every setting, so it is logged, in the state hash and the same on every peer.
    pub stall_timeout: StallTimeout,
    /// How many peers the room holds at once, the host included (players and spectators);
    /// never below the game's `max_players` ([`ConnectionLimit::check`]). Data only
    /// like `rejoin_timeout_secs`: the network layer enforces it. Lobby-only like every
    /// setting, so it is logged, in the state hash and the same on every peer.
    pub connection_limit: ConnectionLimit,
}

impl RoomSettings {
    /// The shuffle rounds these settings give `meta`'s game: the host override, else the
    /// game's default.
    pub fn shuffle_rounds_for(&self, meta: &GameMeta) -> ShuffleRounds {
        self.shuffle_rounds.unwrap_or_else(|| meta.shuffle_rounds())
    }
}

/// Which hand phase a paused room returns to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Resume {
    /// The initial deal was still in progress.
    Dealing,
    /// Seats were playing.
    Playing,
}

/// Why a game ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum EndReason {
    /// The rules reported `HandOver { game_over: true }`.
    GameOver,
    /// The host ended the game.
    HostEnded,
    /// Removals left fewer seats than the game's minimum.
    TooFewPlayers,
    /// The rules refused to start the next hand (e.g. a seat can no longer cover a stake).
    HandStartFailed(RuleError),
}

/// Room lifecycle state (requirements §5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Phase {
    /// Seats join and leave; the host picks settings. A one-seat room stays here.
    Lobby,
    /// The initial deal of a hand is in progress.
    Dealing,
    /// Seats are taking actions.
    Playing,
    /// A seated player dropped mid-hand; waiting for rejoin or timeout.
    Paused {
        /// Phase to return to once every seat is connected again.
        resume: Resume,
    },
    /// The hand was aborted and the room restored to the hand's start (coins too, in games
    /// with coins); waiting for [`Room::next_hand`].
    HandAborted,
    /// The game is over; coins and room state are discarded (FR-16).
    Ended {
        /// Why the game ended.
        reason: EndReason,
    },
}

impl Phase {
    /// Short lowercase name, used in error messages.
    pub fn name(&self) -> &'static str {
        match self {
            Phase::Lobby => "lobby",
            Phase::Dealing => "dealing",
            Phase::Playing => "playing",
            Phase::Paused { .. } => "paused",
            Phase::HandAborted => "hand-aborted",
            Phase::Ended { .. } => "ended",
        }
    }

    fn in_hand(&self) -> bool {
        matches!(self, Phase::Dealing | Phase::Playing | Phase::Paused { .. })
    }

    fn in_game(&self) -> bool {
        self.in_hand() || *self == Phase::HandAborted
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Work the dealer must do before play continues, in order.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DealerTask {
    /// Deal these steps (the hand's initial deal plan or an [`Effect::Deal`]).
    Deal(Vec<DealStep>),
    /// Open these already-dealt slots ([`Effect::Reveal`]).
    Reveal(Vec<SlotId>),
    /// Choose one of these already-public slots at random ([`Effect::Pick`]). `pick` numbers
    /// the hand's picks from 0, so each one draws fresh randomness.
    Pick {
        /// The hand's pick number.
        pick: u32,
        /// The candidates, in the order the rules listed them.
        slots: Vec<SlotId>,
    },
    /// Move these face-down slots between hands ([`Effect::Transfer`]); nothing becomes
    /// public, so the report is empty.
    Transfer(Vec<Transfer>),
}

impl DealerTask {
    /// Slots whose cards become public when the task completes, in ascending order. Empty
    /// for a [`Pick`](DealerTask::Pick) (its candidates are public already) and a
    /// [`Transfer`](DealerTask::Transfer).
    pub fn public_slots(&self) -> BTreeSet<SlotId> {
        match self {
            DealerTask::Deal(steps) => steps
                .iter()
                .filter(|step| step.to == DealTarget::Public)
                .map(|step| step.slot)
                .collect(),
            DealerTask::Reveal(slots) => slots.iter().copied().collect(),
            DealerTask::Pick { .. } | DealerTask::Transfer(_) => BTreeSet::new(),
        }
    }

    /// Whether `cards` has the shape of this task's report: exactly its public slots, or for
    /// a [`Pick`](DealerTask::Pick) exactly one of its candidates. Only the dealer can tell
    /// whether the cards and the pick are the right ones.
    pub fn fits(&self, cards: &Revealed) -> bool {
        match self {
            DealerTask::Pick { slots, .. } => {
                cards.len() == 1 && cards.slots().all(|slot| slots.contains(&slot))
            }
            _ => self.public_slots().into_iter().eq(cards.slots()),
        }
    }
}

/// Why an input was rejected. A rejected input leaves the room unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum RoomError {
    /// The input is not valid in the current phase.
    #[error("cannot {input} while the room is {phase}")]
    InvalidTransition {
        /// The rejected input.
        input: &'static str,
        /// Name of the current phase ([`Phase::name`]).
        phase: &'static str,
    },
    /// Only the host may do this.
    #[error("{0} is not the host")]
    NotHost(Seat),
    /// No free seat is left.
    #[error("the room is full")]
    RoomFull,
    /// The seat is not taken by anyone in the room.
    #[error("{0} is not seated")]
    NotSeated(Seat),
    /// The seat was removed for the rest of the game (timeout or kick).
    #[error("{0} was removed from this game")]
    Removed(Seat),
    /// A seat cannot be swapped with itself.
    #[error("{0} cannot swap with itself")]
    SameSeat(Seat),
    /// The seat is already disconnected.
    #[error("{0} is already disconnected")]
    AlreadyDisconnected(Seat),
    /// The seat is connected.
    #[error("{0} is not disconnected")]
    NotDisconnected(Seat),
    /// The plugin passed to [`Room::start`] is not the game in the settings.
    #[error("plugin {got} does not match the room's game {expected}")]
    WrongGame {
        /// Game in the room settings.
        expected: GameId,
        /// Game of the plugin.
        got: GameId,
    },
    /// Actions wait until the pending dealer tasks are done.
    #[error("waiting for the dealer")]
    AwaitingDealer,
    /// [`Room::dealer_done`] was called with no dealer task pending.
    #[error("no dealer task is pending")]
    NoDealerTask,
    /// The revealed cards are not exactly the public slots of the current dealer task.
    #[error("revealed cards do not match the dealer task")]
    RevealMismatch,
    /// The seat count is outside the game's range, or the connection limit cannot hold
    /// a full table of the game.
    #[error(transparent)]
    Players(#[from] MetaError),
    /// A coin effect could not be applied.
    #[error(transparent)]
    Coins(#[from] CoinError),
    /// The game rules rejected the step.
    #[error(transparent)]
    Rules(#[from] RuleError),
    /// [`Room::from_canonical_bytes`] could not rebuild a room from the bytes.
    #[error("cannot restore the room: {0}")]
    Restore(&'static str),
}

/// A game room: seats, host, settings, coins and the running game.
///
/// Seats are identified by [`Seat`] and may be sparse (a seat freed in the lobby is reused
/// by the next joiner). Once the game starts the seat order is fixed; late joiners take a
/// free seat at the next hand boundary.
pub struct Room {
    settings: RoomSettings,
    phase: Phase,
    host: Option<Seat>,
    seats: SeatSet,
    disconnected: SeatSet,
    removed: SeatSet,
    pending: SeatSet,
    names: BTreeMap<Seat, SeatName>,
    game: Option<Box<dyn GameInstance>>,
    balances: CoinBalances,
    hand_start: CoinBalances,
    dealer: VecDeque<DealerTask>,
    hand: u32,
    /// Picks ([`DealerTask::Pick`]) queued in the current hand.
    picks: u32,
}

impl fmt::Debug for Room {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Room")
            .field("settings", &self.settings)
            .field("phase", &self.phase)
            .field("host", &self.host)
            .field("seats", &self.seats)
            .field("disconnected", &self.disconnected)
            .field("removed", &self.removed)
            .field("pending", &self.pending)
            .field("names", &self.names)
            .field("game", &self.game.as_ref().map(|g| g.meta().id().clone()))
            .field("balances", &self.balances)
            .field("hand_start", &self.hand_start)
            .field("dealer", &self.dealer)
            .field("hand", &self.hand)
            .field("picks", &self.picks)
            .finish()
    }
}

/// Everything that makes up a room's state, in canonical field order. Changing a field, its
/// order or an enum's variant order changes every state hash.
#[derive(Serialize)]
struct Snapshot<'a> {
    settings: &'a RoomSettings,
    phase: &'a Phase,
    host: Option<Seat>,
    seats: &'a SeatSet,
    disconnected: &'a SeatSet,
    removed: &'a SeatSet,
    pending: &'a SeatSet,
    game: Option<GameSnapshot>,
    balances: &'a CoinBalances,
    hand_start: &'a CoinBalances,
    dealer: &'a VecDeque<DealerTask>,
    hand: u32,
    names: &'a BTreeMap<Seat, SeatName>,
    picks: u32,
}

#[derive(Serialize)]
struct GameSnapshot {
    id: GameId,
    state: Vec<u8>,
}

/// [`Snapshot`] as decoded by [`Room::from_canonical_bytes`]: the same fields in the same
/// order, owned.
#[derive(Deserialize)]
struct OwnedSnapshot {
    settings: RoomSettings,
    phase: PhaseRepr,
    host: Option<Seat>,
    seats: SeatSet,
    disconnected: SeatSet,
    removed: SeatSet,
    pending: SeatSet,
    game: Option<OwnedGameSnapshot>,
    balances: CoinBalances,
    hand_start: CoinBalances,
    dealer: VecDeque<DealerTask>,
    hand: u32,
    names: BTreeMap<Seat, SeatNameRepr>,
    picks: u32,
}

#[derive(Deserialize)]
struct OwnedGameSnapshot {
    id: GameId,
    state: Vec<u8>,
}

/// [`Phase`] in its encoded variant order.
#[derive(Deserialize)]
enum PhaseRepr {
    Lobby,
    Dealing,
    Playing,
    Paused { resume: Resume },
    HandAborted,
    Ended { reason: EndReasonRepr },
}

/// [`EndReason`] in its encoded variant order. A game ended by
/// [`EndReason::HandStartFailed`] cannot be restored: its [`RuleError`] holds static text.
#[derive(Deserialize)]
enum EndReasonRepr {
    GameOver,
    HostEnded,
    TooFewPlayers,
}

#[derive(Deserialize)]
struct SeatNameRepr {
    name: DisplayName,
    number: u8,
}

impl From<PhaseRepr> for Phase {
    fn from(phase: PhaseRepr) -> Self {
        match phase {
            PhaseRepr::Lobby => Phase::Lobby,
            PhaseRepr::Dealing => Phase::Dealing,
            PhaseRepr::Playing => Phase::Playing,
            PhaseRepr::Paused { resume } => Phase::Paused { resume },
            PhaseRepr::HandAborted => Phase::HandAborted,
            PhaseRepr::Ended { reason } => Phase::Ended {
                reason: match reason {
                    EndReasonRepr::GameOver => EndReason::GameOver,
                    EndReasonRepr::HostEnded => EndReason::HostEnded,
                    EndReasonRepr::TooFewPlayers => EndReason::TooFewPlayers,
                },
            },
        }
    }
}

/// Room changes computed from a rule step's effects before anything is committed.
struct Outcome {
    balances: CoinBalances,
    tasks: Vec<DealerTask>,
    hand_over: Option<bool>,
    /// The room's pick count after these effects.
    picks: u32,
}

impl Room {
    /// A new room in the lobby; the creator, named `host`, is the host in seat 0 (FR-1,
    /// FR-3).
    pub fn new(settings: RoomSettings, host: DisplayName) -> Self {
        Room {
            settings,
            phase: Phase::Lobby,
            host: Some(Seat(0)),
            seats: SeatSet::first_n(1),
            disconnected: SeatSet::new(),
            removed: SeatSet::new(),
            pending: SeatSet::new(),
            names: BTreeMap::from([(Seat(0), SeatName::numbered(host, [].iter()))]),
            game: None,
            balances: CoinBalances::default(),
            hand_start: CoinBalances::default(),
            dealer: VecDeque::new(),
            hand: 0,
            picks: 0,
        }
    }

    /// Current settings.
    pub fn settings(&self) -> &RoomSettings {
        &self.settings
    }

    /// Current lifecycle phase.
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// Current host (sequencer and settings authority); `None` only in an empty lobby.
    pub fn host(&self) -> Option<Seat> {
        self.host
    }

    /// Seated players: everyone in the lobby, or the seats in the game (connected or not).
    pub fn seats(&self) -> &SeatSet {
        &self.seats
    }

    /// Seated players that are currently disconnected.
    pub fn disconnected(&self) -> &SeatSet {
        &self.disconnected
    }

    /// Seats removed for the rest of the game (timed out, kicked or left mid-game).
    pub fn removed(&self) -> &SeatSet {
        &self.removed
    }

    /// Seats taken by late joiners, seated at the next hand boundary (FR-7).
    pub fn pending(&self) -> &SeatSet {
        &self.pending
    }

    /// The name `seat` is shown under (FR-3), while it is seated, pending or removed.
    pub fn name(&self, seat: Seat) -> Option<&SeatName> {
        self.names.get(&seat)
    }

    /// Every seat's shown name: seated, pending and removed seats. A name is fixed when
    /// its seat joins and dropped only when the seat is freed (left in the lobby, or a
    /// pending seat left or dropped).
    pub fn names(&self) -> &BTreeMap<Seat, SeatName> {
        &self.names
    }

    /// The running game, once started.
    pub fn game(&self) -> Option<&dyn GameInstance> {
        self.game.as_deref()
    }

    /// Static description of the running game, once started.
    pub fn meta(&self) -> Option<GameMeta> {
        self.game.as_ref().map(|g| g.meta())
    }

    /// The effective mental-poker shuffle rounds of the running game
    /// ([`RoomSettings::shuffle_rounds_for`]), fixed for the whole game since settings
    /// change only in the lobby; `None` before the start.
    pub fn shuffle_rounds(&self) -> Option<ShuffleRounds> {
        self.meta()
            .map(|meta| self.settings.shuffle_rounds_for(&meta))
    }

    /// Current coin balances (all zero in games without coins).
    pub fn balances(&self) -> &CoinBalances {
        &self.balances
    }

    /// Balances at the start of the current hand; an aborted hand restores them (FR-21,
    /// FR-24). Zero for every seat in games without coins.
    pub fn hand_start_balances(&self) -> &CoinBalances {
        &self.hand_start
    }

    /// The dealer task to perform next, if any.
    pub fn dealer_task(&self) -> Option<&DealerTask> {
        self.dealer.front()
    }

    /// All pending dealer tasks, in order.
    pub fn dealer_tasks(&self) -> impl Iterator<Item = &DealerTask> + '_ {
        self.dealer.iter()
    }

    /// Number of hands started so far (1 during the first hand).
    pub fn hand_number(&self) -> u32 {
        self.hand
    }

    /// Canonical encoding of the whole room state: postcard of every field in a fixed order,
    /// with the running game as its id plus [`GameInstance::state`] bytes. Ordered
    /// collections only, so equal rooms give equal bytes on every peer and platform.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, RoomError> {
        let game = match &self.game {
            Some(game) => Some(GameSnapshot {
                id: game.meta().id().clone(),
                state: game.state()?,
            }),
            None => None,
        };
        let snapshot = Snapshot {
            settings: &self.settings,
            phase: &self.phase,
            host: self.host,
            seats: &self.seats,
            disconnected: &self.disconnected,
            removed: &self.removed,
            pending: &self.pending,
            game,
            balances: &self.balances,
            hand_start: &self.hand_start,
            dealer: &self.dealer,
            hand: self.hand,
            names: &self.names,
            picks: self.picks,
        };
        postcard::to_allocvec(&snapshot).map_err(|_| RuleError::Encode("room").into())
    }

    /// Rebuilds the room that [`canonical_bytes`](Room::canonical_bytes) encoded, creating
    /// its running game with the matching plugin from `plugins` (from the settings'
    /// options) and restoring the game's state. The result encodes to exactly `bytes`, so
    /// it has the same [`state_hash`](Room::state_hash); anything else (bad or trailing
    /// bytes, an unknown game, a state the game refuses, or a game that ended because a
    /// hand could not start) is refused.
    pub fn from_canonical_bytes(
        bytes: &[u8],
        plugins: &[&dyn GamePlugin],
    ) -> Result<Room, RoomError> {
        let s: OwnedSnapshot =
            postcard::from_bytes(bytes).map_err(|_| RoomError::Restore("malformed room bytes"))?;
        let game = match s.game {
            None => None,
            Some(snapshot) => {
                if snapshot.id != s.settings.game {
                    return Err(RoomError::Restore(
                        "the game is not the one in the settings",
                    ));
                }
                let plugin = plugins
                    .iter()
                    .find(|p| p.meta().id() == &snapshot.id)
                    .ok_or(RoomError::Restore("no plugin for the room's game"))?;
                let mut game = plugin.create(&s.settings.options)?;
                game.restore_state(&snapshot.state)?;
                Some(game)
            }
        };
        let room = Room {
            settings: s.settings,
            phase: s.phase.into(),
            host: s.host,
            seats: s.seats,
            disconnected: s.disconnected,
            removed: s.removed,
            pending: s.pending,
            names: s
                .names
                .into_iter()
                .map(|(seat, n)| (seat, SeatName::restored(n.name, n.number)))
                .collect(),
            game,
            balances: s.balances,
            hand_start: s.hand_start,
            dealer: s.dealer,
            hand: s.hand,
            picks: s.picks,
        };
        if room.canonical_bytes()? != bytes {
            return Err(RoomError::Restore("the bytes are not canonical"));
        }
        Ok(room)
    }

    /// BLAKE3 hash of [`canonical_bytes`](Room::canonical_bytes) (own hash context). Peers
    /// compare it to check they agree; [`Checkpoint`](crate::Checkpoint)s record it at hand end.
    pub fn state_hash(&self) -> Result<Digest, RoomError> {
        Ok(Digest::derive(
            ROOM_STATE_CONTEXT,
            &[&self.canonical_bytes()?],
        ))
    }

    /// A player named `name` joins. In the lobby they take the lowest free seat. During a
    /// game they take the lowest free seat as a pending seat and play from the next hand
    /// (FR-7); seats of removed players are never reused within a game. A name another
    /// seat already holds (ignoring ASCII case) is numbered ([`SeatName`]).
    pub fn join(&mut self, name: DisplayName) -> Result<Seat, RoomError> {
        let seat = self.join_seat()?;
        let shown = SeatName::numbered(name, self.names.values());
        self.names.insert(seat, shown);
        if self.phase == Phase::Lobby {
            self.seats.insert(seat);
            self.host.get_or_insert(seat);
        } else {
            self.pending.insert(seat);
        }
        Ok(seat)
    }

    /// The seat the next [`join`](Self::join) would take, or its error, without changing
    /// the room: a joiner signs its join as that seat before it is ordered.
    pub fn join_seat(&self) -> Result<Seat, RoomError> {
        if self.phase == Phase::Lobby {
            return (0..MAX_SEATS)
                .map(Seat)
                .find(|&s| !self.seats.contains(s))
                .ok_or(RoomError::RoomFull);
        }
        self.require(self.phase.in_game(), "join")?;
        let max = self.meta().map_or(MAX_SEATS, |m| m.max_players());
        if self.seats.len() + self.pending.len() >= usize::from(max) {
            return Err(RoomError::RoomFull);
        }
        (0..MAX_SEATS)
            .map(Seat)
            .find(|&s| {
                !self.seats.contains(s) && !self.removed.contains(s) && !self.pending.contains(s)
            })
            .ok_or(RoomError::RoomFull)
    }

    /// A player leaves. In the lobby the seat is freed. During a game a pending seat is
    /// cancelled, and a playing seat is removed for the rest of the game, aborting the
    /// current hand like a timeout.
    pub fn leave(&mut self, seat: Seat) -> Result<(), RoomError> {
        if self.phase == Phase::Lobby {
            if !self.seats.remove(seat) {
                return Err(RoomError::NotSeated(seat));
            }
            self.names.remove(&seat);
            if self.host == Some(seat) {
                self.host = self.seats.next_after(seat);
            }
            return Ok(());
        }
        self.require(self.phase.in_game(), "leave")?;
        if self.pending.remove(seat) {
            self.names.remove(&seat);
            return Ok(());
        }
        self.require_seated(seat)?;
        self.remove_player(seat);
        Ok(())
    }

    /// The host replaces the settings (lobby only). `meta` is the new settings' game
    /// (which sets the player maximum): the connection limit must hold a full table of it.
    pub fn set_settings(
        &mut self,
        by: Seat,
        settings: RoomSettings,
        meta: &GameMeta,
    ) -> Result<(), RoomError> {
        self.require(self.phase == Phase::Lobby, "change settings")?;
        self.require_host(by)?;
        if meta.id() != &settings.game {
            return Err(RoomError::WrongGame {
                expected: settings.game,
                got: meta.id().clone(),
            });
        }
        settings.connection_limit.check(meta)?;
        self.settings = settings;
        Ok(())
    }

    /// The host swaps the players in seats `a` and `b` (lobby only), changing the seat
    /// order the game starts with (turn order, and partnerships in partnership games).
    /// Both seats must be taken; each player keeps their name, and the host role moves
    /// with the host. The protocol moves each player's key with them, so a seat is still
    /// one key.
    pub fn swap_seats(&mut self, by: Seat, a: Seat, b: Seat) -> Result<(), RoomError> {
        self.require(self.phase == Phase::Lobby, "swap seats")?;
        self.require_host(by)?;
        for seat in [a, b] {
            if !self.seats.contains(seat) {
                return Err(RoomError::NotSeated(seat));
            }
        }
        if a == b {
            return Err(RoomError::SameSeat(a));
        }
        let (Some(name_a), Some(name_b)) = (self.names.get(&a), self.names.get(&b)) else {
            return Err(RoomError::NotSeated(a));
        };
        let (name_a, name_b) = (name_a.clone(), name_b.clone());
        self.names.insert(a, name_b);
        self.names.insert(b, name_a);
        self.host = self.host.map(|h| match h {
            h if h == a => b,
            h if h == b => a,
            h => h,
        });
        Ok(())
    }

    /// The host starts the game with `plugin`, which must be the game in the settings
    /// (FR-6). Checks the player count against the game's limits, creates the game from
    /// the options, gives every seat the starting coins and starts the first hand.
    pub fn start(&mut self, by: Seat, plugin: &dyn GamePlugin) -> Result<(), RoomError> {
        self.require(self.phase == Phase::Lobby, "start")?;
        self.require_host(by)?;
        let meta = plugin.meta();
        if meta.id() != &self.settings.game {
            return Err(RoomError::WrongGame {
                expected: self.settings.game.clone(),
                got: meta.id().clone(),
            });
        }
        meta.check_players(self.seats.len())?;
        // The genesis settings were never checked against the game.
        self.settings.connection_limit.check(&meta)?;
        let mut game = plugin.create(&self.settings.options)?;
        let starting = self.starting_coins(&meta);
        let balances = CoinBalances::equal(self.seats.iter(), starting)?;
        let tasks = deal_tasks(game.as_mut(), &self.seats, &balances)?;
        self.game = Some(game);
        self.balances = balances;
        self.commit_hand(tasks);
        Ok(())
    }

    /// `seat` submits a postcard-encoded action. Only while playing and with no dealer task
    /// pending; the rules validate it and their effects are applied.
    pub fn act(&mut self, seat: Seat, action: &[u8]) -> Result<(), RoomError> {
        self.require(self.phase == Phase::Playing, "act")?;
        self.require_seated(seat)?;
        if !self.dealer.is_empty() {
            return Err(RoomError::AwaitingDealer);
        }
        self.run_step(false, |game| game.apply(seat, action))
    }

    /// Whether [`act`](Self::act) would take `seat`'s `action` now, without taking it: the
    /// room and the game state are left exactly as they were.
    pub fn check_act(&mut self, seat: Seat, action: &[u8]) -> Result<(), RoomError> {
        self.require(self.phase == Phase::Playing, "act")?;
        self.require_seated(seat)?;
        if !self.dealer.is_empty() {
            return Err(RoomError::AwaitingDealer);
        }
        let game = self.game.as_mut().ok_or(RuleError::NoHand)?;
        let before = game.state()?;
        let checked = game
            .apply(seat, action)
            .map_err(RoomError::from)
            .and_then(|effects| {
                plan_effects(&self.balances, self.picks, &effects)
                    .map(|_| ())
                    .map_err(RoomError::from)
            });
        game.restore_state(&before)?;
        checked
    }

    /// The dealer finished the current [`DealerTask`]. `cards` must hold exactly the slots
    /// that became public ([`DealerTask::public_slots`]); private cards never pass through
    /// the room. Public cards go to the rules, whose effects are applied.
    pub fn dealer_done(&mut self, cards: &Revealed) -> Result<(), RoomError> {
        self.require(
            matches!(self.phase, Phase::Dealing | Phase::Playing),
            "finish a dealer task",
        )?;
        let task = self.dealer.front().ok_or(RoomError::NoDealerTask)?;
        if !task.fits(cards) {
            return Err(RoomError::RevealMismatch);
        }
        if cards.is_empty() {
            self.dealer.pop_front();
            self.after_dealer_progress();
            return Ok(());
        }
        self.run_step(true, |game| game.on_reveal(cards))
    }

    /// `seat` dropped (FR-22). In the lobby this is the same as leaving. During a hand the
    /// room pauses until every seat is back or timed out. If the host dropped, the host
    /// role passes to the next connected seat (FR-8).
    pub fn disconnect(&mut self, seat: Seat) -> Result<(), RoomError> {
        if self.phase == Phase::Lobby {
            return self.leave(seat);
        }
        self.require(self.phase.in_game(), "disconnect")?;
        if self.pending.remove(seat) {
            self.names.remove(&seat);
            return Ok(());
        }
        self.require_seated(seat)?;
        if !self.disconnected.insert(seat) {
            return Err(RoomError::AlreadyDisconnected(seat));
        }
        if self.host == Some(seat) {
            self.pass_host(seat);
        }
        self.phase = match self.phase {
            Phase::Dealing => Phase::Paused {
                resume: Resume::Dealing,
            },
            Phase::Playing => Phase::Paused {
                resume: Resume::Playing,
            },
            ref other => other.clone(),
        };
        Ok(())
    }

    /// A dropped `seat` rejoined with the same seat and hand (FR-23). The room resumes once
    /// no seat is disconnected. A former host rejoins as a normal player.
    pub fn reconnect(&mut self, seat: Seat) -> Result<(), RoomError> {
        self.require(self.phase.in_game(), "reconnect")?;
        self.require_seated(seat)?;
        if !self.disconnected.remove(seat) {
            return Err(RoomError::NotDisconnected(seat));
        }
        if let Phase::Paused { resume } = self.phase {
            if self.disconnected.is_empty() {
                self.phase = match resume {
                    Resume::Dealing => Phase::Dealing,
                    Resume::Playing => Phase::Playing,
                };
            }
        }
        Ok(())
    }

    /// The rejoin timeout for a disconnected `seat` expired (co-signed by peers; FR-24):
    /// the hand is aborted (coins restored, in games with coins) and the seat removed for
    /// the rest of the game.
    pub fn timeout(&mut self, seat: Seat) -> Result<(), RoomError> {
        self.require(
            matches!(self.phase, Phase::Paused { .. } | Phase::HandAborted),
            "time out a seat",
        )?;
        self.require_seated(seat)?;
        if !self.disconnected.contains(seat) {
            return Err(RoomError::NotDisconnected(seat));
        }
        self.remove_player(seat);
        Ok(())
    }

    /// `seat` was caught cheating (co-signed `Kick`; FR-21): the hand is aborted (coins
    /// restored, in games with coins) and the seat removed for the rest of the game.
    pub fn kick(&mut self, seat: Seat) -> Result<(), RoomError> {
        self.require(self.phase.in_game(), "kick")?;
        self.require_seated(seat)?;
        self.remove_player(seat);
        Ok(())
    }

    /// After an aborted hand, seats pending players and starts the next hand. Ends the game
    /// instead if the rules refuse to start it.
    pub fn next_hand(&mut self) -> Result<(), RoomError> {
        self.require(self.phase == Phase::HandAborted, "start the next hand")?;
        self.begin_next_hand();
        Ok(())
    }

    /// The host ends the game (any phase after start).
    pub fn end_game(&mut self, by: Seat) -> Result<(), RoomError> {
        self.require(self.phase.in_game(), "end the game")?;
        self.require_host(by)?;
        self.end(EndReason::HostEnded);
        Ok(())
    }

    fn require(&self, ok: bool, input: &'static str) -> Result<(), RoomError> {
        if ok {
            Ok(())
        } else {
            Err(RoomError::InvalidTransition {
                input,
                phase: self.phase.name(),
            })
        }
    }

    fn require_host(&self, by: Seat) -> Result<(), RoomError> {
        if self.host == Some(by) {
            Ok(())
        } else {
            Err(RoomError::NotHost(by))
        }
    }

    fn require_seated(&self, seat: Seat) -> Result<(), RoomError> {
        if self.seats.contains(seat) {
            Ok(())
        } else if self.removed.contains(seat) {
            Err(RoomError::Removed(seat))
        } else {
            Err(RoomError::NotSeated(seat))
        }
    }

    fn starting_coins(&self, meta: &GameMeta) -> Coins {
        if meta.uses_coins() {
            self.settings.starting_coins
        } else {
            Coins::ZERO
        }
    }

    /// Runs a rule step, then applies its effects; restores the game state if an effect
    /// cannot be applied, so the step is atomic. `pop` completes the current dealer task.
    fn run_step(
        &mut self,
        pop: bool,
        step: impl FnOnce(&mut dyn GameInstance) -> Result<Vec<Effect>, RuleError>,
    ) -> Result<(), RoomError> {
        let game = self.game.as_mut().ok_or(RuleError::NoHand)?;
        let before = game.state()?;
        let effects = step(game.as_mut())?;
        let outcome = match plan_effects(&self.balances, self.picks, &effects) {
            Ok(outcome) => outcome,
            Err(err) => {
                game.restore_state(&before)?;
                return Err(err.into());
            }
        };
        self.balances = outcome.balances;
        self.picks = outcome.picks;
        if pop {
            self.dealer.pop_front();
        }
        self.dealer.extend(outcome.tasks);
        match outcome.hand_over {
            Some(true) => self.end(EndReason::GameOver),
            Some(false) => self.begin_next_hand(),
            None => self.after_dealer_progress(),
        }
        Ok(())
    }

    fn after_dealer_progress(&mut self) {
        if self.phase == Phase::Dealing && self.dealer.is_empty() {
            self.phase = Phase::Playing;
        }
    }

    /// Records a freshly started hand: snapshot coins, queue the deal, pause if needed.
    fn commit_hand(&mut self, tasks: VecDeque<DealerTask>) {
        self.hand_start = self.balances.clone();
        self.hand += 1;
        self.picks = 0;
        let resume = if tasks.is_empty() {
            Resume::Playing
        } else {
            Resume::Dealing
        };
        self.dealer = tasks;
        self.phase = match (self.disconnected.is_empty(), resume) {
            (false, resume) => Phase::Paused { resume },
            (true, Resume::Dealing) => Phase::Dealing,
            (true, Resume::Playing) => Phase::Playing,
        };
    }

    /// Hand boundary: seats pending players, then starts the next hand or ends the game.
    fn begin_next_hand(&mut self) {
        self.dealer.clear();
        let Some(meta) = self.meta() else {
            return self.end(EndReason::HandStartFailed(RuleError::NoHand));
        };
        let starting = self.starting_coins(&meta);
        let pending = std::mem::take(&mut self.pending);
        let balances = CoinBalances::from_balances(
            self.balances
                .iter()
                .chain(pending.iter().map(|s| (s, starting)))
                .collect(),
        );
        self.seats.extend(pending.iter());
        let balances = match balances {
            Ok(balances) => balances,
            Err(err) => return self.end(EndReason::HandStartFailed(err.into())),
        };
        self.balances = balances;
        if meta.check_players(self.seats.len()).is_err() {
            return self.end(EndReason::TooFewPlayers);
        }
        let started = match self.game.as_mut() {
            Some(game) => deal_tasks(game.as_mut(), &self.seats, &self.balances),
            None => Err(RuleError::NoHand),
        };
        match started {
            Ok(tasks) => self.commit_hand(tasks),
            Err(err) => self.end(EndReason::HandStartFailed(err)),
        }
    }

    /// Removes `seat` for the rest of the game, aborting the current hand if one is running.
    fn remove_player(&mut self, seat: Seat) {
        if self.phase.in_hand() {
            self.balances = self.hand_start.clone();
            self.dealer.clear();
        }
        self.seats.remove(seat);
        self.disconnected.remove(seat);
        self.removed.insert(seat);
        if let Ok(balances) =
            CoinBalances::from_balances(self.balances.iter().filter(|&(s, _)| s != seat).collect())
        {
            self.balances = balances;
        }
        self.hand_start = self.balances.clone();
        if self.host == Some(seat) {
            self.pass_host(seat);
        }
        let min = self.meta().map_or(0, |m| usize::from(m.min_players()));
        if self.seats.len() + self.pending.len() < min {
            self.end(EndReason::TooFewPlayers);
        } else {
            self.phase = Phase::HandAborted;
        }
    }

    /// Passes the host role from `old` to the next connected seat in seat order (FR-8). If
    /// no other seat is connected, `old` keeps it while still seated.
    fn pass_host(&mut self, old: Seat) {
        let connected: SeatSet = self
            .seats
            .iter()
            .filter(|&s| s != old && !self.disconnected.contains(s))
            .collect();
        self.host = connected.next_after(old).or_else(|| {
            if self.seats.contains(old) {
                Some(old)
            } else {
                self.seats.next_after(old)
            }
        });
    }

    fn end(&mut self, reason: EndReason) {
        self.dealer.clear();
        self.phase = Phase::Ended { reason };
    }
}

/// Starts a hand on `game` and returns its initial dealer tasks.
fn deal_tasks(
    game: &mut dyn GameInstance,
    seats: &SeatSet,
    balances: &CoinBalances,
) -> Result<VecDeque<DealerTask>, RuleError> {
    game.new_hand(seats, balances)?;
    let plan = game.deal_plan()?;
    Ok(if plan.is_empty() {
        VecDeque::new()
    } else {
        VecDeque::from([DealerTask::Deal(plan)])
    })
}

/// Applies `effects` to a copy of `balances` and collects dealer tasks, numbering picks from
/// `picks` (the hand's picks so far), without touching the room.
fn plan_effects(
    balances: &CoinBalances,
    picks: u32,
    effects: &[Effect],
) -> Result<Outcome, CoinError> {
    let mut outcome = Outcome {
        balances: balances.clone(),
        tasks: Vec::new(),
        hand_over: None,
        picks,
    };
    for effect in effects {
        match effect {
            Effect::MoveCoins { from, to, amount } => {
                outcome.balances.transfer(*from, *to, *amount)?;
            }
            Effect::Deal(steps) if !steps.is_empty() => {
                outcome.tasks.push(DealerTask::Deal(steps.clone()));
            }
            Effect::Reveal(slots) if !slots.is_empty() => {
                outcome.tasks.push(DealerTask::Reveal(slots.clone()));
            }
            Effect::Pick(slots) if !slots.is_empty() => {
                outcome.tasks.push(DealerTask::Pick {
                    pick: outcome.picks,
                    slots: slots.clone(),
                });
                outcome.picks = outcome.picks.saturating_add(1);
            }
            Effect::Transfer(moves) if !moves.is_empty() => {
                outcome.tasks.push(DealerTask::Transfer(moves.clone()));
            }
            Effect::Deal(_) | Effect::Reveal(_) | Effect::Pick(_) | Effect::Transfer(_) => {}
            Effect::HandOver { game_over } => {
                outcome.hand_over = Some(outcome.hand_over.unwrap_or(false) || *game_over);
            }
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::*;
    use crate::testing::{HighCard, HighCardAction, HighCardOptions};
    use crate::{
        verify_chain, ActionLog, Card, DeckSpec, GameRules, LogEntry, PrivateHand, RulesPlugin,
    };

    const STARTING: Coins = Coins::new(100);
    const STAKE: Coins = Coins::new(10);

    /// Test game driven entirely by its actions, to reach every room path.
    struct Scripted;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    enum Script {
        Pay { to: Seat, amount: Coins },
        Reveal(SlotId),
        DealPublic(SlotId),
        Pick(SlotId, SlotId),
        End { game_over: bool },
        Give(SlotId, Seat),
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct ScriptState {
        seats: SeatSet,
        public: Revealed,
        /// Hands before this one, carried by `next_hand`.
        earlier: u32,
    }

    impl GameRules for Scripted {
        type State = ScriptState;
        type Action = Script;
        type View = ();
        type Options = ();

        fn meta(&self) -> GameMeta {
            let id = GameId::new("scripted").unwrap();
            GameMeta::new(id, "Scripted", 2, 3, true, DeckSpec::SINGLE).unwrap()
        }

        fn new_hand(
            &self,
            _: &(),
            seats: &SeatSet,
            _: &CoinBalances,
        ) -> Result<ScriptState, RuleError> {
            Ok(ScriptState {
                seats: seats.clone(),
                public: Revealed::new(),
                earlier: 0,
            })
        }

        fn next_hand(
            &self,
            _: &(),
            prev: &ScriptState,
            seats: &SeatSet,
            coins: &CoinBalances,
        ) -> Result<ScriptState, RuleError> {
            Ok(ScriptState {
                earlier: prev.earlier + 1,
                ..self.new_hand(&(), seats, coins)?
            })
        }

        /// One private card per seat (slots 0..n), then one public card (slot n).
        fn deal_plan(&self, s: &ScriptState) -> Vec<DealStep> {
            let mut plan: Vec<DealStep> = s
                .seats
                .iter()
                .zip(0..)
                .map(|(seat, i)| DealStep::private(SlotId(i), seat))
                .collect();
            plan.push(DealStep::public(SlotId(s.seats.len() as u16)));
            plan
        }

        fn legal_actions(&self, _: &ScriptState, _: Seat, _: &PrivateHand) -> Vec<Script> {
            Vec::new()
        }

        fn apply(
            &self,
            s: &mut ScriptState,
            seat: Seat,
            a: &Script,
        ) -> Result<Vec<Effect>, RuleError> {
            if !s.seats.contains(seat) {
                return Err(RuleError::UnknownSeat(seat));
            }
            Ok(vec![match *a {
                Script::Pay { to, amount } => Effect::MoveCoins {
                    from: seat,
                    to,
                    amount,
                },
                Script::Reveal(slot) => Effect::Reveal(vec![slot]),
                Script::DealPublic(slot) => Effect::Deal(vec![DealStep::public(slot)]),
                Script::Pick(a, b) => Effect::Pick(vec![a, b]),
                Script::End { game_over } => Effect::HandOver { game_over },
                Script::Give(slot, to) => Effect::Transfer(vec![Transfer::new(slot, seat, to)]),
            }])
        }

        fn on_reveal(
            &self,
            s: &mut ScriptState,
            cards: &Revealed,
        ) -> Result<Vec<Effect>, RuleError> {
            s.public.extend(cards.iter());
            Ok(Vec::new())
        }

        fn view(&self, _: &ScriptState, _: Seat, _: &PrivateHand) {}
    }

    fn player() -> DisplayName {
        DisplayName::new("Player").unwrap()
    }

    fn card(slot: SlotId) -> Card {
        Card::from_index(slot.index() as u8).unwrap()
    }

    fn reveal(slots: &[u16]) -> Revealed {
        slots
            .iter()
            .map(|&i| (SlotId(i), card(SlotId(i))))
            .collect()
    }

    fn settings(game: &str, options: Vec<u8>) -> RoomSettings {
        RoomSettings {
            game: GameId::new(game).unwrap(),
            options,
            starting_coins: STARTING,
            rejoin_timeout_secs: 60,
            shuffle_rounds: None,
            stall_timeout: StallTimeout::DEFAULT,
            connection_limit: ConnectionLimit::DEFAULT,
        }
    }

    fn high_card_meta() -> GameMeta {
        HighCard::plugin().meta()
    }

    fn high_card_settings(stake: Coins) -> RoomSettings {
        settings("high-card", HighCardOptions { stake }.to_bytes().unwrap())
    }

    fn lobby(settings: RoomSettings, players: u8) -> Room {
        let mut room = Room::new(settings, player());
        for _ in 1..players {
            room.join(player()).unwrap();
        }
        room
    }

    /// A started high-card room after the initial (all private) deal.
    fn high_card(players: u8) -> Room {
        let mut room = lobby(high_card_settings(STAKE), players);
        room.start(Seat(0), &HighCard::plugin()).unwrap();
        room.dealer_done(&Revealed::new()).unwrap();
        assert_eq!(room.phase(), &Phase::Playing);
        room
    }

    /// A started scripted room after the initial deal (public slot `players`).
    fn scripted(players: u8) -> Room {
        let mut room = lobby(settings("scripted", Vec::new()), players);
        room.start(Seat(0), &RulesPlugin::new(Scripted)).unwrap();
        room.dealer_done(&reveal(&[u16::from(players)])).unwrap();
        assert_eq!(room.phase(), &Phase::Playing);
        room
    }

    fn act(room: &mut Room, seat: Seat, a: Script) -> Result<(), RoomError> {
        room.act(seat, &postcard::to_allocvec(&a).unwrap())
    }

    fn show(room: &mut Room, seat: Seat) {
        room.act(seat, &HighCardAction::Show.to_bytes().unwrap())
            .unwrap();
        room.dealer_done(&reveal(&[u16::from(seat.index())]))
            .unwrap();
    }

    fn coins(room: &Room, seat: u8) -> Option<u64> {
        room.balances().get(Seat(seat)).map(Coins::get)
    }

    fn invalid(input: &'static str, phase: &'static str) -> RoomError {
        RoomError::InvalidTransition { input, phase }
    }

    fn pay(to: u8, amount: u64) -> Script {
        Script::Pay {
            to: Seat(to),
            amount: Coins::new(amount),
        }
    }

    #[test]
    fn new_room_is_a_one_seat_lobby() {
        let room = Room::new(high_card_settings(STAKE), player());
        assert_eq!(room.phase(), &Phase::Lobby);
        assert_eq!(room.host(), Some(Seat(0)));
        assert_eq!(room.seats(), &SeatSet::first_n(1));
        assert!(room.game().is_none() && room.dealer_task().is_none());
        assert_eq!(room.hand_number(), 0);
    }

    #[test]
    fn lobby_join_and_leave_reuse_lowest_free_seat() {
        let mut room = lobby(high_card_settings(STAKE), 3);
        assert_eq!(room.seats(), &SeatSet::first_n(3));
        room.leave(Seat(1)).unwrap();
        assert_eq!(room.leave(Seat(1)), Err(RoomError::NotSeated(Seat(1))));
        assert_eq!(room.join_seat(), Ok(Seat(1)));
        assert_eq!(room.join(player()), Ok(Seat(1)));
        for i in 3..MAX_SEATS {
            assert_eq!(room.join(player()), Ok(Seat(i)));
        }
        assert_eq!(room.join_seat(), Err(RoomError::RoomFull));
        assert_eq!(room.join(player()), Err(RoomError::RoomFull));
        // A drop in the lobby is a leave.
        room.disconnect(Seat(4)).unwrap();
        assert!(!room.seats().contains(Seat(4)));
        assert!(room.disconnected().is_empty());
    }

    #[test]
    fn lobby_host_leaving_hands_over_and_empty_room_has_no_host() {
        let mut room = lobby(high_card_settings(STAKE), 3);
        room.leave(Seat(0)).unwrap();
        assert_eq!(room.host(), Some(Seat(1)));
        room.leave(Seat(2)).unwrap();
        room.leave(Seat(1)).unwrap();
        assert_eq!(room.host(), None);
        assert!(room.seats().is_empty());
        assert_eq!(room.join(player()), Ok(Seat(0)));
        assert_eq!(room.host(), Some(Seat(0)));
    }

    #[test]
    fn the_host_swaps_seats_in_the_lobby_only() {
        let mut room = lobby(high_card_settings(STAKE), 3);
        let shown = |room: &Room| -> Vec<String> {
            room.names().values().map(ToString::to_string).collect()
        };
        assert_eq!(shown(&room), ["Player", "Player (2)", "Player (3)"]);
        let before = room.state_hash().unwrap();
        assert_eq!(
            room.swap_seats(Seat(1), Seat(1), Seat(2)),
            Err(RoomError::NotHost(Seat(1)))
        );
        assert_eq!(
            room.swap_seats(Seat(0), Seat(1), Seat(5)),
            Err(RoomError::NotSeated(Seat(5)))
        );
        assert_eq!(
            room.swap_seats(Seat(0), Seat(2), Seat(2)),
            Err(RoomError::SameSeat(Seat(2)))
        );
        assert_eq!(
            room.state_hash().unwrap(),
            before,
            "refusals change nothing"
        );
        room.swap_seats(Seat(0), Seat(1), Seat(2)).unwrap();
        assert_eq!(shown(&room), ["Player", "Player (3)", "Player (2)"]);
        assert_eq!(room.seats(), &SeatSet::first_n(3));
        assert_ne!(room.state_hash().unwrap(), before);
        // The host role moves with the host.
        room.swap_seats(Seat(0), Seat(0), Seat(2)).unwrap();
        assert_eq!(shown(&room), ["Player (2)", "Player (3)", "Player"]);
        assert_eq!(room.host(), Some(Seat(2)));
        assert_eq!(
            room.swap_seats(Seat(0), Seat(0), Seat(1)),
            Err(RoomError::NotHost(Seat(0)))
        );
        // Swapping back restores the room exactly.
        room.swap_seats(Seat(2), Seat(0), Seat(2)).unwrap();
        room.swap_seats(Seat(0), Seat(1), Seat(2)).unwrap();
        assert_eq!(room.state_hash().unwrap(), before);
        room.start(Seat(0), &HighCard::plugin()).unwrap();
        assert_eq!(
            room.swap_seats(Seat(0), Seat(1), Seat(2)),
            Err(invalid("swap seats", "dealing"))
        );
    }

    #[test]
    fn only_the_host_changes_settings_and_only_in_the_lobby() {
        let mut room = lobby(high_card_settings(STAKE), 2);
        let new = RoomSettings {
            starting_coins: Coins::new(500),
            rejoin_timeout_secs: 30,
            ..high_card_settings(Coins::new(20))
        };
        assert_eq!(
            room.set_settings(Seat(1), new.clone(), &high_card_meta()),
            Err(RoomError::NotHost(Seat(1)))
        );
        room.set_settings(Seat(0), new.clone(), &high_card_meta())
            .unwrap();
        assert_eq!(room.settings(), &new);
        room.start(Seat(0), &HighCard::plugin()).unwrap();
        assert_eq!(coins(&room, 1), Some(500));
        assert_eq!(
            room.set_settings(Seat(0), new, &high_card_meta()),
            Err(invalid("change settings", "dealing"))
        );
    }

    #[test]
    fn shuffle_rounds_come_from_the_game_unless_the_host_overrides_them() {
        let meta = HighCard::plugin().meta();
        assert_eq!(meta.shuffle_rounds(), ShuffleRounds::DEFAULT);
        let mut room = lobby(high_card_settings(STAKE), 2);
        assert_eq!(room.shuffle_rounds(), None, "no game yet");
        assert_eq!(
            room.settings().shuffle_rounds_for(&meta),
            ShuffleRounds::DEFAULT
        );
        room.start(Seat(0), &HighCard::plugin()).unwrap();
        assert_eq!(room.shuffle_rounds(), Some(ShuffleRounds::DEFAULT));

        let k = ShuffleRounds::new(48).unwrap();
        let mut room = lobby(high_card_settings(STAKE), 2);
        let host_choice = RoomSettings {
            shuffle_rounds: Some(k),
            ..high_card_settings(STAKE)
        };
        assert_eq!(
            room.set_settings(Seat(1), host_choice.clone(), &high_card_meta()),
            Err(RoomError::NotHost(Seat(1)))
        );
        room.set_settings(Seat(0), host_choice.clone(), &high_card_meta())
            .unwrap();
        assert_ne!(
            room.state_hash().unwrap(),
            lobby(high_card_settings(STAKE), 2).state_hash().unwrap(),
            "the override is part of the state"
        );
        room.start(Seat(0), &HighCard::plugin()).unwrap();
        assert_eq!(room.shuffle_rounds(), Some(k));
        assert_eq!(
            room.set_settings(Seat(0), high_card_settings(STAKE), &high_card_meta()),
            Err(invalid("change settings", "dealing"))
        );
        assert_eq!(room.shuffle_rounds(), Some(k), "fixed for the game");
        // Out-of-range values cannot be built or decoded.
        let mut bytes = postcard::to_allocvec(&host_choice).unwrap();
        let at = bytes.len() - 3;
        assert_eq!(bytes[at], 48);
        bytes[at] = 39;
        assert!(postcard::from_bytes::<RoomSettings>(&bytes).is_err());
    }

    #[test]
    fn stall_timeout_is_a_bounded_lobby_setting() {
        assert_eq!(
            high_card_settings(STAKE).stall_timeout,
            StallTimeout::DEFAULT
        );
        assert_eq!(StallTimeout::DEFAULT.secs(), 60);
        assert_eq!(StallTimeout::new(30), Ok(StallTimeout::MIN));
        assert_eq!(StallTimeout::new(180), Ok(StallTimeout::MAX));
        assert_eq!(StallTimeout::new(29), Err(MetaError::StallTimeout(29)));
        assert_eq!(StallTimeout::new(181), Err(MetaError::StallTimeout(181)));
        assert_eq!(
            MetaError::StallTimeout(29).to_string(),
            "a 29 s stall timeout is outside 30..=180 s"
        );

        let mut room = lobby(high_card_settings(STAKE), 2);
        let host_choice = RoomSettings {
            stall_timeout: StallTimeout::MIN,
            ..high_card_settings(STAKE)
        };
        assert_eq!(
            room.set_settings(Seat(1), host_choice.clone(), &high_card_meta()),
            Err(RoomError::NotHost(Seat(1)))
        );
        room.set_settings(Seat(0), host_choice.clone(), &high_card_meta())
            .unwrap();
        assert_ne!(
            room.state_hash().unwrap(),
            lobby(high_card_settings(STAKE), 2).state_hash().unwrap(),
            "the stall timeout is part of the state"
        );
        room.start(Seat(0), &HighCard::plugin()).unwrap();
        assert_eq!(
            room.set_settings(Seat(0), high_card_settings(STAKE), &high_card_meta()),
            Err(invalid("change settings", "dealing"))
        );
        assert_eq!(room.settings().stall_timeout, StallTimeout::MIN);

        let mut bytes = postcard::to_allocvec(&host_choice).unwrap();
        let at = bytes.len() - 2;
        assert_eq!(bytes[at], 30);
        bytes[at] = 29;
        assert!(postcard::from_bytes::<RoomSettings>(&bytes).is_err());
    }

    #[test]
    fn connection_limit_is_a_bounded_lobby_setting() {
        assert_eq!(
            high_card_settings(STAKE).connection_limit,
            ConnectionLimit::DEFAULT
        );
        assert_eq!(ConnectionLimit::DEFAULT.peers(), MAX_SEATS + 7);
        assert_eq!(ConnectionLimit::new(2), Ok(ConnectionLimit::MIN));
        assert_eq!(ConnectionLimit::new(32), Ok(ConnectionLimit::MAX));
        assert_eq!(ConnectionLimit::new(1), Err(MetaError::ConnectionLimit(1)));
        assert_eq!(
            ConnectionLimit::new(33),
            Err(MetaError::ConnectionLimit(33))
        );
        assert_eq!(
            MetaError::ConnectionLimit(1).to_string(),
            "a limit of 1 peers is outside 2..=32"
        );
        assert_eq!(ConnectionLimit::MAX.to_string(), "32 peers");

        // The room's floor is its game's player maximum: 2 fits a two-player game, a
        // ten-player game needs 10.
        let two = ConnectionLimit::new(2).unwrap();
        let duel = GameMeta::new(
            GameId::new("high-card").unwrap(),
            "Duel",
            2,
            2,
            true,
            crate::DeckSpec::SINGLE,
        )
        .unwrap();
        assert_eq!(two.check(&duel), Ok(()));
        let below = MetaError::ConnectionLimitBelowPlayers {
            limit: 9,
            max_players: 10,
        };
        assert_eq!(
            ConnectionLimit::new(9).unwrap().check(&high_card_meta()),
            Err(below.clone())
        );
        assert_eq!(
            below.to_string(),
            "a limit of 9 peers cannot hold a full table of 10 players"
        );
        assert_eq!(
            ConnectionLimit::new(10).unwrap().check(&high_card_meta()),
            Ok(())
        );

        let mut room = lobby(high_card_settings(STAKE), 2);
        let host_choice = RoomSettings {
            connection_limit: ConnectionLimit::new(10).unwrap(),
            ..high_card_settings(STAKE)
        };
        assert_eq!(
            room.set_settings(Seat(1), host_choice.clone(), &high_card_meta()),
            Err(RoomError::NotHost(Seat(1)))
        );
        let too_low = RoomSettings {
            connection_limit: ConnectionLimit::new(9).unwrap(),
            ..high_card_settings(STAKE)
        };
        assert_eq!(
            room.set_settings(Seat(0), too_low, &high_card_meta()),
            Err(RoomError::Players(below))
        );
        // Settings are checked against the meta of their own game.
        let other = RoomSettings {
            game: GameId::new("bluff").unwrap(),
            ..host_choice.clone()
        };
        assert!(matches!(
            room.set_settings(Seat(0), other, &high_card_meta()),
            Err(RoomError::WrongGame { .. })
        ));
        room.set_settings(Seat(0), host_choice.clone(), &high_card_meta())
            .unwrap();
        assert_ne!(
            room.state_hash().unwrap(),
            lobby(high_card_settings(STAKE), 2).state_hash().unwrap(),
            "the connection limit is part of the state"
        );
        room.start(Seat(0), &HighCard::plugin()).unwrap();
        assert_eq!(
            room.set_settings(Seat(0), high_card_settings(STAKE), &high_card_meta()),
            Err(invalid("change settings", "dealing"))
        );
        assert_eq!(room.settings().connection_limit.peers(), 10);

        // A limit that suits a smaller game is refused when the bigger game starts.
        let mut room = lobby(
            RoomSettings {
                connection_limit: two,
                ..high_card_settings(STAKE)
            },
            2,
        );
        assert!(matches!(
            room.start(Seat(0), &HighCard::plugin()),
            Err(RoomError::Players(
                MetaError::ConnectionLimitBelowPlayers { .. }
            ))
        ));

        let mut bytes = postcard::to_allocvec(&host_choice).unwrap();
        let last = bytes.len() - 1;
        assert_eq!(bytes[last], 10);
        bytes[last] = 1;
        assert!(postcard::from_bytes::<RoomSettings>(&bytes).is_err());
        bytes[last] = 33;
        assert!(postcard::from_bytes::<RoomSettings>(&bytes).is_err());
    }

    #[test]
    fn start_checks_host_game_player_count_and_options() {
        let plugin = HighCard::plugin();
        let mut room = Room::new(high_card_settings(STAKE), player());
        assert!(matches!(
            room.start(Seat(0), &plugin),
            Err(RoomError::Players(MetaError::TooFewPlayers {
                count: 1,
                min: 2
            }))
        ));
        room.join(player()).unwrap();
        assert_eq!(
            room.start(Seat(1), &plugin),
            Err(RoomError::NotHost(Seat(1)))
        );
        assert!(matches!(
            room.start(Seat(0), &RulesPlugin::new(Scripted)),
            Err(RoomError::WrongGame { .. })
        ));

        room.set_settings(
            Seat(0),
            settings("high-card", vec![0xff]),
            &high_card_meta(),
        )
        .unwrap();
        assert_eq!(
            room.start(Seat(0), &plugin),
            Err(RoomError::Rules(RuleError::Decode("options")))
        );
        // Starting coins below the stake: the rules refuse the first hand.
        room.set_settings(
            Seat(0),
            high_card_settings(Coins::new(500)),
            &high_card_meta(),
        )
        .unwrap();
        assert!(matches!(
            room.start(Seat(0), &plugin),
            Err(RoomError::Rules(RuleError::Coins(_)))
        ));
        assert_eq!(room.phase(), &Phase::Lobby);
        assert!(room.game().is_none());
    }

    #[test]
    fn start_deals_the_first_hand() {
        let mut room = lobby(high_card_settings(STAKE), 3);
        room.start(Seat(0), &HighCard::plugin()).unwrap();
        assert_eq!(room.phase(), &Phase::Dealing);
        assert_eq!(room.hand_number(), 1);
        assert_eq!(room.meta().unwrap().id().as_str(), "high-card");
        let equal = CoinBalances::equal(room.seats().iter(), STARTING).unwrap();
        assert_eq!(room.balances(), &equal);
        assert_eq!(room.hand_start_balances(), &equal);
        assert_eq!(
            room.dealer_task(),
            Some(&DealerTask::Deal(vec![
                DealStep::private(SlotId(0), Seat(0)),
                DealStep::private(SlotId(1), Seat(1)),
                DealStep::private(SlotId(2), Seat(2)),
            ]))
        );
        assert_eq!(
            room.start(Seat(0), &HighCard::plugin()),
            Err(invalid("start", "dealing"))
        );
    }

    #[test]
    fn dealing_waits_for_the_dealer() {
        let mut room = lobby(settings("scripted", Vec::new()), 2);
        room.start(Seat(0), &RulesPlugin::new(Scripted)).unwrap();
        assert_eq!(
            room.dealer_task().unwrap().public_slots(),
            BTreeSet::from([SlotId(2)])
        );
        assert_eq!(
            act(&mut room, Seat(0), pay(1, 1)),
            Err(invalid("act", "dealing"))
        );
        // Private slots never pass through the room; the public slot must.
        assert_eq!(
            room.dealer_done(&reveal(&[0, 2])),
            Err(RoomError::RevealMismatch)
        );
        assert_eq!(
            room.dealer_done(&Revealed::new()),
            Err(RoomError::RevealMismatch)
        );
        room.dealer_done(&reveal(&[2])).unwrap();
        assert_eq!(room.phase(), &Phase::Playing);
        assert_eq!(
            room.dealer_done(&reveal(&[2])),
            Err(RoomError::NoDealerTask)
        );
    }

    #[test]
    fn coin_effects_and_dealer_tasks_during_play() {
        let mut room = scripted(2);
        act(&mut room, Seat(0), pay(1, 30)).unwrap();
        assert_eq!((coins(&room, 0), coins(&room, 1)), (Some(70), Some(130)));

        act(&mut room, Seat(1), Script::DealPublic(SlotId(3))).unwrap();
        assert_eq!(
            room.dealer_task(),
            Some(&DealerTask::Deal(vec![DealStep::public(SlotId(3))]))
        );
        assert_eq!(
            act(&mut room, Seat(1), pay(0, 1)),
            Err(RoomError::AwaitingDealer)
        );
        room.dealer_done(&reveal(&[3])).unwrap();

        act(&mut room, Seat(0), Script::Reveal(SlotId(0))).unwrap();
        assert_eq!(
            room.dealer_task(),
            Some(&DealerTask::Reveal(vec![SlotId(0)]))
        );
        assert_eq!(
            room.dealer_done(&reveal(&[1])),
            Err(RoomError::RevealMismatch)
        );
        room.dealer_done(&reveal(&[0])).unwrap();
        assert!(room.dealer_task().is_none());
        assert_eq!(room.phase(), &Phase::Playing);
    }

    #[test]
    fn transfers_wait_for_the_dealer_and_report_no_cards() {
        let mut room = scripted(2);
        let before = room.state_hash().unwrap();
        let public = |room: &Room| {
            let state = room.game().unwrap().state().unwrap();
            postcard::from_bytes::<ScriptState>(&state).unwrap().public
        };
        let shown = public(&room);
        act(&mut room, Seat(0), Script::Give(SlotId(1), Seat(1))).unwrap();
        assert_ne!(room.state_hash().unwrap(), before);
        let task = room.dealer_task().unwrap().clone();
        assert_eq!(
            task,
            DealerTask::Transfer(vec![Transfer::new(SlotId(1), Seat(0), Seat(1))])
        );
        assert!(task.public_slots().is_empty());
        assert!(task.fits(&Revealed::new()));
        assert!(!task.fits(&reveal(&[1])));
        assert_eq!(
            act(&mut room, Seat(1), Script::Pick(SlotId(2), SlotId(0))),
            Err(RoomError::AwaitingDealer)
        );
        assert_eq!(
            room.dealer_done(&reveal(&[1])),
            Err(RoomError::RevealMismatch)
        );
        room.dealer_done(&Revealed::new()).unwrap();
        assert!(room.dealer_task().is_none());
        assert_eq!(public(&room), shown, "nothing became public");
        act(
            &mut room,
            Seat(1),
            Script::Pay {
                to: Seat(0),
                amount: STAKE,
            },
        )
        .unwrap();
    }

    #[test]
    fn picks_are_numbered_per_hand_and_report_one_candidate() {
        let mut room = scripted(2);
        let before = room.state_hash().unwrap();
        act(&mut room, Seat(0), Script::Pick(SlotId(2), SlotId(0))).unwrap();
        assert_ne!(room.state_hash().unwrap(), before);
        let task = room.dealer_task().unwrap().clone();
        assert_eq!(
            task,
            DealerTask::Pick {
                pick: 0,
                slots: vec![SlotId(2), SlotId(0)]
            }
        );
        assert!(task.public_slots().is_empty());
        for bad in [reveal(&[]), reveal(&[1]), reveal(&[0, 2])] {
            assert!(!task.fits(&bad));
            assert_eq!(room.dealer_done(&bad), Err(RoomError::RevealMismatch));
        }
        assert!(task.fits(&reveal(&[0])));
        room.dealer_done(&reveal(&[0])).unwrap();
        assert!(room.dealer_task().is_none());
        let game = room.game().unwrap();
        let state: ScriptState = postcard::from_bytes(&game.state().unwrap()).unwrap();
        assert!(state.public.contains(SlotId(0)));

        act(&mut room, Seat(1), Script::Pick(SlotId(2), SlotId(0))).unwrap();
        assert!(matches!(
            room.dealer_task(),
            Some(DealerTask::Pick { pick: 1, .. })
        ));
        room.dealer_done(&reveal(&[2])).unwrap();
        // A new hand numbers its picks from 0 again.
        act(&mut room, Seat(0), Script::End { game_over: false }).unwrap();
        while let Some(task) = room.dealer_task().cloned() {
            let slots: Vec<u16> = task.public_slots().iter().map(|s| s.0).collect();
            room.dealer_done(&reveal(&slots)).unwrap();
        }
        act(&mut room, Seat(0), Script::Pick(SlotId(2), SlotId(0))).unwrap();
        assert!(matches!(
            room.dealer_task(),
            Some(DealerTask::Pick { pick: 0, .. })
        ));
    }

    #[test]
    fn rejected_steps_leave_the_room_unchanged() {
        let mut room = scripted(2);
        let state = room.game().unwrap().state().unwrap();
        let balances = room.balances().clone();
        assert!(matches!(
            act(&mut room, Seat(0), pay(1, 1000)),
            Err(RoomError::Coins(CoinError::Insufficient { .. }))
        ));
        assert!(matches!(
            act(&mut room, Seat(0), pay(7, 1)),
            Err(RoomError::Coins(CoinError::UnknownSeat(Seat(7))))
        ));
        assert_eq!(
            act(&mut room, Seat(5), pay(0, 1)),
            Err(RoomError::NotSeated(Seat(5)))
        );
        assert_eq!(
            room.act(Seat(0), &[0xff]),
            Err(RoomError::Rules(RuleError::Decode("action")))
        );
        assert_eq!(room.game().unwrap().state().unwrap(), state);
        assert_eq!(room.balances(), &balances);
    }

    #[test]
    fn checking_an_action_gives_the_act_verdict_and_changes_nothing() {
        let mut room = scripted(2);
        let before = room.state_hash().unwrap();
        let check = |room: &mut Room, seat: u8, a: Script| {
            room.check_act(Seat(seat), &postcard::to_allocvec(&a).unwrap())
        };
        // Legal, even with effects (a coin move, a dealer task): accepted, not applied.
        assert_eq!(check(&mut room, 0, pay(1, 1)), Ok(()));
        assert_eq!(check(&mut room, 0, Script::Reveal(SlotId(0))), Ok(()));
        assert_eq!(room.state_hash().unwrap(), before);
        assert!(room.dealer_task().is_none());
        // Refused by the rules or the coin plan, as `act` would refuse it.
        assert!(matches!(
            check(&mut room, 0, pay(1, 1000)),
            Err(RoomError::Coins(CoinError::Insufficient { .. }))
        ));
        assert_eq!(
            room.check_act(Seat(0), &[0xff]),
            Err(RoomError::Rules(RuleError::Decode("action")))
        );
        assert_eq!(room.state_hash().unwrap(), before);
        act(&mut room, Seat(0), Script::Reveal(SlotId(0))).unwrap();
        assert_eq!(
            check(&mut room, 1, pay(0, 1)),
            Err(RoomError::AwaitingDealer)
        );
    }

    #[test]
    fn hand_over_settles_coins_and_deals_the_next_hand() {
        let mut room = high_card(3);
        show(&mut room, Seat(0));
        show(&mut room, Seat(1));
        // 4♣ (seat 2) beats 2♣ and 3♣.
        show(&mut room, Seat(2));
        assert_eq!(
            (coins(&room, 0), coins(&room, 1), coins(&room, 2)),
            (Some(90), Some(90), Some(120))
        );
        assert_eq!(room.phase(), &Phase::Dealing);
        assert_eq!(room.hand_number(), 2);
        assert_eq!(room.hand_start_balances(), room.balances());
        assert!(matches!(room.dealer_task(), Some(DealerTask::Deal(_))));
    }

    #[test]
    fn game_over_ends_the_game() {
        let mut room = scripted(2);
        act(&mut room, Seat(0), pay(1, 5)).unwrap();
        act(&mut room, Seat(1), Script::End { game_over: true }).unwrap();
        assert_eq!(
            room.phase(),
            &Phase::Ended {
                reason: EndReason::GameOver
            }
        );
        assert_eq!(coins(&room, 1), Some(105));
        assert_eq!(room.join(player()), Err(invalid("join", "ended")));
        assert_eq!(
            act(&mut room, Seat(0), pay(1, 1)),
            Err(invalid("act", "ended"))
        );
        assert_eq!(
            room.disconnect(Seat(0)),
            Err(invalid("disconnect", "ended"))
        );
        assert_eq!(
            room.end_game(Seat(0)),
            Err(invalid("end the game", "ended"))
        );
    }

    #[test]
    fn next_hand_that_cannot_start_ends_the_game() {
        let mut room = lobby(high_card_settings(STARTING), 2);
        room.start(Seat(0), &HighCard::plugin()).unwrap();
        room.dealer_done(&Revealed::new()).unwrap();
        show(&mut room, Seat(0));
        show(&mut room, Seat(1));
        assert!(matches!(
            room.phase(),
            Phase::Ended {
                reason: EndReason::HandStartFailed(RuleError::Coins(_))
            }
        ));
        assert_eq!((coins(&room, 0), coins(&room, 1)), (Some(0), Some(200)));
    }

    #[test]
    fn host_can_end_the_game() {
        let mut room = high_card(2);
        assert_eq!(room.end_game(Seat(1)), Err(RoomError::NotHost(Seat(1))));
        room.end_game(Seat(0)).unwrap();
        assert_eq!(
            room.phase(),
            &Phase::Ended {
                reason: EndReason::HostEnded
            }
        );
        let mut lobby = lobby(high_card_settings(STAKE), 2);
        assert_eq!(
            lobby.end_game(Seat(0)),
            Err(invalid("end the game", "lobby"))
        );
    }

    #[test]
    fn drop_pauses_until_everyone_rejoins() {
        let mut room = high_card(3);
        room.disconnect(Seat(1)).unwrap();
        let paused = Phase::Paused {
            resume: Resume::Playing,
        };
        assert_eq!(room.phase(), &paused);
        assert_eq!(
            room.disconnect(Seat(1)),
            Err(RoomError::AlreadyDisconnected(Seat(1)))
        );
        assert_eq!(
            room.act(Seat(0), &HighCardAction::Show.to_bytes().unwrap()),
            Err(invalid("act", "paused"))
        );
        room.disconnect(Seat(2)).unwrap();
        room.reconnect(Seat(1)).unwrap();
        assert_eq!(room.phase(), &paused);
        assert_eq!(
            room.reconnect(Seat(1)),
            Err(RoomError::NotDisconnected(Seat(1)))
        );
        room.reconnect(Seat(2)).unwrap();
        assert_eq!(room.phase(), &Phase::Playing);
        // Same seat and hand: play continues where it stopped.
        show(&mut room, Seat(0));
        assert_eq!(room.hand_number(), 1);
    }

    #[test]
    fn drop_while_dealing_resumes_dealing() {
        let mut room = lobby(high_card_settings(STAKE), 2);
        room.start(Seat(0), &HighCard::plugin()).unwrap();
        room.disconnect(Seat(1)).unwrap();
        assert_eq!(
            room.phase(),
            &Phase::Paused {
                resume: Resume::Dealing
            }
        );
        assert_eq!(
            room.dealer_done(&Revealed::new()),
            Err(invalid("finish a dealer task", "paused"))
        );
        room.reconnect(Seat(1)).unwrap();
        assert_eq!(room.phase(), &Phase::Dealing);
        room.dealer_done(&Revealed::new()).unwrap();
        assert_eq!(room.phase(), &Phase::Playing);
    }

    #[test]
    fn lobby_rejects_in_game_inputs() {
        let mut room = lobby(high_card_settings(STAKE), 2);
        assert_eq!(room.reconnect(Seat(1)), Err(invalid("reconnect", "lobby")));
        assert_eq!(
            room.timeout(Seat(1)),
            Err(invalid("time out a seat", "lobby"))
        );
        assert_eq!(room.kick(Seat(1)), Err(invalid("kick", "lobby")));
        assert_eq!(
            room.next_hand(),
            Err(invalid("start the next hand", "lobby"))
        );
        assert_eq!(room.act(Seat(0), &[]), Err(invalid("act", "lobby")));
        assert_eq!(
            room.dealer_done(&Revealed::new()),
            Err(invalid("finish a dealer task", "lobby"))
        );
    }

    #[test]
    fn timeout_aborts_restores_coins_and_removes_the_seat() {
        let mut room = scripted(3);
        act(&mut room, Seat(0), pay(1, 40)).unwrap();
        assert_eq!(
            room.timeout(Seat(2)),
            Err(invalid("time out a seat", "playing"))
        );
        room.disconnect(Seat(2)).unwrap();
        assert_eq!(
            room.timeout(Seat(1)),
            Err(RoomError::NotDisconnected(Seat(1)))
        );
        room.timeout(Seat(2)).unwrap();

        assert_eq!(room.phase(), &Phase::HandAborted);
        assert_eq!(room.seats(), &SeatSet::first_n(2));
        assert_eq!(room.removed(), &SeatSet::from_iter([Seat(2)]));
        assert!(room.disconnected().is_empty() && room.dealer_task().is_none());
        // Pre-hand coins restored; the removed seat's balance is gone.
        let restored = CoinBalances::equal(SeatSet::first_n(2).iter(), STARTING).unwrap();
        assert_eq!(room.balances(), &restored);
        assert_eq!(room.hand_start_balances(), &restored);

        assert_eq!(room.reconnect(Seat(2)), Err(RoomError::Removed(Seat(2))));
        assert_eq!(room.act(Seat(0), &[]), Err(invalid("act", "hand-aborted")));
        room.next_hand().unwrap();
        assert_eq!(room.phase(), &Phase::Dealing);
        assert_eq!(room.hand_number(), 2);
        assert_eq!(
            room.dealer_task().unwrap().public_slots(),
            BTreeSet::from([SlotId(2)])
        );
    }

    #[test]
    fn kick_aborts_the_hand() {
        let mut room = scripted(3);
        act(&mut room, Seat(1), pay(0, 25)).unwrap();
        room.kick(Seat(1)).unwrap();
        assert_eq!(room.phase(), &Phase::HandAborted);
        assert_eq!((coins(&room, 0), coins(&room, 1)), (Some(100), None));
        assert_eq!(room.kick(Seat(1)), Err(RoomError::Removed(Seat(1))));
        assert_eq!(room.kick(Seat(9)), Err(RoomError::NotSeated(Seat(9))));
    }

    #[test]
    fn leaving_mid_game_removes_the_seat() {
        let mut room = scripted(3);
        act(&mut room, Seat(0), pay(2, 10)).unwrap();
        room.leave(Seat(2)).unwrap();
        assert_eq!(room.phase(), &Phase::HandAborted);
        assert_eq!(coins(&room, 0), Some(100));
        assert!(room.removed().contains(Seat(2)));
    }

    #[test]
    fn removal_below_min_players_ends_the_game() {
        let mut room = scripted(2);
        act(&mut room, Seat(0), pay(1, 50)).unwrap();
        room.disconnect(Seat(1)).unwrap();
        room.timeout(Seat(1)).unwrap();
        assert_eq!(
            room.phase(),
            &Phase::Ended {
                reason: EndReason::TooFewPlayers
            }
        );
        assert_eq!(coins(&room, 0), Some(100));
        assert_eq!(
            room.next_hand(),
            Err(invalid("start the next hand", "ended"))
        );
    }

    #[test]
    fn drop_after_abort_pauses_the_next_hand() {
        let mut room = scripted(3);
        room.kick(Seat(2)).unwrap();
        room.disconnect(Seat(1)).unwrap();
        assert_eq!(room.phase(), &Phase::HandAborted);
        room.next_hand().unwrap();
        assert_eq!(
            room.phase(),
            &Phase::Paused {
                resume: Resume::Dealing
            }
        );
        room.reconnect(Seat(1)).unwrap();
        assert_eq!(room.phase(), &Phase::Dealing);
    }

    #[test]
    fn host_drop_hands_over_to_next_connected_seat() {
        let mut room = high_card(4);
        room.disconnect(Seat(1)).unwrap();
        room.disconnect(Seat(0)).unwrap();
        assert_eq!(room.host(), Some(Seat(2)));
        // The old host rejoins as a normal player.
        room.reconnect(Seat(0)).unwrap();
        assert_eq!(room.host(), Some(Seat(2)));
        // Wraps around in seat order, skipping disconnected seats.
        room.disconnect(Seat(3)).unwrap();
        room.disconnect(Seat(2)).unwrap();
        assert_eq!(room.host(), Some(Seat(0)));
        assert_eq!(room.end_game(Seat(2)), Err(RoomError::NotHost(Seat(2))));
    }

    #[test]
    fn host_removal_hands_over() {
        let mut room = scripted(3);
        room.disconnect(Seat(0)).unwrap();
        assert_eq!(room.host(), Some(Seat(1)));
        room.reconnect(Seat(0)).unwrap();
        room.kick(Seat(1)).unwrap();
        assert_eq!(room.host(), Some(Seat(2)));

        // When nobody else is connected the host role stays put until a removal forces it.
        let mut room = scripted(3);
        room.disconnect(Seat(1)).unwrap();
        room.disconnect(Seat(2)).unwrap();
        room.disconnect(Seat(0)).unwrap();
        assert_eq!(room.host(), Some(Seat(0)));
        room.timeout(Seat(0)).unwrap();
        assert_eq!(room.host(), Some(Seat(1)));
    }

    #[test]
    fn late_joiners_take_a_seat_at_the_next_hand() {
        let mut room = scripted(2);
        let before = room.state_hash().unwrap();
        assert_eq!(room.join_seat(), Ok(Seat(2)));
        assert_eq!(room.state_hash().unwrap(), before);
        assert_eq!(room.join(player()), Ok(Seat(2)));
        assert_eq!(room.pending(), &SeatSet::from_iter([Seat(2)]));
        // Scripted allows at most 3 players, pending seats included.
        assert_eq!(room.join_seat(), Err(RoomError::RoomFull));
        assert_eq!(room.join(player()), Err(RoomError::RoomFull));
        assert_eq!(
            act(&mut room, Seat(2), pay(0, 1)),
            Err(RoomError::NotSeated(Seat(2)))
        );

        act(&mut room, Seat(0), pay(1, 10)).unwrap();
        act(&mut room, Seat(1), Script::End { game_over: false }).unwrap();
        assert_eq!(room.seats(), &SeatSet::first_n(3));
        assert!(room.pending().is_empty());
        assert_eq!(
            (coins(&room, 0), coins(&room, 1), coins(&room, 2)),
            (Some(90), Some(110), Some(100))
        );
        assert_eq!(room.hand_start_balances(), room.balances());
        room.dealer_done(&reveal(&[3])).unwrap();
        act(&mut room, Seat(2), pay(0, 1)).unwrap();
    }

    #[test]
    fn later_hands_start_from_the_previous_state() {
        let earlier = |room: &Room| {
            let state = room.game().unwrap().state().unwrap();
            postcard::from_bytes::<ScriptState>(&state).unwrap().earlier
        };
        let mut room = scripted(3);
        assert_eq!(earlier(&room), 0);
        act(&mut room, Seat(1), Script::End { game_over: false }).unwrap();
        assert_eq!(earlier(&room), 1);
        room.dealer_done(&reveal(&[3])).unwrap();
        // An aborted hand is a previous hand too; the next one gets its state.
        room.kick(Seat(2)).unwrap();
        assert_eq!(room.phase(), &Phase::HandAborted);
        room.next_hand().unwrap();
        assert_eq!(earlier(&room), 2);
        assert_eq!(room.seats(), &SeatSet::first_n(2));
        // A new game starts afresh.
        assert_eq!(earlier(&scripted(2)), 0);
    }

    #[test]
    fn names_are_numbered_fixed_and_freed_with_their_seat() {
        let name = |s| DisplayName::new(s).unwrap();
        let shown = |room: &Room, seat| room.name(Seat(seat)).map(|n| n.to_string());
        let mut room = Room::new(settings("scripted", Vec::new()), name("Achal"));
        assert_eq!(room.join(name("achal")), Ok(Seat(1)));
        assert_eq!(room.join(name("Bea")), Ok(Seat(2)));
        assert_eq!(shown(&room, 1).as_deref(), Some("achal (2)"));
        // A seat freed in the lobby frees its name; a newcomer takes the lowest free number.
        room.leave(Seat(0)).unwrap();
        assert_eq!(shown(&room, 0), None);
        assert_eq!(room.join(name("ACHAL")), Ok(Seat(0)));
        assert_eq!(shown(&room, 0).as_deref(), Some("ACHAL"));
        assert_eq!(shown(&room, 1).as_deref(), Some("achal (2)"));

        room.start(Seat(1), &RulesPlugin::new(Scripted)).unwrap();
        // A removed seat keeps its name for the rest of the game, so it stays numbered.
        room.kick(Seat(0)).unwrap();
        assert_eq!(shown(&room, 0).as_deref(), Some("ACHAL"));
        assert_eq!(room.join(name("Achal")), Ok(Seat(3)));
        assert_eq!(shown(&room, 3).as_deref(), Some("Achal (3)"));
        // A pending seat that leaves frees its name.
        room.leave(Seat(3)).unwrap();
        assert_eq!(shown(&room, 3), None);
        assert_eq!(room.names().len(), 3);
    }

    #[test]
    fn pending_seats_can_leave_and_removed_seats_are_not_reused() {
        let mut room = scripted(3);
        room.kick(Seat(1)).unwrap();
        assert_eq!(room.join(player()), Ok(Seat(3)));
        room.leave(Seat(3)).unwrap();
        assert!(room.pending().is_empty());
        assert_eq!(room.join(player()), Ok(Seat(3)));
        room.disconnect(Seat(3)).unwrap();
        assert!(room.pending().is_empty());
        // A pending seat counts towards the minimum, so the game continues.
        assert_eq!(room.join(player()), Ok(Seat(3)));
        room.kick(Seat(2)).unwrap();
        assert_eq!(room.phase(), &Phase::HandAborted);
        room.next_hand().unwrap();
        assert_eq!(room.seats(), &SeatSet::from_iter([Seat(0), Seat(3)]));
    }

    #[test]
    fn same_inputs_give_the_same_room() {
        let run = || {
            let mut room = high_card(3);
            room.act(Seat(0), &HighCardAction::Fold.to_bytes().unwrap())
                .unwrap();
            show(&mut room, Seat(1));
            room.disconnect(Seat(2)).unwrap();
            room.reconnect(Seat(2)).unwrap();
            show(&mut room, Seat(2));
            room.dealer_done(&Revealed::new()).unwrap();
            (
                room.game().unwrap().state().unwrap(),
                room.balances().clone(),
                room.hand_number(),
                format!("{room:?}"),
            )
        };
        assert_eq!(run(), run());
    }

    /// Room inputs as log payloads (the real wire format lives in `protocol`).
    #[derive(Clone, Debug, Serialize, Deserialize)]
    enum Input {
        Join,
        Start,
        Act(Seat, HighCardAction),
        DealerDone(Revealed),
        Disconnect(Seat),
        Reconnect(Seat),
        Kick(Seat),
        NextHand,
    }

    fn apply(room: &mut Room, input: &Input) -> Result<(), RoomError> {
        match input {
            Input::Join => room.join(player()).map(|_| ()),
            Input::Start => room.start(Seat(0), &HighCard::plugin()),
            Input::Act(seat, a) => room.act(*seat, &a.to_bytes().unwrap()),
            Input::DealerDone(cards) => room.dealer_done(cards),
            Input::Disconnect(seat) => room.disconnect(*seat),
            Input::Reconnect(seat) => room.reconnect(*seat),
            Input::Kick(seat) => room.kick(*seat),
            Input::NextHand => room.next_hand(),
        }
    }

    /// Two hands of high card with a pause, then a kick that aborts the third hand.
    fn script() -> Vec<Input> {
        use HighCardAction::{Fold, Show};
        vec![
            Input::Join,
            Input::Join,
            Input::Start,
            Input::DealerDone(Revealed::new()),
            Input::Act(Seat(0), Fold),
            Input::Act(Seat(1), Show),
            Input::DealerDone(reveal(&[1])),
            Input::Disconnect(Seat(2)),
            Input::Reconnect(Seat(2)),
            Input::Act(Seat(2), Show),
            Input::DealerDone(reveal(&[2])),
            Input::DealerDone(Revealed::new()),
            Input::Act(Seat(0), Show),
            Input::DealerDone(reveal(&[0])),
            Input::Act(Seat(1), Fold),
            Input::Act(Seat(2), Fold),
            Input::DealerDone(Revealed::new()),
            Input::Kick(Seat(1)),
            Input::NextHand,
        ]
    }

    /// Applies one logged input, recording a checkpoint if it ended a hand; returns the
    /// room's state hash afterwards.
    fn step(room: &mut Room, log: &mut ActionLog, payload: &[u8]) -> Digest {
        let input: Input = postcard::from_bytes(payload).unwrap();
        let hand = room.hand_number();
        let in_hand = room.phase().in_hand();
        apply(room, &input).unwrap();
        let hash = room.state_hash().unwrap();
        if in_hand && (room.hand_number() > hand || !room.phase().in_hand()) {
            log.checkpoint(hash).unwrap();
        }
        hash
    }

    /// The sequencer appends and applies each input; returns its log and per-step hashes.
    fn sequence(inputs: &[Input]) -> (ActionLog, Vec<Digest>) {
        let mut room = Room::new(high_card_settings(STAKE), player());
        let mut log = ActionLog::new();
        let mut hashes = Vec::new();
        for input in inputs {
            let payload = postcard::to_allocvec(input).unwrap();
            log.append(payload.clone());
            hashes.push(step(&mut room, &mut log, &payload));
        }
        (log, hashes)
    }

    /// A peer verifies and replays the sequencer's entries into its own log and room.
    fn replay(entries: &[LogEntry]) -> (ActionLog, Vec<Digest>) {
        let mut room = Room::new(high_card_settings(STAKE), player());
        let mut log = ActionLog::new();
        let mut hashes = Vec::new();
        for entry in entries {
            log.push(entry.clone()).unwrap();
            hashes.push(step(&mut room, &mut log, &entry.payload));
        }
        (log, hashes)
    }

    #[test]
    fn replaying_the_same_log_gives_identical_hashes_and_checkpoints() {
        let (host_log, host_hashes) = sequence(&script());
        let (peer_log, peer_hashes) = replay(host_log.entries());
        assert_eq!(peer_hashes, host_hashes);
        assert_eq!(peer_log, host_log);
        assert_eq!(peer_log.head(), host_log.head());
        // Hand 1 over, hand 2 over, hand 3 aborted by the kick.
        let seqs: Vec<u64> = host_log.checkpoints().iter().map(|c| c.seq).collect();
        assert_eq!(seqs, [10, 15, 17]);
        for cp in host_log.checkpoints() {
            assert_eq!(cp.state_hash, host_hashes[cp.seq as usize]);
        }
        // A second independent run matches too.
        assert_eq!(sequence(&script()), (host_log, host_hashes));
    }

    #[test]
    fn a_room_restored_from_its_bytes_plays_on_identically() {
        let inputs = script();
        let (_, hashes) = sequence(&inputs);
        let plugin = HighCard::plugin();
        for at in 0..=inputs.len() {
            let mut room = Room::new(high_card_settings(STAKE), player());
            for input in &inputs[..at] {
                apply(&mut room, input).unwrap();
            }
            let bytes = room.canonical_bytes().unwrap();
            let mut restored = Room::from_canonical_bytes(&bytes, &[&plugin]).unwrap();
            assert_eq!(restored.state_hash(), room.state_hash());
            for (input, hash) in inputs[at..].iter().zip(&hashes[at..]) {
                apply(&mut restored, input).unwrap();
                assert_eq!(restored.state_hash().unwrap(), *hash, "restored after {at}");
            }
        }
    }

    #[test]
    fn restoring_refuses_bad_bytes_and_unknown_games() {
        let inputs = script();
        let mut room = Room::new(high_card_settings(STAKE), player());
        for input in &inputs[..4] {
            apply(&mut room, input).unwrap();
        }
        assert!(room.game().is_some());
        let bytes = room.canonical_bytes().unwrap();
        let plugin = HighCard::plugin();
        let mut trailing = bytes.clone();
        trailing.push(0);
        for bad in [&trailing[..], &bytes[..bytes.len() - 1], &[0xff; 8][..]] {
            assert!(matches!(
                Room::from_canonical_bytes(bad, &[&plugin]),
                Err(RoomError::Restore(_) | RoomError::Rules(_))
            ));
        }
        assert_eq!(
            Room::from_canonical_bytes(&bytes, &[]).unwrap_err(),
            RoomError::Restore("no plugin for the room's game")
        );
    }

    #[test]
    fn divergent_inputs_change_the_hash_and_the_checkpoint() {
        let (honest, honest_hashes) = sequence(&script());
        let mut inputs = script();
        // A different card reported for the same slot (e.g. a lying dealer): A♠ makes seat 1
        // win hand 1 instead of seat 2.
        inputs[6] = Input::DealerDone(
            [(SlotId(1), Card::from_index(51).unwrap())]
                .into_iter()
                .collect(),
        );
        let (forked, forked_hashes) = sequence(&inputs);
        assert_eq!(honest_hashes[..6], forked_hashes[..6]);
        assert!(honest_hashes[6..]
            .iter()
            .zip(&forked_hashes[6..])
            .all(|(a, b)| a != b));
        assert_ne!(honest.head(), forked.head());
        assert_ne!(honest.checkpoints()[0], forked.checkpoints()[0]);
        assert_eq!(
            verify_chain(honest.entries()).unwrap(),
            honest.head(),
            "the honest chain still verifies"
        );
    }

    #[test]
    fn every_part_of_the_room_feeds_the_hash() {
        let base = || high_card(3);
        let mut rooms = vec![
            base(),
            Room::new(high_card_settings(STAKE), player()),
            Room::new(
                high_card_settings(STAKE),
                DisplayName::new("Other").unwrap(),
            ),
        ];
        let mut lobby_settings = Room::new(high_card_settings(STAKE), player());
        lobby_settings
            .set_settings(
                Seat(0),
                RoomSettings {
                    rejoin_timeout_secs: 61,
                    ..high_card_settings(STAKE)
                },
                &high_card_meta(),
            )
            .unwrap();
        rooms.push(lobby_settings);
        let mut lobby_seat = Room::new(high_card_settings(STAKE), player());
        lobby_seat.join(player()).unwrap();
        rooms.push(lobby_seat);
        let changes: [fn(&mut Room); 7] = [
            |r| r.disconnect(Seat(1)).unwrap(),
            |r| {
                r.join(player()).unwrap();
            },
            |r| r.kick(Seat(2)).unwrap(),
            |r| {
                r.act(Seat(0), &HighCardAction::Fold.to_bytes().unwrap())
                    .unwrap()
            },
            |r| {
                r.act(Seat(0), &HighCardAction::Show.to_bytes().unwrap())
                    .unwrap()
            },
            |r| show(r, Seat(0)),
            |r| r.end_game(Seat(0)).unwrap(),
        ];
        for change in changes {
            let mut room = base();
            change(&mut room);
            rooms.push(room);
        }
        let hashes: BTreeSet<Digest> = rooms.iter().map(|r| r.state_hash().unwrap()).collect();
        assert_eq!(hashes.len(), rooms.len());
        assert_eq!(base().state_hash(), base().state_hash());
    }

    #[test]
    fn rejected_inputs_keep_the_hash() {
        let mut room = high_card(2);
        let hash = room.state_hash().unwrap();
        let bytes = room.canonical_bytes().unwrap();
        assert!(room
            .act(Seat(1), &HighCardAction::Show.to_bytes().unwrap())
            .is_err());
        assert!(room.dealer_done(&reveal(&[0])).is_err());
        assert!(room.next_hand().is_err());
        assert_eq!(room.state_hash().unwrap(), hash);
        assert_eq!(room.canonical_bytes().unwrap(), bytes);
    }

    #[test]
    fn state_hash_is_pinned() {
        // Pins the canonical encoding across platforms and releases; change only on purpose.
        // Last changed in M5 (dealer picks): the hand's pick count follows the names.
        assert_eq!(
            Room::new(high_card_settings(STAKE), player())
                .state_hash()
                .unwrap()
                .to_string(),
            "4d623577d10e1e958e62b2890c5c449a38bb9b7ddbc226870d951664141a5166"
        );
        assert_eq!(
            high_card(2).state_hash().unwrap().to_string(),
            "5baf57b053aa458150a59cb9a9c013569dea697b50b0ddbd1af8992cdeb92b33"
        );
    }

    #[test]
    fn error_display() {
        assert_eq!(
            invalid("act", "paused").to_string(),
            "cannot act while the room is paused"
        );
        assert_eq!(Phase::HandAborted.to_string(), "hand-aborted");
    }
}
