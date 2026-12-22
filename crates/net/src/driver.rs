//! The node's logic thread: the room session, the host's sequencing, joins and rejoins,
//! motions, checkpoints, the connection policy and host failover. It runs apart from the
//! swarm task, so proving or verifying a shuffle never stalls heartbeats or other
//! connections.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::IpAddr;
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cipher_cards_core::{Digest, DisplayName, GamePlugin, LogEntry, Phase, Seat, SeatSet};
use cipher_cards_protocol::{
    Electorate, KickReason, Quorum, RemovalCause, Replica, RoomId, RoomInput, RoomSnapshot,
    Signature, SignedCheckpoint, SignedEnvelope, SigningKey, MAX_SNAPSHOT_BYTES,
};
use cipher_cards_session::{
    DealerMode, DealerSeed, DealerWait, EvidenceKind, Executor, Session, SessionError,
};
use libp2p::core::multiaddr::Protocol;
use libp2p::swarm::dial_opts::DialOpts;
use libp2p::swarm::ConnectionId;
use libp2p::{Multiaddr, PeerId};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, trace, warn};

use crate::node::{NodeEvent, Removal, RemovalReason, Snapshot};
use crate::transport::{default_route_ip, is_relayed, peer_id, SwarmAction, SwarmInput};
use crate::wire::{
    log_chunk, Motion, PeerAddrs, Request, Response, RoomInfo, MAX_ADDR_BYTES, MAX_PEER_ADDRS,
    SNAPSHOT_CHUNK,
};
use crate::{Clock, NetError, RoomCode, RoomPrefix, Route};

/// Snapshot bytes served per chunk: small in tests, so a room's snapshot takes several.
const SERVED_CHUNK: usize = if cfg!(test) { 128 } else { SNAPSHOT_CHUNK };
/// Ticks a failed motion waits before the host proposes again.
const MOTION_COOLDOWN: u32 = 8;
/// Ticks a peer over the connection limit has to read the host's `Full` answer.
const FULL_GRACE: u32 = 8;
/// Ticks a removed peer has, once per ban, to fetch the log and see its removal before it
/// is blocked.
const BAN_GRACE: u32 = 120;
/// Hand ends whose electorate a node remembers, to check co-signed checkpoints.
const HAND_ENDS: usize = 4;
/// Ticks a peer goes without its host before it tries the next host candidate, and a host
/// goes without subscribers before it looks for a host that replaced it.
const FAILOVER_GRACE: u32 = 8;
/// Ticks a node taking over waits for the other voters' `Hello` before it catches up.
const TAKEOVER_WAIT: u32 = 8;
/// Ticks between a peer's `Hello`s to a node that does not serve the room yet, and between
/// a lonely host's probes; a new host asks for missing handover endorsements every
/// `2 * RETRY` ticks.
const RETRY: u32 = 2;

/// A request from the app's [`Node`](crate::Node) handle.
pub(crate) enum Command {
    Submit(Box<RoomInput>),
    Snapshot(oneshot::Sender<Snapshot>),
    Listening(oneshot::Sender<Vec<Multiaddr>>),
    Invite(oneshot::Sender<(Option<RoomId>, Vec<Multiaddr>, Option<IpAddr>)>),
    Offline(bool),
    #[cfg(any(test, feature = "test-support"))]
    Hold(bool),
    #[cfg(any(test, feature = "test-support"))]
    Squat(RoomCode),
    #[cfg(any(test, feature = "test-support"))]
    Cheat(Box<RoomInput>),
}

/// Everything the logic thread reacts to.
pub(crate) enum Input {
    Command(Command),
    Swarm(SwarmInput),
    Shutdown,
}

/// The node's copy of the room: a plain replica while it waits for its join (or watches
/// as a spectator), then its session.
pub(crate) enum Local {
    Follower(Box<Replica>),
    Session(Box<Session>),
}

impl Local {
    fn replica(&self) -> &Replica {
        match self {
            Local::Follower(r) => r,
            Local::Session(s) => s.replica(),
        }
    }

    /// Takes the co-signed `checkpoint` of one of its own and trims the log to the
    /// confirmed checkpoint before it, keeping one hand. A copy that did not record the
    /// checkpoint (it resynced since) or cannot trim keeps its log.
    fn confirm_and_trim(&mut self, checkpoint: &SignedCheckpoint, plugins: &[&dyn GamePlugin]) {
        let seq = checkpoint.checkpoint.seq;
        let trimmed = match self {
            Local::Follower(r) => match r.confirm_checkpoint(checkpoint, Quorum::All) {
                Ok(()) => r.trim(plugins).map_err(|e| e.to_string()),
                Err(e) => {
                    debug!(seq, error = %e, "checkpoint not confirmed");
                    return;
                }
            },
            Local::Session(s) => match s.confirm_checkpoint(checkpoint, Quorum::All) {
                Ok(()) => s.trim(plugins).map_err(|e| e.to_string()),
                Err(e) => {
                    debug!(seq, error = %e, "checkpoint not confirmed");
                    return;
                }
            },
        };
        match trimmed {
            Ok(Some(after)) => info!(seq, after, "log trimmed"),
            Ok(None) => debug!(seq, "checkpoint confirmed; too few to trim"),
            Err(e) => warn!(seq, error = %e, "log not trimmed"),
        }
    }
}

/// A peer's connection to the host.
enum Link {
    /// Dialing the host's addresses; `next` is the next to try.
    Dialing { next: usize },
    /// Connected; waiting for the host's answer to `Hello`.
    Hello,
    /// Fetching the log, chunk by chunk: first the snapshot a trimmed log starts after,
    /// if the host trimmed, then the entries.
    Fetching(Box<Fetch>),
    /// Following the host.
    Live,
    /// Connected, but the node does not serve the room yet: it is taking over (`busy`) or
    /// answered `Unwanted`. `Hello` is sent again every [`RETRY`] ticks.
    Waiting { busy: bool, ticks: u32 },
    /// Not connected; redials on the next tick unless `manual`.
    Offline { manual: bool },
}

/// A log being fetched from the host ([`Link::Fetching`]).
#[derive(Default)]
struct Fetch {
    /// The snapshot the entries continue after, once fetched whole.
    snapshot: Option<RoomSnapshot>,
    /// The snapshot being fetched: its checkpoint entry and the bytes so far.
    partial: Option<(u64, Vec<u8>)>,
    entries: Vec<LogEntry>,
}

impl Fetch {
    /// The next entry wanted.
    fn next(&self) -> u64 {
        let base = self.snapshot.as_ref().map_or(0, |s| s.seq() + 1);
        base + u64::try_from(self.entries.len()).unwrap_or(u64::MAX)
    }
}

pub(crate) struct PeerState {
    addrs: Vec<Multiaddr>,
    room: Option<RoomId>,
    /// From an invite: the room id must start with this.
    prefix: Option<RoomPrefix>,
    spectator: bool,
    /// The node this peer follows (or dials): the host, or the candidate taking over.
    host: Option<PeerId>,
    link: Link,
    /// Ticks without a host that serves the room.
    lost: u32,
    /// Never followed a host: a wrong host stops the node instead of failing over.
    fresh: bool,
    /// The host last followed (this node, for a host that stepped down).
    followed: Option<PeerId>,
    /// Hosts abandoned for stalling the dealing: never tried again.
    stalled: BTreeSet<PeerId>,
    /// The host is taking over: submissions wait for the next tick.
    busy: bool,
    dial: Option<ConnectionId>,
    /// The outstanding `Hello` or `FetchLog`.
    sync: Option<u64>,
    /// The outstanding `Submit` of the outbox's front input.
    in_flight: Option<u64>,
    /// The next submission waits until the local log has this many entries.
    ready_at: u64,
    /// Sequenced envelopes not yet applied, by `seq`.
    buffer: BTreeMap<u64, Vec<u8>>,
    /// A co-signed checkpoint from the host, checked once the log reaches it.
    checkpoint: Option<SignedCheckpoint>,
}

impl PeerState {
    pub(crate) fn new(addrs: Vec<Multiaddr>, room: Option<RoomId>, spectator: bool) -> Self {
        PeerState {
            addrs,
            room,
            prefix: None,
            spectator,
            host: None,
            link: Link::Offline { manual: false },
            lost: 0,
            fresh: true,
            followed: None,
            stalled: BTreeSet::new(),
            busy: false,
            dial: None,
            sync: None,
            in_flight: None,
            ready_at: 0,
            buffer: BTreeMap::new(),
            checkpoint: None,
        }
    }

    /// The same, refusing a host whose room id does not start with `prefix`.
    pub(crate) fn expecting(mut self, prefix: RoomPrefix) -> Self {
        self.prefix = Some(prefix);
        self
    }
}

#[derive(Default)]
pub(crate) struct HostState {
    /// Peers that sent `Hello` and get every sequenced envelope.
    subscribers: BTreeSet<PeerId>,
    ballot: Option<Ballot>,
    /// Seats whose dealer message the host's session rejected: kick candidates.
    suspects: BTreeSet<Seat>,
    /// Ticks to wait after a failed motion before proposing again.
    cooldown: u32,
    /// The last hand-end checkpoint, collecting the voters' signatures.
    collecting: Option<SignedCheckpoint>,
    /// Set while this node takes over from a lost or stalled host.
    takeover: Option<Takeover>,
    /// Ticks without subscribers while other peers are known.
    lonely: u32,
    /// Outstanding `Describe`s of a lonely host looking for its replacement.
    probes: BTreeSet<u64>,
}

/// A motion the host proposed, collecting the voters' endorsements by request token.
struct Ballot {
    motion: Motion,
    waiting: BTreeMap<u64, Seat>,
}

/// A node taking over as host. It gathers the other voters' `Hello`s (answering `Busy`),
/// catches up from the longest valid log among them, kicks a stalled or cheating seat or
/// disconnects the lost hosts until the room names it host, then collects the co-signed
/// handover.
pub(crate) struct Takeover {
    /// A seat to kick first: a host that stalled the dealing, or the signer of an envelope
    /// the old host sequenced that this node's session rejected (its evidence).
    kick: Option<Seat>,
    /// Seats presumed gone: the hosts and candidates before this node.
    gone: SeatSet,
    /// Ticks in the current stage.
    ticks: u32,
    stage: Stage,
    /// Peers that said `Hello`, with their log lengths.
    lens: BTreeMap<PeerId, u64>,
    /// Peers already caught up from (or whose log failed to apply).
    tried: BTreeSet<PeerId>,
}

enum Stage {
    Gather,
    Fetch {
        peer: PeerId,
        token: u64,
    },
    /// The kick of the stalled or cheating seat is on the ballot.
    Kick,
    /// The room names this node host; collecting endorsements of the handover by token.
    Handover {
        motion: Motion,
        waiting: BTreeMap<u64, Seat>,
    },
}

pub(crate) enum Role {
    Host(HostState),
    Peer(PeerState),
}

impl Motion {
    fn name(&self) -> &'static str {
        match self {
            Motion::Kick(_) => "kick",
            Motion::Timeout(_) => "timeout",
            Motion::Handover(_) => "handover",
        }
    }

    fn target(&self) -> Seat {
        match self {
            Motion::Kick(m) => m.body.seat,
            Motion::Timeout(m) => m.body.seat,
            Motion::Handover(m) => m.body.new_host,
        }
    }

    fn add(&mut self, replica: &Replica, seat: Seat, sig: Signature) {
        let (room_id, keys, electorate) = (replica.room_id(), replica.keys(), replica.electorate());
        // A signature that does not verify is dropped; the quorum check decides.
        let _ = match self {
            Motion::Kick(m) => m.add_signature(&room_id, seat, sig, keys, &electorate),
            Motion::Timeout(m) => m.add_signature(&room_id, seat, sig, keys, &electorate),
            Motion::Handover(m) => m.add_signature(&room_id, seat, sig, keys, &electorate),
        };
    }

    fn has_quorum(&self, replica: &Replica) -> bool {
        let (room_id, keys, electorate) = (replica.room_id(), replica.keys(), replica.electorate());
        match self {
            Motion::Kick(m) => m.check_quorum(&room_id, keys, &electorate).is_ok(),
            Motion::Timeout(m) => m.check_quorum(&room_id, keys, &electorate).is_ok(),
            Motion::Handover(m) => m.check_quorum(&room_id, keys, &electorate).is_ok(),
        }
    }

    fn signed_by(&self, seat: Seat) -> bool {
        match self {
            Motion::Kick(m) => m.sigs.contains_key(&seat),
            Motion::Timeout(m) => m.sigs.contains_key(&seat),
            Motion::Handover(m) => m.sigs.contains_key(&seat),
        }
    }

    fn into_input(self) -> RoomInput {
        match self {
            Motion::Kick(m) => RoomInput::Kick(m),
            Motion::Timeout(m) => RoomInput::Timeout(m),
            Motion::Handover(m) => RoomInput::HostHandover(m),
        }
    }
}

/// Decodes a peer's advertised addresses, keeping at most [`MAX_PEER_ADDRS`] that are not
/// over [`MAX_ADDR_BYTES`].
fn decode_addrs(addrs: Vec<Vec<u8>>) -> Vec<Multiaddr> {
    addrs
        .into_iter()
        .filter(|a| a.len() <= MAX_ADDR_BYTES)
        .filter_map(|a| Multiaddr::try_from(a).ok())
        .take(MAX_PEER_ADDRS)
        .collect()
}

/// Relayed addresses kept ahead of direct ones in an advertisement, so a node behind NAT
/// stays reachable however many interfaces it listens on.
const MAX_RELAYED_ADDRS: usize = 2;

/// This node's addresses to advertise, at most [`MAX_PEER_ADDRS`] that are not over
/// [`MAX_ADDR_BYTES`]: up to [`MAX_RELAYED_ADDRS`] relayed ones first, then direct ones.
fn encode_addrs(addrs: &[Multiaddr]) -> Vec<Vec<u8>> {
    let (relayed, direct): (Vec<&Multiaddr>, Vec<&Multiaddr>) =
        addrs.iter().partition(|a| is_relayed(a));
    let fits = |a: &&Multiaddr| a.len() <= MAX_ADDR_BYTES;
    relayed
        .into_iter()
        .filter(fits)
        .take(MAX_RELAYED_ADDRS)
        .chain(direct.into_iter().filter(fits))
        .take(MAX_PEER_ADDRS)
        .map(Multiaddr::to_vec)
        .collect()
}

fn refs(plugins: &[Box<dyn GamePlugin>]) -> Vec<&dyn GamePlugin> {
    plugins.iter().map(|p| p.as_ref()).collect()
}

fn count(n: usize) -> u8 {
    u8::try_from(n).unwrap_or(u8::MAX)
}

/// `(hand number, hand finished)`: a hand ends when the room finishes it (abort, game
/// over) or goes straight on to the next hand.
fn hand_marker(replica: &Replica) -> (u32, bool) {
    let room = replica.room();
    let finished = matches!(room.phase(), Phase::HandAborted | Phase::Ended { .. });
    (room.hand_number(), finished)
}

/// The chunk of `replica`'s log from `from` on that fits in one frame.
fn log_response(replica: &Replica, from: u64) -> Response {
    Response::Log {
        entries: log_chunk(replica.log().entries_from(from)),
        len: replica.log().len(),
    }
}

/// What the logic thread needs from the node's setup.
pub(crate) struct Parts {
    pub(crate) me: PeerId,
    pub(crate) key: SigningKey,
    pub(crate) plugins: Vec<Box<dyn GamePlugin>>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) seed: Option<DealerSeed>,
    /// Runs the shuffle proofs of the session this node builds once it holds a seat.
    pub(crate) executor: Arc<dyn Executor>,
    pub(crate) tick: Duration,
    /// Internet play: a live host announces its room code on the DHT.
    pub(crate) internet: bool,
    /// The name this node joins under; `None` for a spectator, which never joins.
    pub(crate) name: Option<DisplayName>,
}

pub(crate) struct Driver {
    me: PeerId,
    key: SigningKey,
    plugins: Arc<Vec<Box<dyn GamePlugin>>>,
    clock: Arc<dyn Clock>,
    seed: Option<DealerSeed>,
    executor: Arc<dyn Executor>,
    tick: Duration,
    name: Option<DisplayName>,
    events: mpsc::UnboundedSender<NodeEvent>,
    actions: mpsc::UnboundedSender<SwarmAction>,
    local: Option<Local>,
    /// This node's own inputs, oldest first: the host sequences them at once; a peer
    /// submits the front one and waits for the answer.
    outbox: VecDeque<RoomInput>,
    role: Role,
    /// Open connections per peer.
    connections: BTreeMap<PeerId, u32>,
    /// Each open connection's peer and route.
    links: BTreeMap<ConnectionId, (PeerId, Route)>,
    /// Hole-punched connections reported before they were established.
    punched: BTreeSet<ConnectionId>,
    /// Peers of removed seats.
    banned: BTreeSet<PeerId>,
    /// Peers to disconnect after a grace of this many ticks (over the limit, or removed).
    doomed: BTreeMap<PeerId, u32>,
    listening: Vec<Multiaddr>,
    /// The room's peers' listen addresses, from their `Hello`s (host) or the host's
    /// `Peers` (peer); kept across role changes.
    book: BTreeMap<PeerId, Vec<Multiaddr>>,
    /// Set offline by the app: every connection is refused.
    offline: bool,
    held: bool,
    done: bool,
    next_token: u64,
    /// The last checkpoint co-signed by every voter.
    checkpoint: Option<SignedCheckpoint>,
    /// The encoded snapshot the local log starts after, by its checkpoint entry, for the
    /// peers that fetch it in chunks.
    snapshot_bytes: Option<(u64, Vec<u8>)>,
    /// The electorate at each recent hand end, by the hand's last log entry.
    hand_ends: BTreeMap<u64, Electorate>,
    internet: bool,
    /// The room code this node announces on the DHT (a live host in internet play).
    announced: Option<RoomCode>,
    /// A code announced in place of the room's own, as a squatter would (tests only).
    squat: Option<RoomCode>,
    /// The outbox's front is signed without the session's dry run, as a cheater would
    /// (tests only).
    cheat: bool,
}

impl Driver {
    pub(crate) fn new(
        parts: Parts,
        events: mpsc::UnboundedSender<NodeEvent>,
        actions: mpsc::UnboundedSender<SwarmAction>,
        local: Option<Local>,
        role: Role,
    ) -> Self {
        Driver {
            me: parts.me,
            key: parts.key,
            plugins: Arc::new(parts.plugins),
            clock: parts.clock,
            seed: parts.seed,
            executor: parts.executor,
            tick: parts.tick,
            name: parts.name,
            events,
            actions,
            local,
            outbox: VecDeque::new(),
            role,
            connections: BTreeMap::new(),
            links: BTreeMap::new(),
            punched: BTreeSet::new(),
            banned: BTreeSet::new(),
            doomed: BTreeMap::new(),
            listening: Vec::new(),
            book: BTreeMap::new(),
            offline: false,
            held: false,
            done: false,
            next_token: 0,
            checkpoint: None,
            snapshot_bytes: None,
            hand_ends: BTreeMap::new(),
            internet: parts.internet,
            announced: None,
            squat: None,
            cheat: false,
        }
    }

    /// Runs until shut down, removed, or stopped by an error (also reported as
    /// [`NodeEvent::Stopped`]).
    pub(crate) fn run(mut self, inputs: std_mpsc::Receiver<Input>) -> Result<(), NetError> {
        match &self.role {
            Role::Host(_) => info!("hosting a new room"),
            Role::Peer(p) => info!(spectator = p.spectator, "joining a room"),
        }
        if matches!(self.role, Role::Peer(_)) {
            self.dial_host();
        }
        if let Err(e) = self.settle() {
            return Err(self.stop(e));
        }
        let mut next_tick = Instant::now() + self.tick;
        while !self.done {
            let wait = next_tick.saturating_duration_since(Instant::now());
            let step = match inputs.recv_timeout(wait) {
                Ok(Input::Shutdown) | Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                    info!("node shut down");
                    return Ok(());
                }
                Ok(Input::Command(command)) => self.on_command(command),
                Ok(Input::Swarm(input)) => self.on_swarm(input),
                Err(std_mpsc::RecvTimeoutError::Timeout) => Ok(()),
            };
            let step = step.and_then(|()| {
                if Instant::now() >= next_tick {
                    next_tick = Instant::now() + self.tick;
                    self.on_tick()
                } else {
                    Ok(())
                }
            });
            if let Err(e) = step {
                return Err(self.stop(e));
            }
        }
        Ok(())
    }

    fn stop(&self, error: NetError) -> NetError {
        self.emit(NodeEvent::Stopped(error.to_string()));
        error
    }

    fn emit(&self, event: NodeEvent) {
        log_event(&event);
        // The app may have dropped its handle; the node keeps going until told to stop.
        let _ = self.events.send(event);
    }

    fn act(&self, action: SwarmAction) {
        // The swarm task only ends after this thread does.
        let _ = self.actions.send(action);
    }

    fn send(&mut self, peer: PeerId, request: Request) -> u64 {
        self.send_to(peer, request, Vec::new())
    }

    /// Sends `request`, dialing `addrs` if the peer is not connected.
    fn send_to(&mut self, peer: PeerId, request: Request, addrs: Vec<Multiaddr>) -> u64 {
        let token = self.next_token;
        self.next_token += 1;
        self.act(SwarmAction::Send {
            peer,
            token,
            request,
            addrs,
        });
        token
    }

    fn replica(&self) -> Option<&Replica> {
        self.local.as_ref().map(Local::replica)
    }

    fn session_mut(&mut self) -> Option<&mut Session> {
        match &mut self.local {
            Some(Local::Session(s)) => Some(s),
            _ => None,
        }
    }

    fn host_state(&mut self) -> Option<&mut HostState> {
        match &mut self.role {
            Role::Host(h) => Some(h),
            Role::Peer(_) => None,
        }
    }

    fn peer_state(&mut self) -> Option<&mut PeerState> {
        match &mut self.role {
            Role::Peer(p) => Some(p),
            Role::Host(_) => None,
        }
    }

    fn is_host(&self) -> bool {
        matches!(self.role, Role::Host(_))
    }

    fn is_live(&self) -> bool {
        match &self.role {
            Role::Host(h) => h.takeover.is_none(),
            Role::Peer(p) => matches!(p.link, Link::Live),
        }
    }

    fn takeover_mut(&mut self) -> Option<&mut Takeover> {
        self.host_state().and_then(|h| h.takeover.as_mut())
    }

    fn in_takeover(&self) -> bool {
        matches!(&self.role, Role::Host(h) if h.takeover.is_some())
    }

    fn my_seat(&self) -> Option<Seat> {
        match &self.local {
            Some(Local::Session(s)) => Some(s.seat()),
            _ => None,
        }
    }

    /// The seat whose key is `peer`'s.
    fn seat_of_peer(&self, peer: PeerId) -> Option<Seat> {
        self.replica()?
            .keys()
            .iter()
            .find(|(_, key)| peer_id(key).is_ok_and(|id| id == peer))
            .map(|(seat, _)| seat)
    }

    fn peer_of_seat(&self, seat: Seat) -> Option<PeerId> {
        self.replica()?
            .keys()
            .get(seat)
            .and_then(|key| peer_id(key).ok())
    }

    /// The peer of the room's host seat, by this node's log.
    fn host_peer(&self) -> Option<PeerId> {
        self.peer_of_seat(self.replica()?.room().host()?)
    }

    /// Records `peer`'s advertised addresses; `true` if the book changed.
    fn learn(&mut self, peer: PeerId, addrs: Vec<Vec<u8>>) -> bool {
        let addrs = decode_addrs(addrs);
        if peer == self.me || self.book.get(&peer) == Some(&addrs) {
            return false;
        }
        self.book.insert(peer, addrs);
        true
    }

    /// The address book as a host sends it: its own addresses and every known peer's.
    fn book_request(&self) -> Request {
        let own = PeerAddrs {
            peer: self.me.to_bytes(),
            addrs: encode_addrs(&self.listening),
        };
        let others = self.book.iter().map(|(peer, addrs)| PeerAddrs {
            peer: peer.to_bytes(),
            addrs: encode_addrs(addrs),
        });
        Request::Peers(std::iter::once(own).chain(others).collect())
    }

    fn on_command(&mut self, command: Command) -> Result<(), NetError> {
        match command {
            Command::Submit(input) => {
                if matches!(&self.role, Role::Peer(p) if p.spectator) {
                    self.emit(NodeEvent::Rejected {
                        input: input.name(),
                        reason: "a spectator holds no seat".into(),
                    });
                    return Ok(());
                }
                self.outbox.push_back(*input);
            }
            Command::Snapshot(reply) => {
                let _ = reply.send(self.snapshot());
                return Ok(());
            }
            Command::Listening(reply) => {
                let _ = reply.send(self.listening.clone());
                return Ok(());
            }
            Command::Invite(reply) => {
                let room = self.replica().map(Replica::room_id);
                let (addrs, preferred) = self.host_addrs();
                let _ = reply.send((room, addrs, preferred));
                return Ok(());
            }
            Command::Offline(offline) => self.set_offline(offline),
            #[cfg(any(test, feature = "test-support"))]
            Command::Hold(held) => self.held = held,
            #[cfg(any(test, feature = "test-support"))]
            Command::Squat(code) => self.squat = Some(code),
            #[cfg(any(test, feature = "test-support"))]
            Command::Cheat(input) => self.cheat(*input)?,
        }
        self.settle()
    }

    /// Signs `input` without the session's dry run and sends it on as an honest node never
    /// would: a host sequences it to its subscribers without applying it, a peer submits it
    /// next.
    #[cfg(any(test, feature = "test-support"))]
    fn cheat(&mut self, input: RoomInput) -> Result<(), NetError> {
        if !self.is_host() {
            self.outbox.push_front(input);
            self.cheat = true;
            return Ok(());
        }
        let Some(Local::Session(s)) = &self.local else {
            return Ok(());
        };
        let bytes = s.sign_unchecked(&input)?.to_bytes()?;
        self.broadcast(Request::Sequenced(bytes));
        Ok(())
    }

    fn set_offline(&mut self, offline: bool) {
        info!(offline, "network switched by the app");
        self.offline = offline;
        if let Some(p) = self.peer_state() {
            if offline {
                p.link = Link::Offline { manual: true };
                p.in_flight = None;
                p.sync = None;
            } else if matches!(p.link, Link::Offline { .. }) {
                p.link = Link::Offline { manual: false };
            }
        }
        if offline {
            for &peer in self.connections.keys() {
                self.act(SwarmAction::Disconnect(peer));
            }
        } else {
            self.dial_host();
        }
    }

    fn snapshot(&mut self) -> Snapshot {
        let now = self.clock.now();
        let live = self.is_live();
        let (host, spectator, connected) = match &self.role {
            Role::Host(h) => (true, false, h.subscribers.len()),
            Role::Peer(p) => (
                false,
                p.spectator,
                usize::from(p.host.is_some_and(|h| self.connections.contains_key(&h))),
            ),
        };
        let (seat, view, legal_actions, dealer_wait, rejoin_waits) = match self.session_mut() {
            Some(s) => (
                Some(s.seat()),
                s.view().ok(),
                s.legal_actions().unwrap_or_default(),
                s.dealer_wait(now),
                s.rejoin_waits(now),
            ),
            None => (None, None, Vec::new(), None, Vec::new()),
        };
        let replica = self.replica();
        let room = replica.map(Replica::room);
        let public_view = match seat {
            Some(_) => None,
            None => room
                .and_then(|r| r.game())
                .and_then(|game| game.public_view().ok().flatten()),
        };
        Snapshot {
            host,
            room_host: room.and_then(|r| r.host()),
            spectator,
            room_id: replica.map(Replica::room_id),
            seat,
            live,
            log_len: replica.map_or(0, |r| r.log().len()),
            log_base: replica.map_or(0, |r| r.log().base()),
            head: replica.map_or(Digest::ZERO, |r| r.log().head()),
            state_hash: room.and_then(|r| r.state_hash().ok()),
            phase: room.map(|r| r.phase().clone()),
            settings: room.map(|r| r.settings().clone()),
            hand_number: room.map_or(0, |r| r.hand_number()),
            awaiting_dealer: room.is_some_and(|r| r.dealer_task().is_some()),
            seats: room.map(|r| r.seats().clone()).unwrap_or_default(),
            pending: room.map(|r| r.pending().clone()).unwrap_or_default(),
            names: room.map(|r| r.names().clone()).unwrap_or_default(),
            disconnected: room.map(|r| r.disconnected().clone()).unwrap_or_default(),
            removed: room.map(|r| r.removed().clone()).unwrap_or_default(),
            removals: replica.map(removals).unwrap_or_default(),
            connected,
            view,
            public_view,
            legal_actions,
            dealer_wait,
            rejoin_waits,
            checkpoint: self.checkpoint.clone(),
            routes: self.routes(),
        }
    }

    /// In internet play, a live host announces its room code on the DHT, and stops when
    /// it is no longer one (it stepped down, or is taking over and not live yet).
    fn announce(&mut self) {
        let code = (self.internet && self.is_host() && self.is_live())
            .then(|| self.replica().map(|r| RoomCode::of(&r.room_id())))
            .flatten()
            .map(|own| self.squat.unwrap_or(own));
        if code != self.announced {
            self.announced = code;
            self.act(SwarmAction::Announce(code));
        }
    }

    /// How this node is connected to each seat's peer: by its best connection.
    fn routes(&self) -> BTreeMap<Seat, Route> {
        let mut routes = BTreeMap::new();
        for &(peer, route) in self.links.values() {
            let Some(seat) = self.seat_of_peer(peer) else {
                continue;
            };
            let entry = routes.entry(seat).or_insert(route);
            *entry = (*entry).min(route);
        }
        routes
    }

    /// Where the room's host listens, for an invite, and the address to name first: this
    /// node's addresses and its default-route address if it hosts, else the address
    /// book's entry for the node it follows (or the addresses it dialed) and the first
    /// address it dialed.
    fn host_addrs(&self) -> (Vec<Multiaddr>, Option<IpAddr>) {
        match &self.role {
            Role::Host(_) => (self.listening.clone(), default_route_ip()),
            Role::Peer(p) => {
                let addrs = p
                    .host
                    .and_then(|h| self.book.get(&h))
                    .filter(|addrs| !addrs.is_empty())
                    .unwrap_or(&p.addrs)
                    .clone();
                let dialed = p.addrs.iter().find_map(|a| {
                    a.iter().find_map(|p| match p {
                        Protocol::Ip4(v4) => Some(IpAddr::V4(v4)),
                        Protocol::Ip6(v6) => Some(IpAddr::V6(v6)),
                        _ => None,
                    })
                });
                (addrs, dialed)
            }
        }
    }

    fn on_tick(&mut self) -> Result<(), NetError> {
        self.expire_doomed();
        self.announce();
        if self.is_host() {
            self.tick_host()?;
        } else {
            self.tick_peer()?;
        }
        self.settle()
    }

    /// A peer redials a lost host, retries a host that does not serve the room yet, and
    /// moves on to the next host candidate once its host has been gone for
    /// [`FAILOVER_GRACE`] ticks, or at once if the host stalls the dealing.
    fn tick_peer(&mut self) -> Result<(), NetError> {
        if let Some(seat) = self.stalling_host() {
            if let Some(p) = self.peer_state() {
                if let Some(host) = p.host {
                    p.stalled.insert(host);
                }
            }
            return self.failover(Some(seat));
        }
        let connected = self
            .peer_state()
            .and_then(|p| p.host)
            .is_some_and(|h| self.connections.contains_key(&h));
        let Some(p) = self.peer_state() else {
            return Ok(());
        };
        p.busy = false;
        let mut hello = None;
        let mut redial = false;
        match &mut p.link {
            Link::Live | Link::Fetching { .. } => p.lost = 0,
            // A host slow to answer (busy checking a shuffle, say) is not lost; an answer
            // that never comes fails the request after its timeout.
            Link::Hello | Link::Offline { manual: true } => {}
            Link::Offline { manual: false } => {
                p.lost += 1;
                redial = true;
            }
            Link::Dialing { .. } => p.lost += 1,
            Link::Waiting { busy, ticks } => {
                if !*busy {
                    p.lost += 1;
                }
                *ticks += 1;
                if *ticks % RETRY == 0 {
                    hello = p.host.filter(|_| connected);
                }
            }
        }
        let due = p.lost >= FAILOVER_GRACE;
        if due && self.replica().is_some() {
            return self.failover(None);
        }
        if redial {
            self.dial_host();
        }
        if let Some(host) = hello {
            self.hello(host);
        }
        Ok(())
    }

    /// The room's host seat, if this peer follows it live and its session finds the
    /// dealing waiting on that seat past the stall deadline.
    fn stalling_host(&mut self) -> Option<Seat> {
        let now = self.clock.now();
        if !matches!(&self.role, Role::Peer(p) if matches!(p.link, Link::Live) && !p.spectator) {
            return None;
        }
        let Some(Local::Session(s)) = &mut self.local else {
            return None;
        };
        let host = s.replica().room().host()?;
        let wait = s.dealer_wait(now).filter(DealerWait::overdue)?;
        (host != s.seat() && wait.seats.contains(host)).then_some(host)
    }

    /// The host candidates in order: the room's host, then every other seated, connected
    /// seat after it in seat order that can be reached (this node if it listens and votes;
    /// another peer if the address book has its addresses).
    fn chain(&self) -> Vec<(Seat, PeerId)> {
        let Some(replica) = self.replica() else {
            return Vec::new();
        };
        let room = replica.room();
        let Some(host) = room.host() else {
            return Vec::new();
        };
        let voters = replica.voters();
        let order = std::iter::once(host).chain(
            room.seats()
                .turn_order_from(host)
                .filter(|&s| s != host && voters.contains(s)),
        );
        let mut chain = Vec::new();
        for seat in order {
            let Some(peer) = self.peer_of_seat(seat) else {
                continue;
            };
            let reachable = if peer == self.me {
                !self.listening.is_empty() && self.my_seat() == Some(seat) && voters.contains(seat)
            } else {
                seat == host || self.book.get(&peer).is_some_and(|a| !a.is_empty())
            };
            if reachable {
                chain.push((seat, peer));
            }
        }
        chain
    }

    /// Moves on to the host candidate after the current one (skipping stalled hosts):
    /// dials it, or takes over if it is this node. `kick` is the seat to kick on taking
    /// over: the host that stalled the dealing, or the signer of an envelope the host
    /// sequenced that this node rejected.
    fn failover(&mut self, kick: Option<Seat>) -> Result<(), NetError> {
        let chain = self.chain();
        let Some(p) = self.peer_state() else {
            return Ok(());
        };
        p.lost = 0;
        let current = p.host;
        let start = chain
            .iter()
            .position(|&(_, peer)| Some(peer) == current)
            .map_or(0, |i| i + 1);
        let next = (0..chain.len())
            .map(|i| (start + i) % chain.len())
            .find(|&i| {
                let peer = chain[i].1;
                Some(peer) != current && !p.stalled.contains(&peer)
            });
        let Some(next) = next else {
            return Ok(());
        };
        let (seat, peer) = chain[next];
        if peer == self.me {
            let gone = chain[..next].iter().map(|&(seat, _)| seat).collect();
            return self.start_takeover(kick, gone);
        }
        info!(host = %peer, %seat, kick = ?kick, "failing over to the next host candidate");
        let addrs = self.book.get(&peer).cloned().unwrap_or_default();
        if let Some(p) = self.peer_state() {
            p.host = Some(peer);
            p.addrs = addrs;
            p.link = Link::Offline { manual: false };
            p.dial = None;
            p.sync = None;
            p.in_flight = None;
            p.buffer.clear();
        }
        self.dial_host();
        Ok(())
    }

    /// A host drives its takeover, or proposes due motions and, while lonely, looks for a
    /// host that replaced it.
    fn tick_host(&mut self) -> Result<(), NetError> {
        if let Some(t) = self.takeover_mut() {
            t.ticks += 1;
            let ticks = t.ticks;
            return match t.stage {
                Stage::Gather => self.advance_takeover(),
                Stage::Handover { .. } if ticks % (2 * RETRY) == 0 => {
                    let subscribers = self
                        .host_state()
                        .map(|h| h.subscribers.iter().copied().collect())
                        .unwrap_or_default();
                    self.ask_handover(subscribers);
                    Ok(())
                }
                _ => Ok(()),
            };
        }
        self.probe_if_lonely();
        self.propose()
    }

    /// A host without subscribers while it knows other peers asks them, every [`RETRY`]
    /// ticks after [`FAILOVER_GRACE`], to describe their room: one that hosts this room
    /// replaced it.
    fn probe_if_lonely(&mut self) {
        let lonely = !self.offline && self.book.keys().any(|&p| p != self.me);
        let Some(h) = self.host_state() else {
            return;
        };
        if !lonely || !h.subscribers.is_empty() {
            h.lonely = 0;
            return;
        }
        h.lonely += 1;
        if h.lonely < FAILOVER_GRACE || h.lonely % RETRY != 0 {
            return;
        }
        let targets: Vec<(PeerId, Vec<Multiaddr>)> = self
            .book
            .iter()
            .filter(|(p, _)| **p != self.me && !self.banned.contains(p))
            .map(|(p, a)| (*p, a.clone()))
            .collect();
        for (peer, addrs) in targets {
            let token = self.send_to(peer, Request::Describe, addrs);
            if let Some(h) = self.host_state() {
                h.probes.insert(token);
            }
        }
    }

    /// Becomes a peer of `host`, which hosts this room now: resyncs from its log
    /// (replacing this node's) and reconnects.
    fn step_down(&mut self, host: PeerId) -> Result<(), NetError> {
        info!(%host, "another node hosts the room now; stepping down");
        let room = self.replica().map(Replica::room_id);
        let addrs = self.book.get(&host).cloned().unwrap_or_default();
        let mut p = PeerState::new(addrs, room, false);
        p.host = Some(host);
        p.fresh = false;
        p.followed = Some(self.me);
        self.role = Role::Peer(p);
        for peer in std::mem::take(&mut self.banned) {
            self.act(SwarmAction::Unblock(peer));
        }
        self.doomed.clear();
        self.outbox
            .retain(|i| matches!(i, RoomInput::Dealer { .. }));
        self.dial_host();
        Ok(())
    }

    /// Starts taking over as host: answers `Busy` while it gathers the other voters.
    fn start_takeover(&mut self, kick: Option<Seat>, gone: SeatSet) -> Result<(), NetError> {
        info!(kick = ?kick, gone = gone.len(), "taking over as host");
        self.role = Role::Host(HostState {
            takeover: Some(Takeover {
                kick,
                gone,
                ticks: 0,
                stage: Stage::Gather,
                lens: BTreeMap::new(),
                tried: BTreeSet::new(),
            }),
            ..HostState::default()
        });
        self.advance_takeover()
    }

    /// The peers of the voters a takeover waits for: every voter but this node and the
    /// seats presumed gone.
    fn expected_voters(&self) -> BTreeSet<PeerId> {
        let (Some(replica), Role::Host(h)) = (self.replica(), &self.role) else {
            return BTreeSet::new();
        };
        let Some(t) = &h.takeover else {
            return BTreeSet::new();
        };
        replica
            .voters()
            .iter()
            .filter(|&s| Some(s) != self.my_seat() && !t.gone.contains(s))
            .filter_map(|s| self.peer_of_seat(s))
            .collect()
    }

    /// Ends the gathering once every expected voter said `Hello` or [`TAKEOVER_WAIT`]
    /// ticks have passed.
    fn advance_takeover(&mut self) -> Result<(), NetError> {
        let expected = self.expected_voters();
        let Some(t) = self.takeover_mut() else {
            return Ok(());
        };
        if !matches!(t.stage, Stage::Gather) {
            return Ok(());
        }
        if t.ticks >= TAKEOVER_WAIT || expected.iter().all(|p| t.lens.contains_key(p)) {
            return self.catch_up();
        }
        Ok(())
    }

    /// Fetches the missing entries from the untried peer with the longest log, or takes
    /// over once no peer's log is longer.
    fn catch_up(&mut self) -> Result<(), NetError> {
        let len = self.replica().map_or(0, |r| r.log().len());
        let Some(t) = self.takeover_mut() else {
            return Ok(());
        };
        let best = t
            .lens
            .iter()
            .filter(|&(p, &l)| l > len && !t.tried.contains(p))
            .max_by_key(|&(_, &l)| l)
            .map(|(&p, _)| p);
        let Some(peer) = best else {
            return self.take_over();
        };
        debug!(%peer, from = len, "catching up from a longer log");
        let token = self.send(peer, Request::FetchLog { from: len });
        if let Some(t) = self.takeover_mut() {
            t.stage = Stage::Fetch { peer, token };
            t.ticks = 0;
        }
        Ok(())
    }

    /// Applies a chunk of a peer's log, checking every entry; on a bad entry the peer is
    /// not asked again.
    fn on_catch_up(
        &mut self,
        peer: PeerId,
        entries: Vec<LogEntry>,
        len: u64,
    ) -> Result<(), NetError> {
        let mut valid = !entries.is_empty();
        for entry in &entries {
            let have = self.replica().map_or(0, |r| r.log().len());
            let bytes = SignedEnvelope::from_entry(entry).and_then(|env| env.to_bytes());
            let applied = match bytes {
                Ok(bytes) if entry.seq == have => self.apply(&bytes, have).is_ok(),
                _ => false,
            };
            if !applied {
                valid = false;
                break;
            }
        }
        let have = self.replica().map_or(0, |r| r.log().len());
        if valid && have < len {
            let token = self.send(peer, Request::FetchLog { from: have });
            if let Some(t) = self.takeover_mut() {
                t.stage = Stage::Fetch { peer, token };
            }
            return Ok(());
        }
        if let Some(t) = self.takeover_mut() {
            t.tried.insert(peer);
        }
        self.catch_up()
    }

    /// Once caught up: puts a kick of the stalled or cheating seat on the ballot, or
    /// disconnects the hosts before this node until the room names it host, then proposes
    /// the handover.
    fn take_over(&mut self) -> Result<(), NetError> {
        let now = self.clock.now();
        let plugins = Arc::clone(&self.plugins);
        let kick = self.takeover_mut().and_then(|t| t.kick.take());
        if let (Some(target), Some(Local::Session(s))) = (kick, &mut self.local) {
            if let Ok(motion) = s.propose_kick(target, now, &refs(&plugins)) {
                if let Some(t) = self.takeover_mut() {
                    t.stage = Stage::Kick;
                }
                return self.start_ballot(Motion::Kick(motion));
            }
        }
        let Some(me) = self.my_seat() else {
            return self.abandon_takeover();
        };
        while let Some(room) = self.replica().map(Replica::room) {
            match room.host() {
                Some(host) if host != me && !room.disconnected().contains(host) => {
                    if !self.sequence_local(RoomInput::Disconnect(host))? {
                        break;
                    }
                }
                _ => break,
            }
        }
        let proposed = match &self.local {
            Some(Local::Session(s)) if s.replica().room().host() == Some(me) => {
                s.propose_handover().ok()
            }
            _ => None,
        };
        let Some(motion) = proposed else {
            return self.abandon_takeover();
        };
        if let Some(t) = self.takeover_mut() {
            t.stage = Stage::Handover {
                motion: Motion::Handover(motion),
                waiting: BTreeMap::new(),
            };
            t.ticks = 0;
        }
        let subscribers = self
            .host_state()
            .map(|h| h.subscribers.iter().copied().collect())
            .unwrap_or_default();
        self.ask_handover(subscribers);
        self.close_handover()
    }

    /// The room does not name this node host after all: it follows the room's host.
    fn abandon_takeover(&mut self) -> Result<(), NetError> {
        let host = self.host_peer().filter(|&h| h != self.me);
        info!(host = ?host, "the room names another host; following it");
        let room = self.replica().map(Replica::room_id);
        let addrs = host
            .and_then(|h| self.book.get(&h).cloned())
            .unwrap_or_default();
        let mut p = PeerState::new(addrs, room, false);
        p.host = host;
        p.fresh = false;
        p.followed = Some(self.me);
        self.role = Role::Peer(p);
        self.dial_host();
        Ok(())
    }

    /// Asks each of `peers` that is a voter, has not signed and is not being asked, to
    /// endorse the handover.
    fn ask_handover(&mut self, peers: Vec<PeerId>) {
        let me = self.my_seat();
        let voters = self.replica().map(Replica::voters).unwrap_or_default();
        let mut asks = Vec::new();
        if let Role::Host(h) = &self.role {
            if let Some(Takeover {
                stage: Stage::Handover { motion, waiting },
                ..
            }) = &h.takeover
            {
                for peer in peers {
                    let Some(seat) = self.seat_of_peer(peer) else {
                        continue;
                    };
                    let asked = waiting.values().any(|&s| s == seat);
                    if Some(seat) != me
                        && voters.contains(seat)
                        && !asked
                        && !motion.signed_by(seat)
                    {
                        asks.push((peer, seat, motion.clone()));
                    }
                }
            }
        }
        for (peer, seat, motion) in asks {
            let token = self.send(peer, Request::Endorse(motion));
            if let Some(Takeover {
                stage: Stage::Handover { waiting, .. },
                ..
            }) = self.takeover_mut()
            {
                waiting.insert(token, seat);
            }
        }
    }

    /// Sequences the handover once a majority of the voters signed it; the takeover ends.
    fn close_handover(&mut self) -> Result<(), NetError> {
        let ready = match (&self.role, self.replica()) {
            (Role::Host(h), Some(replica)) => matches!(
                &h.takeover,
                Some(Takeover { stage: Stage::Handover { motion, .. }, .. })
                    if motion.has_quorum(replica)
            ),
            _ => false,
        };
        if !ready {
            return Ok(());
        }
        let Some(mut takeover) = self.host_state().and_then(|h| h.takeover.take()) else {
            return Ok(());
        };
        let Stage::Handover { motion, .. } = std::mem::replace(&mut takeover.stage, Stage::Gather)
        else {
            return Ok(());
        };
        if self.sequence_local(motion.into_input())? {
            info!("handover sequenced; hosting the room");
            self.emit(NodeEvent::HostChanged { peer: self.me });
            return self.settle();
        }
        if let Some(h) = self.host_state() {
            h.takeover = Some(takeover);
        }
        self.take_over()
    }

    /// Closes the connections of peers whose grace ran out; a removed peer is blocked
    /// from then on.
    fn expire_doomed(&mut self) {
        let mut expired = Vec::new();
        for (&peer, ticks) in &mut self.doomed {
            *ticks = ticks.saturating_sub(1);
            if *ticks == 0 {
                expired.push(peer);
            }
        }
        for peer in expired {
            self.doomed.remove(&peer);
            if self.banned.contains(&peer) {
                self.act(SwarmAction::Block(peer));
            } else {
                self.act(SwarmAction::Disconnect(peer));
            }
        }
    }

    /// Brings everything up to date after a change: bans, the clock, the dealer's queued
    /// messages and report, then sequences (host) or submits (peer) this node's inputs.
    fn settle(&mut self) -> Result<(), NetError> {
        loop {
            self.after_change()?;
            if self.done {
                return Ok(());
            }
            if !self.is_host() {
                return self.send_next();
            }
            // A node taking over sequences nothing of its own until the handover.
            if self.in_takeover() {
                return Ok(());
            }
            let Some(input) = self.outbox.pop_front() else {
                return Ok(());
            };
            self.sequence_local(input)?;
        }
    }

    fn after_change(&mut self) -> Result<(), NetError> {
        self.ban_removed()?;
        if self.done {
            return Ok(());
        }
        let now = self.clock.now();
        let (live, held, host) = (self.is_live(), self.held, self.is_host());
        let in_flight = matches!(&self.role, Role::Peer(p) if p.in_flight.is_some());
        let Some(Local::Session(s)) = &mut self.local else {
            return Ok(());
        };
        s.observe(now);
        let gone = s.replica().room().disconnected().contains(s.seat());
        if gone
            && live
            && !self
                .outbox
                .iter()
                .any(|i| matches!(i, RoomInput::Reconnect))
        {
            let at = usize::from(in_flight).min(self.outbox.len());
            self.outbox.insert(at, RoomInput::Reconnect);
        }
        if !held {
            while let Some(msg) = s.take_dealer_message(|_| true) {
                self.outbox.push_back(RoomInput::Dealer {
                    hand: msg.hand,
                    body: msg.body,
                });
            }
        }
        if host {
            if let Some(cards) = s.take_report() {
                self.outbox.push_back(RoomInput::DealerDone(cards));
            }
        }
        Ok(())
    }

    /// Bans the peers of removed seats' keys: the host stops serving them and closes their
    /// connections after a grace in which they can see their removal, and a peer drops its
    /// connections to them (a kicked host it followed, say); this node stops if its own
    /// seat was removed.
    fn ban_removed(&mut self) -> Result<(), NetError> {
        let Some(replica) = self.replica() else {
            return Ok(());
        };
        let mut ban = Vec::new();
        let mut me_removed = None;
        for seat in replica.room().removed().iter() {
            if let Some(key) = replica.keys().get(seat) {
                let peer = peer_id(key)?;
                if peer == self.me {
                    me_removed = Some(seat);
                } else if !self.banned.contains(&peer) {
                    ban.push((peer, seat));
                }
            }
        }
        let mine =
            me_removed.and_then(|seat| removals(replica).into_iter().find(|r| r.seat == seat));
        for (peer, seat) in ban {
            info!(%peer, %seat, "banning a removed seat's peer");
            self.banned.insert(peer);
            let connected = self.connections.contains_key(&peer);
            let drop = match &mut self.role {
                Role::Host(h) => {
                    h.subscribers.remove(&peer);
                    if connected {
                        self.doomed.insert(peer, BAN_GRACE);
                    }
                    false
                }
                Role::Peer(p) => connected && p.host != Some(peer),
            };
            if drop {
                self.act(SwarmAction::Disconnect(peer));
            }
        }
        if let Some(removal) = mine.filter(|_| !self.done) {
            self.emit(NodeEvent::Removed(removal));
            self.done = true;
        }
        Ok(())
    }

    /// The host signs and applies its own `input` and rebroadcasts it; `true` if accepted.
    fn sequence_local(&mut self, input: RoomInput) -> Result<bool, NetError> {
        let plugins = Arc::clone(&self.plugins);
        let Some(Local::Session(s)) = &mut self.local else {
            return Ok(false);
        };
        let before = hand_marker(s.replica());
        let name = input.name();
        let signed = s
            .sign(&input)
            .and_then(|env| Ok((env.seq, env.to_bytes()?)));
        let (seq, bytes) = match signed {
            Ok(signed) => signed,
            Err(e) => {
                self.emit(NodeEvent::Rejected {
                    input: name,
                    reason: e.to_string(),
                });
                return Ok(false);
            }
        };
        match s.receive_bytes(&bytes, &refs(&plugins)) {
            Ok(()) => {
                debug!(seq, input = name, "sequenced");
                self.broadcast(Request::Sequenced(bytes));
                self.emit(NodeEvent::Applied { seq });
                self.after_apply(before)?;
                Ok(true)
            }
            Err(SessionError::Rejected(e)) => {
                self.emit(NodeEvent::Rejected {
                    input: name,
                    reason: e.to_string(),
                });
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn broadcast(&mut self, request: Request) {
        let Role::Host(h) = &self.role else {
            return;
        };
        let subscribers: Vec<PeerId> = h.subscribers.iter().copied().collect();
        for peer in subscribers {
            self.send(peer, request.clone());
        }
    }

    /// After an entry is applied: a hand that ended is checkpointed.
    fn after_apply(&mut self, before: (u32, bool)) -> Result<(), NetError> {
        let Some(replica) = self.replica() else {
            return Ok(());
        };
        let (hand, finished) = before;
        let (now_hand, now_finished) = hand_marker(replica);
        if !finished && (now_finished || (hand > 0 && now_hand > hand)) {
            self.hand_end();
        }
        self.check_checkpoint();
        Ok(())
    }

    /// At a hand end every voter signs a checkpoint of its log: the host collects the
    /// signatures, a peer sends its own to the host. Every other node records the
    /// checkpoint unsigned, to trim once it is co-signed.
    fn hand_end(&mut self) {
        let Some(replica) = self.replica() else {
            return;
        };
        let seq = replica.log().len().saturating_sub(1);
        debug!(
            seq,
            hand = replica.room().hand_number(),
            "hand ended; checkpointing"
        );
        let electorate = replica.electorate();
        let voter = electorate.voters.clone();
        self.hand_ends.insert(seq, electorate);
        while self.hand_ends.len() > HAND_ENDS {
            self.hand_ends.pop_first();
        }
        let s = match &mut self.local {
            Some(Local::Session(s)) if voter.contains(s.seat()) => s,
            Some(Local::Session(s)) => {
                let _ = s.record_checkpoint();
                return;
            }
            Some(Local::Follower(r)) => {
                let _ = r.checkpoint();
                return;
            }
            None => return,
        };
        // Not a voter after all (the session decides): nothing to sign.
        let Ok((checkpoint, sig)) = s.sign_checkpoint() else {
            return;
        };
        match &mut self.role {
            Role::Host(h) => {
                h.collecting = Some(checkpoint);
                self.finish_checkpoint();
            }
            Role::Peer(p) => {
                if let (Some(host), Link::Live) = (p.host, &p.link) {
                    let seq = checkpoint.checkpoint.seq;
                    self.send(host, Request::CheckpointSig { seq, sig });
                }
            }
        }
    }

    fn on_checkpoint_sig(&mut self, peer: PeerId, seq: u64, sig: Signature) {
        let (Some(replica), Some(electorate)) = (self.replica(), self.hand_ends.get(&seq)) else {
            return;
        };
        let seat = replica
            .keys()
            .iter()
            .find(|(_, key)| peer_id(key).is_ok_and(|id| id == peer))
            .map(|(seat, _)| seat);
        let (Some(seat), keys, electorate) = (seat, replica.keys().clone(), electorate.clone())
        else {
            return;
        };
        if let Some(cp) = self
            .host_state()
            .and_then(|h| h.collecting.as_mut())
            .filter(|cp| cp.checkpoint.seq == seq)
        {
            // A signature that does not verify is dropped; the quorum check decides.
            let _ = cp.add_signature(seat, sig, &keys, &electorate);
        }
        self.finish_checkpoint();
    }

    /// Once every voter signed, the host keeps the checkpoint and sends it to every peer.
    fn finish_checkpoint(&mut self) {
        let ready = match (&self.role, self.replica()) {
            (Role::Host(h), Some(replica)) => h.collecting.as_ref().is_some_and(|cp| {
                self.hand_ends
                    .get(&cp.checkpoint.seq)
                    .is_some_and(|e| cp.check_quorum(replica.keys(), e, Quorum::All).is_ok())
            }),
            _ => false,
        };
        if !ready {
            return;
        }
        let Some(cp) = self.host_state().and_then(|h| h.collecting.take()) else {
            return;
        };
        self.broadcast(Request::Checkpoint(Box::new(cp.clone())));
        self.emit(NodeEvent::Checkpoint {
            seq: cp.checkpoint.seq,
        });
        self.confirm_and_trim(&cp);
        self.checkpoint = Some(cp);
    }

    /// A checkpoint every voter co-signed: the local copy trims its log to the one before.
    fn confirm_and_trim(&mut self, cp: &SignedCheckpoint) {
        let plugins = Arc::clone(&self.plugins);
        if let Some(local) = &mut self.local {
            local.confirm_and_trim(cp, &refs(&plugins));
        }
    }

    /// A peer accepts the host's co-signed checkpoint once its own log reaches it, if it
    /// matches its log and every voter of that hand end signed it.
    fn check_checkpoint(&mut self) {
        let Some(len) = self.replica().map(|r| r.log().len()) else {
            return;
        };
        let Some(p) = self.peer_state() else {
            return;
        };
        if p.checkpoint
            .as_ref()
            .is_none_or(|cp| cp.checkpoint.seq >= len)
        {
            return;
        }
        let Some(cp) = p.checkpoint.take() else {
            return;
        };
        let (Some(replica), Some(electorate)) =
            (self.replica(), self.hand_ends.get(&cp.checkpoint.seq))
        else {
            return;
        };
        let valid = cp.verify_against(&replica.room_id(), replica.log()).is_ok()
            && cp
                .check_quorum(replica.keys(), electorate, Quorum::All)
                .is_ok();
        if valid {
            self.emit(NodeEvent::Checkpoint {
                seq: cp.checkpoint.seq,
            });
            self.confirm_and_trim(&cp);
            self.checkpoint = Some(cp);
        }
    }

    /// A peer signs and submits the outbox's front input once its log has caught up with
    /// the last answer; stale dealer messages and unsignable inputs are dropped.
    fn send_next(&mut self) -> Result<(), NetError> {
        loop {
            let Role::Peer(p) = &self.role else {
                return Ok(());
            };
            let ready = matches!(p.link, Link::Live) && !p.busy;
            let (Some(host), true, None) = (p.host, ready, p.in_flight) else {
                return Ok(());
            };
            let ready_at = p.ready_at;
            let (Some(local), Some(input)) = (&mut self.local, self.outbox.front()) else {
                return Ok(());
            };
            let replica = local.replica();
            if replica.log().len() < ready_at {
                return Ok(());
            }
            let hand_now = replica.room().hand_number();
            let signed = match (local, input) {
                (_, RoomInput::Dealer { hand, .. }) if *hand != hand_now => {
                    self.outbox.pop_front();
                    continue;
                }
                (Local::Session(s), input) if std::mem::take(&mut self.cheat) => {
                    s.sign_unchecked(input).map_err(|e| e.to_string())
                }
                (Local::Session(s), input) => s.sign(input).map_err(|e| e.to_string()),
                (Local::Follower(r), RoomInput::Join { .. }) => r
                    .room()
                    .join_seat()
                    .map_err(|e| e.to_string())
                    .and_then(|seat| {
                        r.sign_next(&self.key, seat, input)
                            .map_err(|e| e.to_string())
                    }),
                // Nothing but the join can be signed before the join is sequenced.
                (Local::Follower(_), _) => return Ok(()),
            };
            let bytes = signed.and_then(|env| env.to_bytes().map_err(|e| e.to_string()));
            match bytes {
                Ok(bytes) => {
                    let token = self.send(host, Request::Submit(bytes));
                    if let Some(p) = self.peer_state() {
                        p.in_flight = Some(token);
                    }
                    return Ok(());
                }
                Err(reason) => {
                    if let Some(input) = self.outbox.pop_front() {
                        self.emit(NodeEvent::Rejected {
                            input: input.name(),
                            reason,
                        });
                    }
                }
            }
        }
    }

    /// Connects to the host unless offline: says `Hello` over an open connection, or dials.
    fn dial_host(&mut self) {
        let Role::Peer(p) = &self.role else {
            return;
        };
        if !matches!(p.link, Link::Offline { manual: false }) {
            return;
        }
        match p.host.filter(|h| self.connections.contains_key(h)) {
            Some(host) => self.hello(host),
            None => {
                if let Some(p) = self.peer_state() {
                    p.link = Link::Dialing { next: 0 };
                }
                self.dial_next();
            }
        }
    }

    /// Subscribes to `host`, advertising this node's addresses and log length.
    fn hello(&mut self, host: PeerId) {
        let addrs = encode_addrs(&self.listening);
        let len = self.replica().map_or(0, |r| r.log().len());
        let token = self.send(host, Request::Hello { addrs, len });
        if let Some(p) = self.peer_state() {
            p.link = Link::Hello;
            p.dial = None;
            p.sync = Some(token);
        }
    }

    /// Tells the room this node's addresses changed: a host shares its book again, a peer
    /// connected to its host sends it `Addrs` (one not yet connected sends them in its
    /// `Hello`).
    fn readvertise(&mut self) {
        let addrs = encode_addrs(&self.listening);
        match &self.role {
            Role::Host(HostState { takeover: None, .. }) => {
                self.broadcast(self.book_request());
            }
            Role::Host(_) => {}
            Role::Peer(p) => {
                if let Some(host) = p.host.filter(|h| self.connections.contains_key(h)) {
                    self.send(host, Request::Addrs(addrs));
                }
            }
        }
    }

    fn dial_next(&mut self) {
        let Some(p) = self.peer_state() else {
            return;
        };
        let Link::Dialing { next } = &mut p.link else {
            return;
        };
        let Some(addr) = p.addrs.get(*next).cloned() else {
            p.link = Link::Offline { manual: false };
            p.dial = None;
            return;
        };
        *next += 1;
        let opts = match p.host {
            Some(host) => DialOpts::peer_id(host).addresses(vec![addr]).build(),
            None => DialOpts::unknown_peer_id().address(addr).build(),
        };
        p.dial = Some(opts.connection_id());
        self.act(SwarmAction::Dial(opts));
    }

    fn on_swarm(&mut self, input: SwarmInput) -> Result<(), NetError> {
        match input {
            SwarmInput::Listening(address) => {
                if !self.listening.contains(&address) {
                    self.listening.push(address.clone());
                    self.emit(NodeEvent::Listening(address));
                    self.readvertise();
                }
            }
            SwarmInput::Discovered(peer, addr) => self.emit(NodeEvent::Discovered { peer, addr }),
            SwarmInput::Expired(address) => {
                let before = self.listening.len();
                self.listening.retain(|a| *a != address);
                if self.listening.len() != before {
                    self.readvertise();
                }
            }
            SwarmInput::Connected {
                peer,
                connection,
                relayed,
            } => {
                *self.connections.entry(peer).or_default() += 1;
                // DCUtR reports success only on the side whose dial won; the other side
                // accepts a direct connection from a peer it reached only through a relay,
                // which the room never dials on its own.
                let upgrade = self
                    .links
                    .values()
                    .any(|&(p, route)| p == peer && route == Route::Relayed);
                let route = if relayed {
                    Route::Relayed
                } else if self.punched.remove(&connection) || upgrade {
                    Route::HolePunched
                } else {
                    Route::Direct
                };
                debug!(%peer, route = route_name(route), "connected");
                self.links.insert(connection, (peer, route));
                self.on_connected(peer, connection);
            }
            SwarmInput::Disconnected {
                peer,
                connection,
                remaining,
            } => {
                self.links.remove(&connection);
                self.punched.remove(&connection);
                if remaining == 0 {
                    debug!(%peer, "disconnected");
                    self.connections.remove(&peer);
                    return self.on_disconnected(peer);
                }
                self.connections.insert(peer, remaining);
            }
            SwarmInput::HolePunched(connection) => match self.links.get_mut(&connection) {
                Some((peer, route)) => {
                    info!(%peer, "hole punched: a direct connection");
                    *route = Route::HolePunched;
                }
                None => {
                    self.punched.insert(connection);
                }
            },
            SwarmInput::DialFailed(connection) => {
                if self
                    .peer_state()
                    .is_some_and(|p| p.dial == Some(connection))
                {
                    self.dial_next();
                }
            }
            SwarmInput::Request {
                peer,
                token,
                request,
            } => {
                trace!(%peer, kind = request.kind(), "request");
                let (response, close) = self.on_request(peer, request)?;
                trace!(%peer, kind = response.kind(), close, "answer");
                self.act(SwarmAction::Respond {
                    token,
                    response,
                    close,
                });
                return self.settle();
            }
            SwarmInput::Response {
                peer,
                token,
                response,
            } => {
                trace!(%peer, kind = response.kind(), "response");
                return self.on_response(peer, token, response);
            }
            SwarmInput::Failure { token, invalid } => {
                debug!(token, invalid, "request failed");
                return self.on_failure(token, invalid);
            }
        }
        Ok(())
    }

    fn on_connected(&mut self, peer: PeerId, connection: ConnectionId) {
        if self.offline {
            self.act(SwarmAction::Close(connection));
            return;
        }
        if self.is_host() {
            self.admit(peer);
            return;
        }
        let Some(p) = self.peer_state() else {
            return;
        };
        if !matches!(p.link, Link::Dialing { .. }) || p.dial != Some(connection) {
            return;
        }
        if p.host.is_some_and(|host| host != peer) {
            self.act(SwarmAction::Close(connection));
            self.dial_next();
            return;
        }
        self.hello(peer);
    }

    /// The peers of seated and pending seats, other than this node's.
    fn seat_peers(&self) -> BTreeSet<PeerId> {
        let Some(replica) = self.replica() else {
            return BTreeSet::new();
        };
        let room = replica.room();
        replica
            .keys()
            .iter()
            .filter(|&(seat, _)| {
                (room.seats().contains(seat) || room.pending().contains(seat))
                    && !room.removed().contains(seat)
            })
            .filter_map(|(_, key)| peer_id(key).ok())
            .filter(|&peer| peer != self.me)
            .collect()
    }

    /// Places in use, counted like seats: the host's own, one per other seat (connected or
    /// away, so a returning player always fits), plus every other connected peer not
    /// already on its way out.
    fn peers_in_use(&self) -> usize {
        let seats = self.seat_peers();
        let others = self
            .connections
            .keys()
            .filter(|&p| {
                *p != self.me
                    && !seats.contains(p)
                    && !self.banned.contains(p)
                    && !self.doomed.contains_key(p)
            })
            .count();
        1 + seats.len() + others
    }

    fn connection_limit(&self) -> u8 {
        self.replica()
            .map_or(cipher_cards_core::ConnectionLimit::DEFAULT, |r| {
                r.room().settings().connection_limit
            })
            .peers()
    }

    /// The host's connection policy: a removed seat's peer gets a grace to see its removal;
    /// a peer that is not a player is refused beyond the room's connection limit.
    fn admit(&mut self, peer: PeerId) {
        if self.banned.contains(&peer) {
            self.doomed.entry(peer).or_insert(BAN_GRACE);
            return;
        }
        if self.doomed.contains_key(&peer) || self.seat_peers().contains(&peer) {
            return;
        }
        if self.peers_in_use() > usize::from(self.connection_limit()) {
            info!(%peer, limit = self.connection_limit(), "room full; refusing a peer");
            self.doomed.insert(peer, FULL_GRACE);
        }
    }

    fn on_disconnected(&mut self, peer: PeerId) -> Result<(), NetError> {
        if self.doomed.remove(&peer).is_some() && self.banned.contains(&peer) {
            self.act(SwarmAction::Block(peer));
        }
        match &mut self.role {
            Role::Peer(p) => {
                if p.host != Some(peer) {
                    return Ok(());
                }
                let manual = matches!(p.link, Link::Offline { manual: true });
                p.link = Link::Offline { manual };
                p.in_flight = None;
                p.sync = None;
                self.emit(NodeEvent::PeerLost(peer));
                Ok(())
            }
            Role::Host(h) => {
                h.subscribers.remove(&peer);
                let Some(replica) = self.replica() else {
                    return Ok(());
                };
                let room = replica.room();
                let seat = replica
                    .keys()
                    .iter()
                    .find(|(_, key)| peer_id(key).is_ok_and(|id| id == peer))
                    .map(|(seat, _)| seat);
                if let Some(seat) = seat {
                    let present = room.seats().contains(seat) || room.pending().contains(seat);
                    if present
                        && !room.disconnected().contains(seat)
                        && !room.removed().contains(seat)
                    {
                        self.emit(NodeEvent::PeerLost(peer));
                        self.outbox.push_back(RoomInput::Disconnect(seat));
                    }
                }
                self.settle()
            }
        }
    }

    /// The answer to a request, and whether to close the connection once it is sent.
    fn on_request(&mut self, peer: PeerId, request: Request) -> Result<(Response, bool), NetError> {
        if self.is_host() {
            return self.host_request(peer, request);
        }
        let from_host = self.peer_state().is_some_and(|p| p.host == Some(peer));
        let response = match request {
            Request::Sequenced(bytes) if from_host => {
                let Ok(env) = SignedEnvelope::from_bytes(&bytes) else {
                    return Ok((Response::Unwanted, false));
                };
                if let Some(p) = self.peer_state() {
                    p.buffer.insert(env.seq, bytes);
                }
                if self.is_live() {
                    self.drain()?;
                }
                Response::Ack
            }
            Request::Endorse(motion) if from_host => {
                let now = self.clock.now();
                let plugins = Arc::clone(&self.plugins);
                match self.session_mut() {
                    None => Response::Refused {
                        reason: "not seated".into(),
                    },
                    Some(s) => {
                        let signed = match &motion {
                            Motion::Kick(m) => s.endorse_kick(m, now, &refs(&plugins)),
                            Motion::Timeout(m) => s.endorse_timeout(m, now),
                            Motion::Handover(m) => s.endorse_handover(m),
                        };
                        match signed {
                            Ok(sig) => Response::Endorsed(sig),
                            Err(e) => Response::Refused {
                                reason: e.to_string(),
                            },
                        }
                    }
                }
            }
            Request::Checkpoint(cp) if from_host => {
                if let Some(p) = self.peer_state() {
                    p.checkpoint = Some(*cp);
                }
                self.check_checkpoint();
                Response::Ack
            }
            Request::Peers(entries) if from_host => {
                for entry in entries {
                    if let Ok(peer) = PeerId::from_bytes(&entry.peer) {
                        self.learn(peer, entry.addrs);
                    }
                }
                Response::Ack
            }
            // The node this peer follows is taking over and catches up from it.
            Request::FetchLog { from } if from_host => match self.replica() {
                Some(replica) => log_response(replica, from),
                None => Response::Unwanted,
            },
            _ => Response::Unwanted,
        };
        Ok((response, false))
    }

    fn host_request(
        &mut self,
        peer: PeerId,
        request: Request,
    ) -> Result<(Response, bool), NetError> {
        if self.replica().is_none() {
            return Ok((Response::Unwanted, false));
        }
        let banned = self.banned.contains(&peer);
        let full = !banned && self.doomed.contains_key(&peer);
        // Until its handover is proposed, a node taking over serves nobody.
        let busy = matches!(
            &self.role,
            Role::Host(HostState { takeover: Some(t), .. })
                if !matches!(t.stage, Stage::Handover { .. })
        );
        let taking_over = self.in_takeover();
        Ok(match request {
            Request::Hello { .. } if full => (
                Response::Full {
                    limit: self.connection_limit(),
                },
                true,
            ),
            Request::Hello { addrs, len } => {
                let changed = !banned && self.learn(peer, addrs);
                if busy {
                    if let Some(t) = self.takeover_mut() {
                        t.lens.insert(peer, len);
                    }
                    self.advance_takeover()?;
                    return Ok((Response::Busy, false));
                }
                let Some(replica) = self.replica() else {
                    return Ok((Response::Unwanted, false));
                };
                let response = Response::Room {
                    genesis: Box::new(replica.genesis().clone()),
                    len: replica.log().len(),
                };
                // A removed seat's peer may read the log, to see its removal, but is not
                // sent new entries.
                if !banned {
                    if let Some(h) = self.host_state() {
                        h.subscribers.insert(peer);
                    }
                }
                if changed {
                    self.broadcast(self.book_request());
                }
                (response, false)
            }
            Request::FetchLog { .. } | Request::FetchSnapshot { .. } if full => {
                (Response::Unwanted, true)
            }
            Request::FetchSnapshot { offset, .. } => {
                trace!(%peer, offset, "serving a snapshot chunk");
                (self.snapshot_response(offset), false)
            }
            Request::FetchLog { from } => {
                let Some(replica) = self.replica() else {
                    return Ok((Response::Unwanted, false));
                };
                if from < replica.log().base() {
                    debug!(%peer, from, base = replica.log().base(), "trimmed: serving the snapshot");
                    return Ok((self.snapshot_response(0), false));
                }
                let response = log_response(replica, from);
                if let Response::Log { entries, len } = &response {
                    let reached = from.saturating_add(u64::try_from(entries.len()).unwrap_or(0));
                    if reached >= *len && !banned {
                        self.on_synced(peer);
                    }
                }
                (response, false)
            }
            Request::Submit(_) if banned || full => (
                Response::Rejected {
                    reason: "this peer may not submit to the room".into(),
                },
                false,
            ),
            Request::Submit(_) if taking_over => (Response::Busy, false),
            Request::Submit(bytes) => (self.host_submit(bytes)?, false),
            Request::CheckpointSig { seq, sig } => {
                self.on_checkpoint_sig(peer, seq, sig);
                (Response::Ack, false)
            }
            Request::Describe if taking_over => (Response::Busy, full),
            Request::Describe => match self.replica() {
                Some(replica) => (Response::Info(self.room_info(replica)), full),
                None => (Response::Unwanted, full),
            },
            Request::Addrs(_) if banned || full => (Response::Unwanted, full),
            Request::Addrs(addrs) => {
                if self.learn(peer, addrs) && !busy {
                    self.broadcast(self.book_request());
                }
                (Response::Ack, false)
            }
            _ => (Response::Unwanted, false),
        })
    }

    /// The chunk from byte `offset` on of the snapshot the local log starts after; the
    /// encoding is kept until the log is trimmed again.
    fn snapshot_response(&mut self, offset: u64) -> Response {
        let Some(snapshot) = self.replica().and_then(Replica::snapshot) else {
            return Response::Unwanted;
        };
        let seq = snapshot.seq();
        if self.snapshot_bytes.as_ref().is_none_or(|(s, _)| *s != seq) {
            let Ok(bytes) = snapshot.to_bytes() else {
                return Response::Unwanted;
            };
            self.snapshot_bytes = Some((seq, bytes));
        }
        let Some((seq, bytes)) = &self.snapshot_bytes else {
            return Response::Unwanted;
        };
        let start = usize::try_from(offset).map_or(bytes.len(), |o| o.min(bytes.len()));
        let end = start.saturating_add(SERVED_CHUNK).min(bytes.len());
        Response::Snapshot {
            seq: *seq,
            offset: u64::try_from(start).unwrap_or(u64::MAX),
            total: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            bytes: bytes[start..end].to_vec(),
        }
    }

    /// A subscriber fetched the whole log: it gets the address book and, during a takeover,
    /// is asked to endorse the handover.
    fn on_synced(&mut self, peer: PeerId) {
        let book = self.book_request();
        self.send(peer, book);
        if self.in_takeover() {
            self.ask_handover(vec![peer]);
        }
    }

    fn room_info(&self, replica: &Replica) -> RoomInfo {
        let subscribers = match &self.role {
            Role::Host(h) => h.subscribers.len(),
            Role::Peer(_) => 0,
        };
        let room = replica.room();
        RoomInfo {
            room_id: replica.room_id(),
            game: room.settings().game.clone(),
            phase: room.phase().name().to_owned(),
            players: count(room.seats().len() + room.pending().len()),
            hand_number: room.hand_number(),
            peers: count(subscribers + 1),
            connection_limit: self.connection_limit(),
        }
    }

    fn host_submit(&mut self, bytes: Vec<u8>) -> Result<Response, NetError> {
        let plugins = Arc::clone(&self.plugins);
        let env = match SignedEnvelope::from_bytes(&bytes) {
            Ok(env) => env,
            Err(e) => {
                return Ok(Response::Rejected {
                    reason: e.to_string(),
                })
            }
        };
        let Some(Local::Session(s)) = &mut self.local else {
            return Ok(Response::Unwanted);
        };
        let len = s.replica().log().len();
        if env.seq != len {
            return Ok(Response::Stale { len });
        }
        let before = hand_marker(s.replica());
        match s.receive(&env, &refs(&plugins)) {
            Ok(()) => {
                let input = RoomInput::from_bytes(&env.payload).map_or("unreadable", |i| i.name());
                debug!(seq = env.seq, seat = %env.seat, input, "sequenced a peer's input");
                self.broadcast(Request::Sequenced(bytes));
                self.emit(NodeEvent::Applied { seq: env.seq });
                self.after_apply(before)?;
                Ok(Response::Accepted { seq: env.seq })
            }
            Err(SessionError::Rejected(e)) => {
                let evidence = s.holds_evidence(env.seat);
                warn!(seat = %env.seat, seq = env.seq, evidence, error = %e, "submission rejected");
                if evidence {
                    if let Some(h) = self.host_state() {
                        h.suspects.insert(env.seat);
                    }
                }
                Ok(Response::Rejected {
                    reason: e.to_string(),
                })
            }
            Err(e) => Err(e.into()),
        }
    }

    fn on_response(
        &mut self,
        peer: PeerId,
        token: u64,
        response: Response,
    ) -> Result<(), NetError> {
        if self.is_host() {
            return self.host_response(peer, token, response);
        }
        let Some(p) = self.peer_state() else {
            return Ok(());
        };
        if p.in_flight == Some(token) {
            p.in_flight = None;
            match response {
                Response::Accepted { seq } => {
                    p.ready_at = seq.saturating_add(1);
                    self.outbox.pop_front();
                }
                Response::Stale { len } => p.ready_at = len,
                Response::Busy => p.busy = true,
                Response::Rejected { reason } => {
                    if let Some(input) = self.outbox.pop_front() {
                        self.emit(NodeEvent::Rejected {
                            input: input.name(),
                            reason,
                        });
                    }
                }
                _ => {}
            }
            return self.settle();
        }
        if p.sync != Some(token) {
            return Ok(());
        }
        p.sync = None;
        match response {
            Response::Room { genesis, .. } => self.on_genesis(peer, *genesis),
            Response::Log { entries, len } => self.on_log(peer, entries, len),
            Response::Snapshot {
                seq,
                offset,
                total,
                bytes,
            } => self.on_snapshot(peer, seq, offset, total, bytes),
            Response::Full { limit } => Err(NetError::RoomFull { limit }),
            Response::Busy if matches!(p.link, Link::Hello) => {
                p.lost = 0;
                p.link = Link::Waiting {
                    busy: true,
                    ticks: 0,
                };
                Ok(())
            }
            Response::Unwanted if matches!(p.link, Link::Hello) => {
                p.link = Link::Waiting {
                    busy: false,
                    ticks: 0,
                };
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Answers to a host's requests: probes for its replacement, a takeover's log fetches
    /// and handover endorsements, and ballot endorsements.
    fn host_response(
        &mut self,
        peer: PeerId,
        token: u64,
        response: Response,
    ) -> Result<(), NetError> {
        let room = self.replica().map(Replica::room_id);
        let (Role::Host(h), local) = (&mut self.role, &self.local) else {
            return Ok(());
        };
        if h.probes.remove(&token) {
            return match response {
                Response::Info(info) if Some(info.room_id) == room => self.step_down(peer),
                _ => Ok(()),
            };
        }
        if let Some(t) = h.takeover.as_mut() {
            match &mut t.stage {
                Stage::Fetch {
                    peer: from,
                    token: want,
                } if *want == token => {
                    let from = *from;
                    return match response {
                        Response::Log { entries, len } => self.on_catch_up(from, entries, len),
                        _ => {
                            t.tried.insert(from);
                            self.catch_up()
                        }
                    };
                }
                Stage::Handover { motion, waiting } => {
                    if let Some(seat) = waiting.remove(&token) {
                        if let (Response::Endorsed(sig), Some(local)) = (response, local) {
                            motion.add(local.replica(), seat, sig);
                        }
                        return self.close_handover();
                    }
                }
                _ => {}
            }
        }
        let Some(ballot) = h.ballot.as_mut() else {
            return Ok(());
        };
        let Some(seat) = ballot.waiting.remove(&token) else {
            return Ok(());
        };
        if let (Response::Endorsed(sig), Some(Local::Session(s))) = (response, local) {
            ballot.motion.add(s.replica(), seat, sig);
        }
        self.close_ballot()
    }

    fn on_failure(&mut self, token: u64, invalid: bool) -> Result<(), NetError> {
        match &mut self.role {
            Role::Host(h) => {
                if h.probes.remove(&token) {
                    return Ok(());
                }
                if let Some(t) = h.takeover.as_mut() {
                    match &mut t.stage {
                        Stage::Fetch { peer, token: want } if *want == token => {
                            t.tried.insert(*peer);
                            return self.catch_up();
                        }
                        Stage::Handover { waiting, .. } => {
                            if waiting.remove(&token).is_some() {
                                return Ok(());
                            }
                        }
                        _ => {}
                    }
                }
                if h.ballot
                    .as_mut()
                    .is_some_and(|b| b.waiting.remove(&token).is_some())
                {
                    return self.close_ballot();
                }
                Ok(())
            }
            Role::Peer(p) => {
                if p.in_flight == Some(token) {
                    p.in_flight = None;
                    // An oversized or undecodable frame fails again on a retry; anything
                    // else is retried once the link is back.
                    if invalid {
                        if let Some(input) = self.outbox.pop_front() {
                            self.emit(NodeEvent::Rejected {
                                input: input.name(),
                                reason: "the frame is over the size cap".into(),
                            });
                        }
                        return self.settle();
                    }
                }
                if p.sync == Some(token) {
                    // Start over on a fresh connection.
                    p.sync = None;
                    p.link = Link::Offline { manual: false };
                    if let Some(host) = p.host {
                        self.act(SwarmAction::Disconnect(host));
                    }
                }
                Ok(())
            }
        }
    }

    fn on_genesis(
        &mut self,
        peer: PeerId,
        genesis: cipher_cards_protocol::RoomGenesis,
    ) -> Result<(), NetError> {
        let room_id = genesis.room_id()?;
        let expected = self.peer_state().and_then(|p| p.room);
        let prefix = self.peer_state().and_then(|p| p.prefix);
        let same = match &self.local {
            Some(local) => local.replica().genesis() == &genesis,
            None => true,
        };
        if expected.is_some_and(|r| r != room_id)
            || prefix.is_some_and(|p| !p.matches(&room_id))
            || !same
        {
            warn!(%peer, "a host answered for another room");
            self.act(SwarmAction::Disconnect(peer));
            return Err(NetError::WrongRoom);
        }
        debug!(%peer, "room found; fetching the log");
        if self.local.is_none() {
            self.local = Some(Local::Follower(Box::new(Replica::new(genesis)?)));
        }
        let token = self.send(peer, Request::FetchLog { from: 0 });
        if let Some(p) = self.peer_state() {
            p.host = Some(peer);
            p.room = Some(room_id);
            p.link = Link::Fetching(Box::default());
            p.sync = Some(token);
        }
        Ok(())
    }

    /// A chunk of the snapshot the host's trimmed log starts after: the fetch starts over
    /// with a new snapshot at offset 0; once whole, the entries after it are fetched.
    fn on_snapshot(
        &mut self,
        peer: PeerId,
        seq: u64,
        offset: u64,
        total: u64,
        bytes: Vec<u8>,
    ) -> Result<(), NetError> {
        let Some(p) = self.peer_state() else {
            return Ok(());
        };
        let Link::Fetching(fetch) = &mut p.link else {
            return Ok(());
        };
        if offset == 0 {
            debug!(%peer, seq, total, "fetching a snapshot");
            **fetch = Fetch {
                partial: Some((seq, Vec::new())),
                ..Fetch::default()
            };
        }
        let fits = usize::try_from(total).is_ok_and(|t| t <= MAX_SNAPSHOT_BYTES);
        let next = match &mut fetch.partial {
            Some((want, part))
                if *want == seq
                    && fits
                    && !bytes.is_empty()
                    && u64::try_from(part.len()) == Ok(offset) =>
            {
                part.extend(bytes);
                let have = u64::try_from(part.len()).unwrap_or(u64::MAX);
                (have <= total).then_some(have)
            }
            _ => None,
        };
        let request = match next {
            // Out of order, oversized or empty: start over on a fresh connection.
            None => {
                warn!(%peer, seq, offset, total, "bad snapshot chunk; starting over");
                p.link = Link::Offline { manual: false };
                self.act(SwarmAction::Disconnect(peer));
                return Ok(());
            }
            Some(have) if have < total => Request::FetchSnapshot { seq, offset: have },
            Some(_) => {
                let part = fetch.partial.take().map(|(_, b)| b).unwrap_or_default();
                let Ok(snapshot) = RoomSnapshot::from_bytes(&part) else {
                    warn!(%peer, seq, total, "undecodable snapshot; starting over");
                    p.link = Link::Offline { manual: false };
                    self.act(SwarmAction::Disconnect(peer));
                    return Ok(());
                };
                debug!(seq, total, "snapshot fetched");
                fetch.snapshot = Some(snapshot);
                fetch.entries.clear();
                Request::FetchLog { from: fetch.next() }
            }
        };
        let token = self.send(peer, request);
        if let Some(p) = self.peer_state() {
            p.sync = Some(token);
        }
        Ok(())
    }

    fn on_log(&mut self, peer: PeerId, chunk: Vec<LogEntry>, len: u64) -> Result<(), NetError> {
        let Some(p) = self.peer_state() else {
            return Ok(());
        };
        let Link::Fetching(fetch) = &mut p.link else {
            return Ok(());
        };
        if chunk.first().is_some_and(|e| e.seq == fetch.next()) {
            fetch.entries.extend(chunk);
            let have = fetch.next();
            if have < len {
                let token = self.send(peer, Request::FetchLog { from: have });
                if let Some(p) = self.peer_state() {
                    p.sync = Some(token);
                }
                return Ok(());
            }
        }
        let fetch = std::mem::take(&mut **fetch);
        p.link = Link::Live;
        info!(
            %peer,
            snapshot = ?fetch.snapshot.as_ref().map(RoomSnapshot::seq),
            entries = fetch.entries.len(),
            "log fetched; following the host"
        );
        self.resync(fetch.snapshot.as_ref(), &fetch.entries)?;
        // Whoever answers must be the room's host by its own log: the creator at first,
        // later whoever took over.
        if self.host_peer() != Some(peer) {
            return self.wrong_host(peer);
        }
        let mut changed = false;
        if let Some(p) = self.peer_state() {
            p.lost = 0;
            p.fresh = false;
            changed = p.followed.is_some_and(|f| f != peer);
            p.followed = Some(peer);
        }
        if changed {
            self.emit(NodeEvent::HostChanged { peer });
        }
        self.drain()?;
        self.settle()
    }

    /// The peer that sent the log is not the room's host by it: a fresh joiner stops; a
    /// peer that followed a host before tries the next candidate.
    fn wrong_host(&mut self, peer: PeerId) -> Result<(), NetError> {
        warn!(%peer, "the log came from a node that is not the room's host");
        self.act(SwarmAction::Disconnect(peer));
        let Some(p) = self.peer_state() else {
            return Ok(());
        };
        if p.fresh {
            return Err(NetError::WrongRoom);
        }
        p.link = Link::Offline { manual: false };
        p.sync = None;
        p.in_flight = None;
        self.failover(None)
    }

    /// Rebuilds the local copy from the fetched log, which starts after `snapshot` if the
    /// host trimmed it (and the snapshot is checked first). A session whose seat is still its own
    /// keeps its dealer and hand and resyncs; one whose seat was freed meanwhile (a drop
    /// in the lobby, or as a pending seat) becomes a follower and joins again, as does a
    /// follower that has not joined yet (unless it is a spectator).
    fn resync(
        &mut self,
        snapshot: Option<&RoomSnapshot>,
        entries: &[LogEntry],
    ) -> Result<(), NetError> {
        let plugins = Arc::clone(&self.plugins);
        let base = snapshot.map_or(0, |s| s.seq() + 1);
        let diverged = |reason: String| NetError::Diverged {
            seq: base + u64::try_from(entries.len()).unwrap_or(u64::MAX),
            reason,
        };
        let Some(local) = self.local.take() else {
            return Ok(());
        };
        let genesis = local.replica().genesis().clone();
        let replica = match Replica::replay_from(genesis, snapshot, entries, &refs(&plugins)) {
            Ok(replica) => replica,
            Err(e) => {
                self.local = Some(local);
                return Err(diverged(e.to_string()));
            }
        };
        let mine = replica.keys().seat_of(&self.key.verifying_key());
        match local {
            Local::Session(mut s) if mine == Some(s.seat()) => {
                let result = s.resync_replica(replica);
                self.local = Some(Local::Session(s));
                return match result {
                    Ok(()) => Ok(()),
                    Err(SessionError::Rejected(e) | SessionError::Protocol(e)) => {
                        Err(diverged(e.to_string()))
                    }
                    Err(e) => Err(e.into()),
                };
            }
            Local::Session(_) => {
                self.outbox.clear();
                self.emit(NodeEvent::SeatLost);
            }
            Local::Follower(_) => {}
        }
        let spectator = matches!(&self.role, Role::Peer(p) if p.spectator);
        if let (None, false, Some(name)) = (mine, spectator, &self.name) {
            let join = RoomInput::Join {
                key: self.key.verifying_key(),
                name: name.clone(),
            };
            if !self.outbox.contains(&join) {
                self.outbox.push_front(join);
            }
        }
        self.local = Some(Local::Follower(Box::new(replica)));
        self.adopt()
    }

    /// Applies buffered envelopes in log order.
    fn drain(&mut self) -> Result<(), NetError> {
        loop {
            let Some(len) = self.replica().map(|r| r.log().len()) else {
                return Ok(());
            };
            let Some(p) = self.peer_state() else {
                return Ok(());
            };
            p.buffer = p.buffer.split_off(&len);
            let Some(bytes) = p.buffer.remove(&len) else {
                return Ok(());
            };
            self.apply(&bytes, len)?;
        }
    }

    fn apply(&mut self, bytes: &[u8], seq: u64) -> Result<(), NetError> {
        let plugins = Arc::clone(&self.plugins);
        let plugins = refs(&plugins);
        let Some(local) = &mut self.local else {
            return Ok(());
        };
        let before = hand_marker(local.replica());
        let rejected = match local {
            Local::Session(s) => match s.receive_bytes(bytes, &plugins) {
                Ok(()) => None,
                Err(SessionError::Rejected(e)) => Some(e.to_string()),
                Err(e) => return Err(e.into()),
            },
            Local::Follower(r) => SignedEnvelope::from_bytes(bytes)
                .and_then(|env| r.receive(&env, &plugins))
                .err()
                .map(|e| e.to_string()),
        };
        if let Some(reason) = rejected {
            return self.host_sent_invalid(bytes, seq, reason);
        }
        self.emit(NodeEvent::Applied { seq });
        self.after_apply(before)?;
        self.adopt()
    }

    /// The host sequenced an envelope this node rejects, so the host is faulty or
    /// malicious. A live peer skips it and fails over to the next host candidate, to kick
    /// the envelope's signer on taking over if its session kept the envelope as evidence
    /// (the host itself, if it signed it). Anywhere else (catching up during a takeover)
    /// it is [`NetError::Diverged`], as it is for a peer left without another candidate.
    fn host_sent_invalid(
        &mut self,
        bytes: &[u8],
        seq: u64,
        reason: String,
    ) -> Result<(), NetError> {
        let diverged = NetError::Diverged { seq, reason };
        let signer = SignedEnvelope::from_bytes(bytes).ok().map(|env| env.seat);
        let evidence = match (&self.local, signer) {
            (Some(Local::Session(s)), Some(seat)) => s.holds_evidence(seat).then_some(seat),
            _ => None,
        };
        warn!(
            seq,
            signer = ?signer,
            evidence = evidence.is_some(),
            "the host sequenced an entry this node rejects"
        );
        let Some(p) = self.peer_state() else {
            return Err(diverged);
        };
        let Some(host) = p.host else {
            return Err(diverged);
        };
        p.stalled.insert(host);
        self.failover(evidence)?;
        if matches!(&self.role, Role::Peer(p) if p.host == Some(host)) {
            return Err(diverged);
        }
        self.emit(NodeEvent::HostRejected {
            reason: diverged.to_string(),
        });
        Ok(())
    }

    /// Once the follower's join is logged, it becomes this peer's session.
    fn adopt(&mut self) -> Result<(), NetError> {
        let seat = match &self.local {
            Some(Local::Follower(r)) => r.keys().seat_of(&self.key.verifying_key()),
            _ => None,
        };
        let Some(seat) = seat else {
            return Ok(());
        };
        let Some(Local::Follower(replica)) = self.local.take() else {
            return Ok(());
        };
        let seed = match self.seed.take() {
            Some(seed) => seed,
            None => DealerSeed::from_os()?,
        };
        let session = Session::new_with_executor(
            seat,
            self.key.clone(),
            *replica,
            DealerMode::Mental(seed),
            Arc::clone(&self.executor),
        )?;
        self.local = Some(Local::Session(Box::new(session)));
        self.emit(NodeEvent::Joined { seat });
        Ok(())
    }

    /// The host proposes the first due motion: a timeout for a seat past its rejoin
    /// deadline, a kick for a seat whose dealer message was rejected, or a kick for a seat
    /// the dealing waits on past the stall deadline.
    fn propose(&mut self) -> Result<(), NetError> {
        let now = self.clock.now();
        let plugins = Arc::clone(&self.plugins);
        let plugins = refs(&plugins);
        let Role::Host(h) = &mut self.role else {
            return Ok(());
        };
        if h.ballot.is_some() {
            return Ok(());
        }
        if h.cooldown > 0 {
            h.cooldown -= 1;
            return Ok(());
        }
        let Some(Local::Session(s)) = &mut self.local else {
            return Ok(());
        };
        let me = s.seat();
        let mut motion = None;
        for wait in s.rejoin_waits(now) {
            if wait.overdue() {
                if let Ok(m) = s.propose_timeout(wait.seat, now) {
                    motion = Some(Motion::Timeout(m));
                    break;
                }
            }
        }
        let room = s.replica().room();
        h.suspects
            .retain(|&seat| room.seats().contains(seat) && !room.removed().contains(seat));
        if motion.is_none() {
            for seat in h.suspects.clone() {
                if let Ok(m) = s.propose_kick(seat, now, &plugins) {
                    motion = Some(Motion::Kick(m));
                    break;
                }
            }
        }
        if motion.is_none() {
            if let Some(wait) = s.dealer_wait(now).filter(DealerWait::overdue) {
                for seat in wait.seats.iter().filter(|&seat| seat != me) {
                    if let Ok(m) = s.propose_kick(seat, now, &plugins) {
                        motion = Some(Motion::Kick(m));
                        break;
                    }
                }
            }
        }
        match motion {
            Some(motion) => self.start_ballot(motion),
            None => Ok(()),
        }
    }

    /// Asks every other connected voter (not the target) to endorse `motion`: the
    /// subscribers, and during a takeover the peers waiting for it.
    fn start_ballot(&mut self, motion: Motion) -> Result<(), NetError> {
        let (Some(Local::Session(s)), Role::Host(h)) = (&self.local, &self.role) else {
            return Ok(());
        };
        let replica = s.replica();
        let target = motion.target();
        let waiting = h.takeover.as_ref().map(|t| &t.lens);
        let mut asks = Vec::new();
        for seat in replica.voters().iter() {
            if seat == s.seat() || seat == target {
                continue;
            }
            if let Some(key) = replica.keys().get(seat) {
                let peer = peer_id(key)?;
                if h.subscribers.contains(&peer) || waiting.is_some_and(|w| w.contains_key(&peer)) {
                    asks.push((seat, peer));
                }
            }
        }
        info!(
            motion = motion.name(),
            %target,
            asked = asks.len(),
            "asking the voters to endorse a motion"
        );
        let mut waiting = BTreeMap::new();
        for (seat, peer) in asks {
            let token = self.send(peer, Request::Endorse(motion.clone()));
            waiting.insert(token, seat);
        }
        if let Some(h) = self.host_state() {
            h.ballot = Some(Ballot { motion, waiting });
        }
        self.close_ballot()
    }

    /// Sequences the ballot's motion once it has a quorum or every voter answered.
    fn close_ballot(&mut self) -> Result<(), NetError> {
        let (Some(Local::Session(s)), Role::Host(h)) = (&self.local, &mut self.role) else {
            return Ok(());
        };
        let ready = h
            .ballot
            .as_ref()
            .is_some_and(|b| b.waiting.is_empty() || b.motion.has_quorum(s.replica()));
        if !ready {
            return Ok(());
        }
        let Some(ballot) = h.ballot.take() else {
            return Ok(());
        };
        let (name, target) = (ballot.motion.name(), ballot.motion.target());
        if !ballot.motion.has_quorum(s.replica()) {
            h.cooldown = MOTION_COOLDOWN;
            self.emit(NodeEvent::MotionFailed {
                motion: name,
                seat: target,
                reason: "too few voters endorsed it".into(),
            });
        } else if self.sequence_local(ballot.motion.into_input())? {
            info!(motion = name, %target, "motion sequenced");
        } else {
            if let Some(h) = self.host_state() {
                h.cooldown = MOTION_COOLDOWN;
            }
            self.emit(NodeEvent::MotionFailed {
                motion: name,
                seat: target,
                reason: "the room refused it".into(),
            });
        }
        // A takeover goes on whether the stalled host was kicked or not: a host that is
        // still there is disconnected instead.
        if matches!(
            self.takeover_mut(),
            Some(Takeover {
                stage: Stage::Kick,
                ..
            })
        ) {
            self.take_over()?;
        }
        self.settle()
    }
}

/// Logs a node event under the redaction rule (`CONTEXT.md`): peer ids, seats, log
/// positions, input and motion names, and reasons, which rules and checks build from public
/// facts only.
fn log_event(event: &NodeEvent) {
    match event {
        NodeEvent::Listening(addr) => info!(%addr, "listening"),
        NodeEvent::Discovered { peer, addr } => debug!(%peer, %addr, "found on the LAN"),
        NodeEvent::Joined { seat } => info!(%seat, "joined"),
        NodeEvent::SeatLost => warn!("seat freed while away; joining again"),
        NodeEvent::Applied { seq } => trace!(seq, "applied"),
        NodeEvent::Checkpoint { seq } => info!(seq, "checkpoint co-signed"),
        NodeEvent::Rejected { input, reason } => warn!(input, %reason, "input rejected"),
        NodeEvent::PeerLost(peer) => info!(%peer, "peer lost"),
        NodeEvent::HostChanged { peer } => info!(%peer, "host changed"),
        NodeEvent::HostRejected { reason } => {
            warn!(%reason, "the host sequenced an invalid entry; failed over");
        }
        NodeEvent::MotionFailed {
            motion,
            seat,
            reason,
        } => warn!(motion, %seat, %reason, "motion failed"),
        NodeEvent::Removed(r) => warn!(
            seat = %r.seat,
            hand = r.hand,
            was_host = r.was_host,
            reason = removal_kind(&r.reason),
            "this seat was removed"
        ),
        NodeEvent::Stopped(reason) => warn!(%reason, "node stopped"),
    }
}

/// A route's name, for diagnostics.
fn route_name(route: Route) -> &'static str {
    match route {
        Route::Direct => "direct",
        Route::HolePunched => "hole-punched",
        Route::Relayed => "relayed",
    }
}

/// A removal reason's name, for diagnostics.
fn removal_kind(reason: &RemovalReason) -> &'static str {
    match reason {
        RemovalReason::Left => "left",
        RemovalReason::TimedOut { .. } => "timed out",
        RemovalReason::Stalled { .. } => "stalled",
        RemovalReason::Cheated(_) => "cheated",
        RemovalReason::IllegalMove => "illegal move",
    }
}

/// Why each removed seat was removed, from the replica's records and the room's settings.
fn removals(replica: &Replica) -> Vec<Removal> {
    let settings = replica.room().settings();
    replica
        .removals()
        .iter()
        .map(|r| Removal {
            seat: r.seat,
            hand: r.hand,
            was_host: r.was_host,
            reason: match &r.cause {
                RemovalCause::Left => RemovalReason::Left,
                RemovalCause::TimedOut => RemovalReason::TimedOut {
                    after: Duration::from_secs(settings.rejoin_timeout_secs.into()),
                },
                RemovalCause::Kicked(KickReason::Stall) => RemovalReason::Stalled {
                    after: Duration::from_secs(settings.stall_timeout.secs().into()),
                },
                RemovalCause::Kicked(KickReason::BadDealerMessage(env)) => {
                    // The kick was applied, so its evidence is a dealer message.
                    let kind = match RoomInput::from_bytes(&env.payload) {
                        Ok(RoomInput::Dealer { body, .. }) => EvidenceKind::of(&body),
                        _ => EvidenceKind::Unreadable,
                    };
                    RemovalReason::Cheated(kind)
                }
                RemovalCause::Kicked(KickReason::IllegalAction(_)) => RemovalReason::IllegalMove,
            },
        })
        .collect()
}
