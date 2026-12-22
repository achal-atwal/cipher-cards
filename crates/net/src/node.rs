//! [`Node`]: one peer of one room, around its [`Session`](cipher_cards_session::Session): a
//! swarm task on the tokio runtime and a logic thread for the session.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;
use std::thread::JoinHandle as ThreadHandle;
use std::time::Duration;

use cipher_cards_core::{
    Digest, DisplayName, GamePlugin, Phase, RoomError, RoomSettings, Seat, SeatName, SeatSet,
};
use cipher_cards_protocol::{
    ProtocolError, RoomGenesis, RoomId, RoomInput, SignedCheckpoint, SigningKey,
};
use cipher_cards_session::{DealerMode, DealerSeed, DealerWait, EvidenceKind, RejoinWait, Session};
use libp2p::{Multiaddr, PeerId};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::Instrument as _;

use crate::driver::{Command, Driver, HostState, Input, Local, Parts, PeerState, Role};
use crate::transport::{build_swarm, run_swarm, shared_port};
use crate::workers::proof_executor;
use crate::{Browser, Clock, Invite, NetConfig, NetError, RoomCode, RoomFound, Route, SystemClock};

/// The first host found for `code` that describes the room the code names.
async fn find_code(config: &NetConfig, code: RoomCode) -> Result<RoomFound, NetError> {
    let mut browser = Browser::start(config.clone())?;
    browser.find_code(code)?;
    tracing::info!(
        lan = config.mdns,
        dht = config.internet.is_some(),
        "looking up a room code"
    );
    let found = tokio::time::timeout(config.code_lookup_timeout, browser.next_room()).await;
    browser.shutdown().await;
    match found {
        Ok(Some(room)) if code.matches(&room.info.room_id) => {
            tracing::info!(addrs = room.addrs.len(), "room code found");
            Ok(room)
        }
        _ => {
            tracing::warn!("room code not found");
            Err(NetError::RoomNotFound { code })
        }
    }
}

/// Everything a node needs besides its room: how it listens, its session key, the games it
/// can run and its clock.
pub struct NodeSetup {
    config: NetConfig,
    key: SigningKey,
    plugins: Vec<Box<dyn GamePlugin>>,
    clock: Arc<dyn Clock>,
    seed: Option<DealerSeed>,
}

impl NodeSetup {
    /// A setup with the [`SystemClock`]; the dealer seed is drawn from the OS when the
    /// node's session is created. `key` is the peer's per-session key: it signs the room's
    /// envelopes and is the node's libp2p identity.
    pub fn new(config: NetConfig, key: SigningKey, plugins: Vec<Box<dyn GamePlugin>>) -> Self {
        NodeSetup {
            config,
            key,
            plugins,
            clock: Arc::new(SystemClock::new()),
            seed: None,
        }
    }

    /// Uses `clock` for every deadline.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// A fixed dealer seed, for reproducible tests only: anyone who knows it learns this
    /// peer's cards.
    #[cfg(any(test, feature = "test-support"))]
    pub fn fixed_seed(mut self, seed: [u8; 32]) -> Self {
        self.seed = Some(DealerSeed::fixed(seed));
        self
    }
}

impl fmt::Debug for NodeSetup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeSetup")
            .field("config", &self.config)
            .field("key", &self.key.verifying_key())
            .field("plugins", &self.plugins.len())
            .finish_non_exhaustive()
    }
}

/// Something that happened at a node, for the app.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NodeEvent {
    /// The node listens on `addr`.
    Listening(Multiaddr),
    /// mDNS found a peer on the LAN (not dialed).
    Discovered {
        /// The peer.
        peer: PeerId,
        /// One of its addresses.
        addr: Multiaddr,
    },
    /// This peer's join was sequenced: it holds `seat` (a pending seat during a game).
    Joined {
        /// The seat.
        seat: Seat,
    },
    /// This peer's seat was freed while it was away (it dropped in the lobby, or as a
    /// pending seat); the node joins again, which ends in [`NodeEvent::Joined`].
    SeatLost,
    /// The log grew to `seq + 1` entries at this node.
    Applied {
        /// The new entry's position.
        seq: u64,
    },
    /// Every voter co-signed the checkpoint of the hand that ended at log entry `seq`
    /// (see [`Snapshot::checkpoint`]).
    Checkpoint {
        /// The hand's last log entry.
        seq: u64,
    },
    /// An input this node submitted was refused (by the host's session, or before it was
    /// sent).
    Rejected {
        /// The input's name ([`RoomInput::name`]).
        input: &'static str,
        /// Why.
        reason: String,
    },
    /// The host lost its connection to this peer, or this peer to the host.
    PeerLost(PeerId),
    /// The room has a new host, `peer`: this node follows it after a failover or after
    /// stepping down, or (`peer` is this node) its co-signed handover was sequenced.
    HostChanged {
        /// The new host.
        peer: PeerId,
    },
    /// The host sequenced an envelope this node's session rejects (an invalid move, or a
    /// dealer message that fails the checks): the host is faulty or cheating, and the node
    /// fails over to the next host candidate, which kicks the envelope's signer if it can.
    HostRejected {
        /// Why this node rejected the envelope.
        reason: String,
    },
    /// A co-signed timeout or kick the host proposed did not go through.
    MotionFailed {
        /// `"kick"` or `"timeout"`.
        motion: &'static str,
        /// Its target.
        seat: Seat,
        /// Why.
        reason: String,
    },
    /// This peer's seat was removed (kicked, timed out or departed), and why; the node
    /// stops.
    Removed(Removal),
    /// The node stopped on an error (also returned by [`Node::shutdown`]).
    Stopped(String),
}

/// A seat removed for the rest of the game ([`Snapshot::removals`]), read from the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    /// The removed seat (its name stays in [`Snapshot::names`]).
    pub seat: Seat,
    /// The room's hand number when it was removed.
    pub hand: u32,
    /// It was the room's host when it was removed.
    pub was_host: bool,
    /// Why.
    pub reason: RemovalReason,
}

/// Why a seat was removed ([`Removal`]). A cheating kick names only the kind of its
/// evidence, never its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemovalReason {
    /// It left mid-game.
    Left,
    /// It stayed away past the room's rejoin timeout, `after`.
    TimedOut {
        /// The rejoin timeout.
        after: Duration,
    },
    /// It held up the dealing past the room's stall timeout, `after`.
    Stalled {
        /// The stall timeout.
        after: Duration,
    },
    /// A dealer message it signed failed the dealers' checks.
    Cheated(EvidenceKind),
    /// A game action it signed broke the rules where it was played (as the host, an
    /// invalid move it sequenced; see [`Removal::was_host`]).
    IllegalMove,
}

/// A point-in-time view of a node, for the app (UI) and tests. Its `Debug` leaves out the
/// game view and legal actions, which show the seat's own cards.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Snapshot {
    /// This node runs the host (sequencer) role, or is taking it over.
    pub host: bool,
    /// The room's host seat, by this node's log.
    pub room_host: Option<Seat>,
    /// This node watches the room without a seat.
    pub spectator: bool,
    /// The room, once known.
    pub room_id: Option<RoomId>,
    /// This peer's seat, once its join is sequenced.
    pub seat: Option<Seat>,
    /// The peer follows the host live (`true` for the host once it serves the room, not
    /// while it is still taking over).
    pub live: bool,
    /// Entries in this node's log, trimmed ones included: the next entry's `seq`.
    pub log_len: u64,
    /// The first entry this node still holds: 0 until its log is trimmed to a co-signed
    /// checkpoint (M7), or if it joined from one.
    pub log_base: u64,
    /// Its log head.
    pub head: Digest,
    /// Its room state hash.
    pub state_hash: Option<Digest>,
    /// The room phase.
    pub phase: Option<Phase>,
    /// The room's settings (public, logged), for the lobby to show.
    pub settings: Option<RoomSettings>,
    /// The room's hand number.
    pub hand_number: u32,
    /// A dealer task is pending, so actions are refused.
    pub awaiting_dealer: bool,
    /// Seated seats.
    pub seats: SeatSet,
    /// Late joiners' seats, seated at the next hand.
    pub pending: SeatSet,
    /// The name each seated, pending or removed seat is shown under (FR-3).
    pub names: BTreeMap<Seat, SeatName>,
    /// Seats disconnected in the room.
    pub disconnected: SeatSet,
    /// Seats removed for the rest of the game.
    pub removed: SeatSet,
    /// Why each removed seat was removed, in log order (M7).
    pub removals: Vec<Removal>,
    /// Connected peers: subscribers at the host, the host at a peer.
    pub connected: usize,
    /// The seat's encoded game view (includes its own face-down cards).
    pub view: Option<Vec<u8>>,
    /// The game's encoded public view, for a node without a seat (a spectator, or a peer
    /// whose join is not sequenced yet): every seat's public state and no hand, computed
    /// from the public log this node replicates (`GameInstance::public_view`); `None` for
    /// a seated node or a game without one.
    pub public_view: Option<Vec<u8>>,
    /// The seat's encoded legal actions.
    pub legal_actions: Vec<Vec<u8>>,
    /// Who the dealing waits on, by this node's clock.
    pub dealer_wait: Option<DealerWait>,
    /// How long each disconnected seat has been gone, by this node's clock.
    pub rejoin_waits: Vec<RejoinWait>,
    /// The last hand-end checkpoint every voter co-signed, as this node checked it.
    pub checkpoint: Option<SignedCheckpoint>,
    /// How this node is connected to each seat's peer it has a connection to (M6): a peer
    /// usually to the host's seat only, the host to every connected seat.
    pub routes: BTreeMap<Seat, Route>,
}

impl Snapshot {
    /// The room's code ([`RoomCode`]), once the room is known.
    pub fn room_code(&self) -> Option<RoomCode> {
        self.room_id.as_ref().map(RoomCode::of)
    }
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("host", &self.host)
            .field("room_host", &self.room_host)
            .field("spectator", &self.spectator)
            .field("seat", &self.seat)
            .field("live", &self.live)
            .field("log_len", &self.log_len)
            .field("log_base", &self.log_base)
            .field("head", &self.head)
            .field("phase", &self.phase)
            .field("settings", &self.settings)
            .field("hand_number", &self.hand_number)
            .field("seats", &self.seats)
            .field("pending", &self.pending)
            .field("names", &self.names)
            .field("disconnected", &self.disconnected)
            .field("removed", &self.removed)
            .field("removals", &self.removals)
            .field("connected", &self.connected)
            .field(
                "checkpoint",
                &self.checkpoint.as_ref().map(|cp| cp.checkpoint.seq),
            )
            .field("routes", &self.routes)
            .finish_non_exhaustive()
    }
}

/// One peer of one room: the host (sequencer) if it created the room, else a peer (a
/// player, or a spectator) of the host it joined. The libp2p swarm runs on the tokio
/// runtime and the session on a thread of its own, so proving or checking a shuffle never
/// holds up heartbeats. Dropping the handle stops the node.
pub struct Node {
    peer_id: PeerId,
    inputs: std_mpsc::Sender<Input>,
    events: mpsc::UnboundedReceiver<NodeEvent>,
    logic: Option<ThreadHandle<Result<(), NetError>>>,
    swarm: Option<JoinHandle<()>>,
}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Node")
            .field("peer_id", &self.peer_id)
            .finish_non_exhaustive()
    }
}

/// A fresh per-session key from the OS secure random generator.
pub fn fresh_key() -> Result<SigningKey, NetError> {
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|e| NetError::Random(e.to_string()))?;
    let key = SigningKey::from_bytes(&secret);
    zeroize::Zeroize::zeroize(&mut secret);
    Ok(key)
}

impl Node {
    /// Creates a room with `settings` and hosts it: this node holds seat 0, shown as
    /// `name`, and sequences the room. The settings' game must be one of the setup's
    /// plugins, and their connection limit must hold a full table of it. Must run inside a
    /// tokio runtime.
    pub fn create(
        setup: NodeSetup,
        name: DisplayName,
        settings: RoomSettings,
    ) -> Result<Node, NetError> {
        let meta = setup
            .plugins
            .iter()
            .map(|p| p.meta())
            .find(|m| m.id() == &settings.game)
            .ok_or_else(|| ProtocolError::UnknownGame(settings.game.clone()))?;
        settings
            .connection_limit
            .check(&meta)
            .map_err(|e| ProtocolError::Room(RoomError::Players(e)))?;
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|e| NetError::Random(e.to_string()))?;
        let genesis = RoomGenesis::new(settings, setup.key.verifying_key(), name.clone(), nonce);
        let mut setup = setup;
        let seed = match setup.seed.take() {
            Some(seed) => seed,
            None => DealerSeed::from_os()?,
        };
        let mut session = Session::create(setup.key.clone(), genesis, DealerMode::Mental(seed))?;
        session.set_executor(proof_executor(setup.config.parallel_proofs));
        let role = Role::Host(HostState::default());
        Self::spawn(
            setup,
            Some(name),
            Some(Local::Session(Box::new(session))),
            role,
        )
    }

    /// Joins the room hosted at `host` as `name`: the addresses are dialed in order until
    /// one connects (for a manual `IP:port`, [`manual_addrs`](crate::manual_addrs): QUIC,
    /// then TCP). With `room`, a host answering for another room is refused. The node
    /// replays the log, then sequences its `Join`; a name another seat holds is shown
    /// numbered ([`SeatName`]). A host whose room is at its connection limit answers
    /// `Full`, and the node stops with [`NetError::RoomFull`]. Must run inside a tokio
    /// runtime.
    pub fn join(
        setup: NodeSetup,
        name: DisplayName,
        host: Vec<Multiaddr>,
        room: Option<RoomId>,
    ) -> Result<Node, NetError> {
        let role = Role::Peer(PeerState::new(host, room, false));
        Self::spawn(setup, Some(name), None, role)
    }

    /// Joins the room of an invite code as `name`: [`Node::join`] with the invite's
    /// addresses ([`Invite::addrs`]); a host whose room id does not start with the
    /// invite's prefix is refused ([`NetError::WrongRoom`]), and the full id is learned
    /// from the host's genesis.
    pub fn join_invite(
        setup: NodeSetup,
        name: DisplayName,
        invite: &Invite,
    ) -> Result<Node, NetError> {
        let peer = PeerState::new(invite.addrs(), None, false).expecting(invite.room_prefix());
        Self::spawn(setup, Some(name), None, Role::Peer(peer))
    }

    /// Watches the room of an invite code without a seat ([`Node::spectate`]), checked
    /// as for [`Node::join_invite`].
    pub fn spectate_invite(setup: NodeSetup, invite: &Invite) -> Result<Node, NetError> {
        let peer = PeerState::new(invite.addrs(), None, true).expecting(invite.room_prefix());
        Self::spawn(setup, None, None, Role::Peer(peer))
    }

    /// Joins the room `code` names as `name`: finds its host (mDNS on the LAN with
    /// [`NetConfig::mdns`], and the DHT with [`NetConfig::internet`]) within
    /// [`NetConfig::code_lookup_timeout`], then [`Node::join`]s it, refusing a host whose genesis is not
    /// the room the code names ([`NetError::WrongRoom`]). [`NetError::RoomNotFound`] if no
    /// host answered.
    pub async fn join_code(
        setup: NodeSetup,
        name: DisplayName,
        code: RoomCode,
    ) -> Result<Node, NetError> {
        let found = find_code(&setup.config, code).await?;
        Self::join(setup, name, found.addrs, Some(found.info.room_id))
    }

    /// Watches the room `code` names without a seat ([`Node::spectate`]), found as for
    /// [`Node::join_code`].
    pub async fn spectate_code(setup: NodeSetup, code: RoomCode) -> Result<Node, NetError> {
        let found = find_code(&setup.config, code).await?;
        Self::spectate(setup, found.addrs, Some(found.info.room_id))
    }

    /// Watches the room hosted at `host` without a seat: like [`Node::join`], but the node
    /// never joins, so it follows the public log only and takes no inputs. A spectator
    /// counts against the room's connection limit.
    pub fn spectate(
        setup: NodeSetup,
        host: Vec<Multiaddr>,
        room: Option<RoomId>,
    ) -> Result<Node, NetError> {
        Self::spawn(
            setup,
            None,
            None,
            Role::Peer(PeerState::new(host, room, true)),
        )
    }

    fn spawn(
        setup: NodeSetup,
        name: Option<DisplayName>,
        local: Option<Local>,
        role: Role,
    ) -> Result<Node, NetError> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| NetError::NoRuntime)?;
        let mut swarm = build_swarm(&setup.key, &setup.config)?;
        for addr in shared_port(&setup.config.listen)? {
            swarm
                .listen_on(addr)
                .map_err(|e| NetError::Transport(e.to_string()))?;
        }
        let me = *swarm.local_peer_id();
        let (inputs, input_rx) = std_mpsc::channel();
        let (action_tx, actions) = mpsc::unbounded_channel();
        let (event_tx, events) = mpsc::unbounded_channel();
        let parts = Parts {
            me,
            key: setup.key,
            plugins: setup.plugins,
            clock: setup.clock,
            seed: setup.seed,
            executor: proof_executor(setup.config.parallel_proofs),
            tick: setup.config.tick,
            internet: setup.config.internet.is_some(),
            name,
        };
        let driver = Driver::new(parts, event_tx, action_tx, local, role);
        // Every event of this node, on its logic thread and its swarm task, names its peer.
        let span = tracing::info_span!("node", peer = %me);
        let logic_span = span.clone();
        let logic = std::thread::Builder::new()
            .name("cipher-cards-node".into())
            .spawn(move || logic_span.in_scope(|| driver.run(input_rx)))
            .map_err(|e| NetError::Transport(e.to_string()))?;
        let internet = setup.config.internet.clone();
        let swarm =
            runtime.spawn(run_swarm(swarm, internet, inputs.clone(), actions).instrument(span));
        Ok(Node {
            peer_id: me,
            inputs,
            events,
            logic: Some(logic),
            swarm: Some(swarm),
        })
    }

    /// The node's libp2p peer id (of its session key).
    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    fn send(&self, command: Command) -> Result<(), NetError> {
        self.inputs
            .send(Input::Command(command))
            .map_err(|_| NetError::Stopped)
    }

    /// Signs and submits `input` as this peer's seat (the host applies its own inputs at
    /// once). A refusal arrives as [`NodeEvent::Rejected`].
    pub fn submit(&self, input: RoomInput) -> Result<(), NetError> {
        self.send(Command::Submit(Box::new(input)))
    }

    /// Submits an encoded game action.
    pub fn act(&self, action: Vec<u8>) -> Result<(), NetError> {
        self.submit(RoomInput::Act(action))
    }

    /// The node's current state.
    pub async fn snapshot(&self) -> Result<Snapshot, NetError> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Snapshot(tx))?;
        rx.await.map_err(|_| NetError::Stopped)
    }

    /// The addresses the node listens on so far.
    pub async fn listen_addrs(&self) -> Result<Vec<Multiaddr>, NetError> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Listening(tx))?;
        rx.await.map_err(|_| NetError::Stopped)
    }

    /// An invite code to this node's room, for the lobby to show (FR-2): the room id's
    /// prefix and one of the host's addresses ([`Invite::for_host`]): of this node's
    /// listen addresses if it hosts, its default-route address first
    /// ([`default_route_ip`](crate::default_route_ip)); else of the host's from the
    /// address book (or the addresses it dialed), the one it dialed first. Fails with
    /// [`NetError::Invite`] until the room is known (a joiner before its log fetch) or if
    /// the host has no IP address (a memory-transport node).
    pub async fn invite(&self) -> Result<Invite, NetError> {
        let (room, addrs, preferred) = self.invite_parts().await?;
        Ok(Invite::for_host(room, &addrs, preferred)?)
    }

    /// [`invite`](Self::invite) plus a second host address on another IP, if the host has
    /// one ([`Invite::for_host_with_second`]): for a host on more than one network.
    pub async fn invite_with_second(&self) -> Result<Invite, NetError> {
        let (room, addrs, preferred) = self.invite_parts().await?;
        Ok(Invite::for_host_with_second(room, &addrs, preferred)?)
    }

    async fn invite_parts(&self) -> Result<(RoomId, Vec<Multiaddr>, Option<IpAddr>), NetError> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Invite(tx))?;
        let (room, addrs, preferred) = rx.await.map_err(|_| NetError::Stopped)?;
        let room = room.ok_or(crate::InviteError::NoRoom)?;
        Ok((room, addrs, preferred))
    }

    /// Goes offline (`true`: closes every connection, refuses new ones and stops
    /// redialing, as a network failure would) or back online (`false`: a peer redials its
    /// host, resyncs and reconnects; a host whose peers have moved on finds their new host
    /// and steps down).
    pub fn set_offline(&self, offline: bool) -> Result<(), NetError> {
        self.send(Command::Offline(offline))
    }

    /// Holds back (`true`) or releases this peer's dealer messages, to test stalls.
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold_dealer(&self, held: bool) -> Result<(), NetError> {
        self.send(Command::Hold(held))
    }

    /// As a live host in internet play, announces `code` on the DHT in place of its own
    /// room's code, as a squatter would, to test that joiners skip it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn squat_code(&self, code: RoomCode) -> Result<(), NetError> {
        self.send(Command::Squat(code))
    }

    /// Signs `input` without checking it first and sends it on, as a cheater would: a host
    /// sequences it without applying it, a peer submits it to its host.
    #[cfg(any(test, feature = "test-support"))]
    pub fn cheat(&self, input: RoomInput) -> Result<(), NetError> {
        self.send(Command::Cheat(Box::new(input)))
    }

    /// The next event, or `None` once the node has stopped and every event was read.
    pub async fn next_event(&mut self) -> Option<NodeEvent> {
        self.events.recv().await
    }

    /// Stops the node and returns how its logic thread ended.
    pub async fn shutdown(mut self) -> Result<(), NetError> {
        let _ = self.inputs.send(Input::Shutdown);
        let result = match self.logic.take() {
            Some(logic) => match tokio::task::spawn_blocking(move || logic.join()).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(NetError::Transport("the node's thread panicked".into())),
                Err(e) => Err(NetError::Transport(e.to_string())),
            },
            None => Ok(()),
        };
        if let Some(swarm) = self.swarm.take() {
            // The swarm task ends once the logic thread has dropped its action sender.
            let _ = swarm.await;
        }
        result
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.inputs.send(Input::Shutdown);
    }
}
