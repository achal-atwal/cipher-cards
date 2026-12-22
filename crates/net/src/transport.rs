//! The libp2p side: transports, the network behaviour, session-key peer ids and the swarm
//! task, which only moves messages between libp2p and the node's logic thread.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use cipher_cards_protocol::{SigningKey, VerifyingKey};
use futures::StreamExt;
use libp2p::allow_block_list::{self, BlockedPeers};
use libp2p::core::multiaddr::Protocol;
use libp2p::core::transport::ListenerId;
use libp2p::core::transport::MemoryTransport;
use libp2p::core::upgrade::Version;
use libp2p::core::Transport as _;
use libp2p::request_response::{OutboundRequestId, ResponseChannel};
use libp2p::swarm::behaviour::toggle::Toggle;
use libp2p::swarm::dial_opts::DialOpts;
use libp2p::swarm::{ConnectionId, NetworkBehaviour, SwarmEvent};
use libp2p::{autonat, dcutr, identify, kad, relay, upnp};
use libp2p::{identity, mdns, noise, ping, request_response, tcp, yamux, Multiaddr, PeerId};
use libp2p::{Swarm, SwarmBuilder};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use zeroize::Zeroize;

use crate::wire::{FrameCodec, Request, Response, PROTOCOL};
use crate::{InternetConfig, NetConfig, NetError, RoomCode};

/// The identify protocol version this node announces.
const IDENTIFY_PROTOCOL: &str = "/cipher-cards/id/1";

// The derive matches on events of behaviours that have none (`Infallible`), which newer
// compilers report as unreachable code.
#[allow(unreachable_code)]
mod behaviour {
    use super::*;

    /// Everything a node runs on each connection.
    #[derive(NetworkBehaviour)]
    pub(crate) struct Behaviour {
        /// Refuses connections from removed (kicked, timed-out, departed) seats' keys once
        /// they have had the chance to learn of their removal.
        pub(crate) blocked: allow_block_list::Behaviour<BlockedPeers>,
        /// Heartbeats.
        pub(crate) ping: ping::Behaviour,
        /// The room protocol.
        pub(crate) room: request_response::Behaviour<FrameCodec>,
        /// LAN discovery, if enabled.
        pub(crate) mdns: Toggle<mdns::tokio::Behaviour>,
        /// Relayed connections: reservations on relays, dials through them. Idle unless a
        /// relayed address is listened on or dialed.
        pub(crate) relay: relay::client::Behaviour,
        /// Internet play only: observed addresses and the peers' protocols.
        pub(crate) identify: Toggle<identify::Behaviour>,
        /// Internet play only: whether this node is publicly reachable.
        pub(crate) autonat: Toggle<autonat::Behaviour>,
        /// Internet play only: hole punching over relayed connections.
        pub(crate) dcutr: Toggle<dcutr::Behaviour>,
        /// Internet play with UPnP only: the router forwards the listen port.
        pub(crate) upnp: Toggle<upnp::tokio::Behaviour>,
        /// Internet play only: the DHT (client mode), where hosts announce room codes.
        pub(crate) kad: Toggle<kad::Behaviour<kad::store::MemoryStore>>,
    }
}

pub(crate) use behaviour::{Behaviour, BehaviourEvent};

/// The libp2p peer id of a room session key: peers authenticate connections with the same
/// Ed25519 key that signs their envelopes.
pub fn peer_id(key: &VerifyingKey) -> Result<PeerId, NetError> {
    let public = identity::ed25519::PublicKey::try_from_bytes(key.as_bytes())
        .map_err(|e| NetError::Transport(e.to_string()))?;
    Ok(identity::PublicKey::from(public).to_peer_id())
}

/// The two addresses to dial for a manual `IP:port`: QUIC first, then TCP as the fallback
/// (a node from [`NetConfig::lan`] listens on both at the same port).
pub fn manual_addrs(addr: SocketAddr) -> [Multiaddr; 2] {
    let ip = match addr.ip() {
        std::net::IpAddr::V4(ip) => Protocol::Ip4(ip),
        std::net::IpAddr::V6(ip) => Protocol::Ip6(ip),
    };
    let base = Multiaddr::empty().with(ip);
    [
        base.clone()
            .with(Protocol::Udp(addr.port()))
            .with(Protocol::QuicV1),
        base.with(Protocol::Tcp(addr.port())),
    ]
}

/// The local address of the default route (IPv4 first, then IPv6), the one an invite
/// names first: found by connecting a UDP socket to a documentation address, which sends
/// nothing. `None` without a route.
pub fn default_route_ip() -> Option<IpAddr> {
    let probe = |bind: SocketAddr, to: SocketAddr| {
        let socket = UdpSocket::bind(bind).ok()?;
        socket.connect(to).ok()?;
        let ip = socket.local_addr().ok()?.ip();
        (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
    };
    probe(
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::from(([192, 0, 2, 1], 9)),
    )
    .or_else(|| {
        probe(
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
            SocketAddr::new(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).into(), 9),
        )
    })
}

/// `listen` with every TCP and UDP port 0 replaced by one port free on all of them, so
/// QUIC and TCP share a port and one invite address names both.
pub(crate) fn shared_port(listen: &[Multiaddr]) -> Result<Vec<Multiaddr>, NetError> {
    let zeros: Vec<(IpAddr, bool)> = listen
        .iter()
        .filter_map(|addr| {
            let ip = addr.iter().find_map(|p| match p {
                Protocol::Ip4(v4) => Some(IpAddr::V4(v4)),
                Protocol::Ip6(v6) => Some(IpAddr::V6(v6)),
                _ => None,
            })?;
            addr.iter().find_map(|p| match p {
                Protocol::Tcp(0) => Some((ip, true)),
                Protocol::Udp(0) => Some((ip, false)),
                _ => None,
            })
        })
        .collect();
    let Some(&(ip, _)) = zeros.first() else {
        return Ok(listen.to_vec());
    };
    let free = |port: u16| {
        zeros.iter().all(|&(ip, tcp)| {
            let at = SocketAddr::new(ip, port);
            if tcp {
                TcpListener::bind(at).is_ok()
            } else {
                UdpSocket::bind(at).is_ok()
            }
        })
    };
    let mut port = None;
    for _ in 0..32 {
        let candidate = TcpListener::bind(SocketAddr::new(ip, 0))
            .and_then(|l| l.local_addr())
            .map_err(transport_error)?
            .port();
        if free(candidate) {
            port = Some(candidate);
            break;
        }
    }
    let port = port.ok_or_else(|| NetError::Transport("no port free for QUIC and TCP".into()))?;
    Ok(listen
        .iter()
        .map(|addr| {
            addr.iter()
                .map(|p| match p {
                    Protocol::Tcp(0) => Protocol::Tcp(port),
                    Protocol::Udp(0) => Protocol::Udp(port),
                    other => other,
                })
                .collect()
        })
        .collect())
}

/// The system's DNS resolver settings, or Cloudflare's public resolvers where they cannot
/// be read (Android has no `resolv.conf`), so building a node never fails on DNS. Names
/// are only resolved when dialing a `/dns` or `/dnsaddr` address, which LAN play never
/// does.
fn resolver_config() -> (
    hickory_resolver::config::ResolverConfig,
    hickory_resolver::config::ResolverOpts,
) {
    hickory_resolver::system_conf::read_system_conf().unwrap_or_else(|_| {
        (
            hickory_resolver::config::ResolverConfig::cloudflare(),
            hickory_resolver::config::ResolverOpts::default(),
        )
    })
}

/// A Kademlia DHT client on the public DHT's protocol (`/ipfs/kad/1.0.0`): it looks up and
/// announces room codes but serves no records, since a node behind NAT (or with only a
/// relayed address) would be a poor DHT server.
fn dht_client(me: PeerId) -> kad::Behaviour<kad::store::MemoryStore> {
    let config = kad::Config::new(kad::PROTOCOL_NAME);
    let mut kad = kad::Behaviour::with_config(me, kad::store::MemoryStore::new(me), config);
    kad.set_mode(Some(kad::Mode::Client));
    kad
}

/// Adds the bootstrap nodes (`<addr>/p2p/<id>`) to the DHT's routing table and starts
/// joining the DHT; `false` if there are none to join through (or no DHT).
pub(crate) fn join_dht(swarm: &mut Swarm<Behaviour>, bootstrap: &[Multiaddr]) -> bool {
    let Some(kad) = swarm.behaviour_mut().kad.as_mut() else {
        return false;
    };
    let mut any = false;
    for addr in bootstrap {
        if let Some(Protocol::P2p(peer)) = addr.iter().last() {
            let base: Multiaddr = addr
                .iter()
                .take_while(|p| !matches!(p, Protocol::P2p(_)))
                .collect();
            kad.add_address(&peer, base);
            any = true;
        }
    }
    any && kad.bootstrap().is_ok()
}

fn transport_error(e: impl std::fmt::Display) -> NetError {
    NetError::Transport(e.to_string())
}

/// A swarm with the session key as its identity: QUIC, TCP + Noise + Yamux and the
/// in-process memory transport (`/memory/<n>`, for tests), the room protocol, pings every
/// [`NetConfig::heartbeat`] and, with [`NetConfig::mdns`], mDNS discovery. Connections stay
/// open while idle; heartbeats decide when a peer is gone.
pub(crate) fn build_swarm(
    key: &SigningKey,
    config: &NetConfig,
) -> Result<Swarm<Behaviour>, NetError> {
    let mut secret = key.to_bytes();
    let keypair = identity::Keypair::ed25519_from_bytes(&mut secret).map_err(transport_error);
    secret.zeroize();
    let keypair = keypair?;
    let room_config = request_response::Config::default()
        .with_request_timeout(config.request_timeout)
        .with_max_concurrent_streams(256);
    let ping_config = ping::Config::new()
        .with_interval(config.heartbeat)
        .with_timeout(config.heartbeat_timeout);
    let mdns_enabled = config.mdns;
    let internet = config.internet.clone();
    let resolver = resolver_config();
    let swarm = SwarmBuilder::with_existing_identity(keypair)
        .with_tokio()
        .with_tcp(
            tcp::Config::default().nodelay(true),
            noise::Config::new,
            yamux::Config::default,
        )
        .map_err(transport_error)?
        .with_quic()
        .with_other_transport(|key| {
            let noise = noise::Config::new(key)
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?;
            Ok(MemoryTransport::default()
                .upgrade(Version::V1)
                .authenticate(noise)
                .multiplex(yamux::Config::default()))
        })
        .map_err(transport_error)?
        .with_dns_config(resolver.0, resolver.1)
        .with_relay_client(noise::Config::new, yamux::Config::default)
        .map_err(transport_error)?
        .with_behaviour(|key, relay| {
            let me = key.public().to_peer_id();
            let mdns = if mdns_enabled {
                Some(mdns::tokio::Behaviour::new(mdns::Config::default(), me)?)
            } else {
                None
            };
            let on = internet.is_some();
            let identify = on.then(|| {
                identify::Behaviour::new(identify::Config::new(
                    IDENTIFY_PROTOCOL.into(),
                    key.public(),
                ))
            });
            let upnp = internet
                .as_ref()
                .is_some_and(|i| i.upnp)
                .then(upnp::tokio::Behaviour::default);
            Ok(Behaviour {
                blocked: allow_block_list::Behaviour::default(),
                ping: ping::Behaviour::new(ping_config),
                room: request_response::Behaviour::new(
                    [(PROTOCOL, request_response::ProtocolSupport::Full)],
                    room_config,
                ),
                mdns: Toggle::from(mdns),
                relay,
                identify: Toggle::from(identify),
                autonat: Toggle::from(
                    on.then(|| autonat::Behaviour::new(me, autonat::Config::default())),
                ),
                dcutr: Toggle::from(on.then(|| dcutr::Behaviour::new(me))),
                upnp: Toggle::from(upnp),
                kad: Toggle::from(on.then(|| dht_client(me))),
            })
        })
        .map_err(transport_error)?
        .with_swarm_config(|c| {
            c.with_idle_connection_timeout(Duration::from_secs(u64::from(u32::MAX)))
        })
        .build();
    Ok(swarm)
}

/// What the swarm task reports to the logic thread.
pub(crate) enum SwarmInput {
    /// A listen address, or an external one confirmed by AutoNAT or UPnP: advertised to
    /// peers.
    Listening(Multiaddr),
    /// A listen or external address that is gone (a relay reservation lost, a mapping
    /// expired).
    Expired(Multiaddr),
    Discovered(PeerId, Multiaddr),
    Connected {
        peer: PeerId,
        connection: ConnectionId,
        /// Through a relay.
        relayed: bool,
    },
    /// A connection closed; `remaining` connections to `peer` are still open.
    Disconnected {
        peer: PeerId,
        connection: ConnectionId,
        remaining: u32,
    },
    DialFailed(ConnectionId),
    /// Hole punching (DCUtR) made this direct connection from a relayed one.
    HolePunched(ConnectionId),
    /// An inbound request; answer it with [`SwarmAction::Respond`] and the same token.
    Request {
        peer: PeerId,
        token: u64,
        request: Request,
    },
    /// The answer to the [`SwarmAction::Send`] with this token.
    Response {
        peer: PeerId,
        token: u64,
        response: Response,
    },
    /// The [`SwarmAction::Send`] with this token failed; `invalid` if a frame was refused
    /// (over the cap or undecodable), which a retry would repeat.
    Failure {
        token: u64,
        invalid: bool,
    },
}

/// What the logic thread asks the swarm task to do.
pub(crate) enum SwarmAction {
    /// Sends a request, dialing the peer at `addrs` (and any address the swarm knows) if
    /// it is not connected.
    Send {
        peer: PeerId,
        token: u64,
        request: Request,
        addrs: Vec<Multiaddr>,
    },
    /// Answers an inbound request; with `close`, the peer is disconnected once the answer
    /// is sent.
    Respond {
        token: u64,
        response: Response,
        close: bool,
    },
    Dial(DialOpts),
    Disconnect(PeerId),
    Close(ConnectionId),
    /// Closes the peer's connections and refuses new ones.
    Block(PeerId),
    /// Accepts the peer's connections again.
    Unblock(PeerId),
    /// Announces this room code on the DHT as hosted here (`None`: stop announcing).
    Announce(Option<RoomCode>),
}

fn invalid_data(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::InvalidData
}

/// The relayed listen address on `relay`: its address with `/p2p-circuit` appended.
pub(crate) fn circuit_addr(relay: &Multiaddr) -> Multiaddr {
    relay.clone().with(Protocol::P2pCircuit)
}

/// Whether `addr` goes through a relay.
pub(crate) fn is_relayed(addr: &Multiaddr) -> bool {
    addr.iter().any(|p| matches!(p, Protocol::P2pCircuit))
}

/// Reservations on relays: the configured ones, listened on at start and again every
/// [`InternetConfig::RELAY_RETRY`] while one is closed (the relay unreachable, the
/// reservation refused or lost), and with `auto_relay` up to
/// [`InternetConfig::AUTO_RELAYS`] met on the DHT, dropped when their reservation closes.
struct Relays {
    addrs: Vec<Multiaddr>,
    /// The configured relays' count: entries after them are auto relays.
    configured: usize,
    auto: bool,
    listeners: HashMap<ListenerId, usize>,
    down: BTreeSet<usize>,
}

impl Relays {
    fn new(config: Option<&InternetConfig>) -> Self {
        let addrs = config.map(|c| c.relays.clone()).unwrap_or_default();
        Relays {
            configured: addrs.len(),
            down: (0..addrs.len()).collect(),
            addrs,
            auto: config.is_some_and(|c| c.auto_relay),
            listeners: HashMap::new(),
        }
    }

    fn listen(&mut self, swarm: &mut Swarm<Behaviour>) {
        for i in std::mem::take(&mut self.down) {
            match swarm.listen_on(circuit_addr(&self.addrs[i])) {
                Ok(id) => {
                    debug!(relay = %self.addrs[i], "reserving on a relay");
                    self.listeners.insert(id, i);
                }
                Err(e) => {
                    warn!(relay = %self.addrs[i], error = %e, "cannot reserve on a relay");
                    self.down.insert(i);
                }
            }
        }
    }

    fn closed(&mut self, listener: ListenerId) {
        if let Some(i) = self.listeners.remove(&listener) {
            info!(relay = %self.addrs[i], "relay reservation closed");
            if i < self.configured {
                self.down.insert(i);
            }
        }
    }

    /// A peer offering the relay protocol, reached at `addr`: reserved on if auto relays
    /// are on and there is room for one more.
    fn met(&mut self, swarm: &mut Swarm<Behaviour>, peer: PeerId, addr: &Multiaddr) {
        let auto_live = self
            .listeners
            .values()
            .filter(|&&i| i >= self.configured)
            .count();
        let known = self
            .addrs
            .iter()
            .any(|a| a.iter().last() == Some(Protocol::P2p(peer)));
        if !self.auto || known || auto_live >= InternetConfig::AUTO_RELAYS || is_relayed(addr) {
            return;
        }
        let base: Multiaddr = addr
            .iter()
            .take_while(|p| !matches!(p, Protocol::P2p(_)))
            .collect();
        let relay = base.with(Protocol::P2p(peer));
        if let Ok(id) = swarm.listen_on(circuit_addr(&relay)) {
            debug!(%relay, "reserving on a relay found on the DHT");
            self.listeners.insert(id, self.addrs.len());
            self.addrs.push(relay);
        }
    }
}

/// The host's room code on the DHT: announced once the node has an external address (a
/// provider record carries those, so one without would name nobody to dial), again when
/// they change, and again on the retry tick after a failed announcement.
#[derive(Default)]
struct Announce {
    key: Option<kad::RecordKey>,
    due: bool,
}

impl Announce {
    fn set(&mut self, swarm: &mut Swarm<Behaviour>, code: Option<RoomCode>) {
        let key = code.map(|c| kad::RecordKey::new(&c.dht_key()));
        if let (Some(old), Some(kad)) = (&self.key, swarm.behaviour_mut().kad.as_mut()) {
            if Some(old) != key.as_ref() {
                kad.stop_providing(old);
            }
        }
        self.due = key.is_some();
        self.key = key;
        self.run(swarm);
    }

    fn run(&mut self, swarm: &mut Swarm<Behaviour>) {
        if !self.due || swarm.external_addresses().next().is_none() {
            return;
        }
        let (Some(key), Some(kad)) = (&self.key, swarm.behaviour_mut().kad.as_mut()) else {
            return;
        };
        self.due = kad.start_providing(key.clone()).is_err();
        if self.due {
            warn!("cannot announce the room code on the DHT; retrying");
        } else {
            debug!("announcing the room code on the DHT");
        }
    }
}

/// Runs `swarm` until the logic thread drops its action sender or stops listening. Pings
/// and streams are served here, never waiting on the logic thread's proof checks.
pub(crate) async fn run_swarm(
    mut swarm: Swarm<Behaviour>,
    internet: Option<InternetConfig>,
    inputs: std_mpsc::Sender<crate::driver::Input>,
    mut actions: mpsc::UnboundedReceiver<SwarmAction>,
) {
    let mut outbound: HashMap<OutboundRequestId, u64> = HashMap::new();
    let mut inbound: BTreeMap<u64, (PeerId, ResponseChannel<Response>)> = BTreeMap::new();
    let mut next_inbound = 0u64;
    let mut close_after: BTreeSet<PeerId> = BTreeSet::new();
    let mut relays = Relays::new(internet.as_ref());
    relays.listen(&mut swarm);
    if let Some(internet) = &internet {
        info!(
            relays = internet.relays.len(),
            bootstrap = internet.bootstrap.len(),
            upnp = internet.upnp,
            "internet play on"
        );
        join_dht(&mut swarm, &internet.bootstrap);
    }
    let mut announce = Announce::default();
    // The address each connection this node dialed reached, for reserving on a relay met
    // through it.
    let mut dialed: HashMap<ConnectionId, Multiaddr> = HashMap::new();
    let mut retry = tokio::time::interval(InternetConfig::RELAY_RETRY);
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let input = tokio::select! {
            _ = retry.tick(), if !relays.down.is_empty() || announce.due => {
                relays.listen(&mut swarm);
                announce.run(&mut swarm);
                None
            }
            event = swarm.select_next_some() => match event {
                SwarmEvent::NewListenAddr { address, .. } => Some(SwarmInput::Listening(address)),
                SwarmEvent::ExternalAddrConfirmed { address } => {
                    info!(%address, "external address confirmed");
                    announce.due |= announce.key.is_some();
                    announce.run(&mut swarm);
                    Some(SwarmInput::Listening(address))
                }
                SwarmEvent::ExpiredListenAddr { address, .. }
                | SwarmEvent::ExternalAddrExpired { address } => {
                    info!(%address, "address expired");
                    Some(SwarmInput::Expired(address))
                }
                SwarmEvent::ListenerClosed { listener_id, .. } => {
                    relays.closed(listener_id);
                    None
                }
                SwarmEvent::ConnectionEstablished { peer_id, connection_id, endpoint, .. } => {
                    if let libp2p::core::ConnectedPoint::Dialer { address, .. } = &endpoint {
                        dialed.insert(connection_id, address.clone());
                    }
                    Some(SwarmInput::Connected {
                        peer: peer_id,
                        connection: connection_id,
                        relayed: endpoint.is_relayed(),
                    })
                }
                SwarmEvent::ConnectionClosed { peer_id, connection_id, num_established, .. } => {
                    if num_established == 0 {
                        close_after.remove(&peer_id);
                    }
                    dialed.remove(&connection_id);
                    Some(SwarmInput::Disconnected {
                        peer: peer_id,
                        connection: connection_id,
                        remaining: num_established,
                    })
                }
                SwarmEvent::OutgoingConnectionError { connection_id, peer_id, error } => {
                    debug!(peer = ?peer_id, %error, "dial failed");
                    Some(SwarmInput::DialFailed(connection_id))
                }
                SwarmEvent::Behaviour(BehaviourEvent::Ping(ping::Event {
                    connection,
                    peer,
                    result: Err(error),
                    ..
                })) => {
                    info!(%peer, %error, "heartbeat failed; closing the connection");
                    swarm.close_connection(connection);
                    None
                }
                SwarmEvent::Behaviour(BehaviourEvent::Dcutr(dcutr::Event {
                    result: Ok(connection),
                    ..
                })) => Some(SwarmInput::HolePunched(connection)),
                SwarmEvent::Behaviour(BehaviourEvent::Dcutr(dcutr::Event {
                    remote_peer_id,
                    result: Err(error),
                })) => {
                    debug!(peer = %remote_peer_id, %error, "hole punching failed");
                    None
                }
                SwarmEvent::Behaviour(BehaviourEvent::Identify(identify::Event::Received {
                    peer_id,
                    info,
                    connection_id,
                })) => {
                    if info.protocols.contains(&relay::HOP_PROTOCOL_NAME) {
                        if let Some(addr) = dialed.get(&connection_id).cloned() {
                            relays.met(&mut swarm, peer_id, &addr);
                        }
                    }
                    None
                }
                SwarmEvent::Behaviour(BehaviourEvent::Kad(kad::Event::OutboundQueryProgressed {
                    result: kad::QueryResult::StartProviding(Err(error)),
                    ..
                })) => {
                    warn!(%error, "room code announcement failed; retrying");
                    announce.due |= announce.key.is_some();
                    None
                }
                SwarmEvent::Behaviour(BehaviourEvent::Mdns(mdns::Event::Discovered(found))) => {
                    for (peer, addr) in found {
                        if inputs.send(crate::driver::Input::Swarm(SwarmInput::Discovered(peer, addr))).is_err() {
                            return;
                        }
                    }
                    None
                }
                SwarmEvent::Behaviour(BehaviourEvent::Room(event)) => match event {
                    request_response::Event::Message { peer, message, .. } => match message {
                        request_response::Message::Request { request, channel, .. } => {
                            let token = next_inbound;
                            next_inbound += 1;
                            inbound.insert(token, (peer, channel));
                            Some(SwarmInput::Request { peer, token, request })
                        }
                        request_response::Message::Response { request_id, response } => {
                            outbound.remove(&request_id).map(|token| SwarmInput::Response {
                                peer,
                                token,
                                response,
                            })
                        }
                    },
                    request_response::Event::OutboundFailure { peer, request_id, error, .. } => {
                        let invalid = matches!(&error, request_response::OutboundFailure::Io(e) if invalid_data(e));
                        debug!(%peer, %error, invalid, "request failed");
                        outbound
                            .remove(&request_id)
                            .map(|token| SwarmInput::Failure { token, invalid })
                    }
                    request_response::Event::InboundFailure { peer, error, .. } => {
                        // An oversized or undecodable frame: the peer does not speak the protocol.
                        let invalid = matches!(&error, request_response::InboundFailure::Io(e) if invalid_data(e));
                        debug!(%peer, %error, invalid, "answering a request failed");
                        if invalid || close_after.remove(&peer) {
                            let _ = swarm.disconnect_peer_id(peer);
                        }
                        None
                    }
                    request_response::Event::ResponseSent { peer, .. } => {
                        if close_after.remove(&peer) {
                            let _ = swarm.disconnect_peer_id(peer);
                        }
                        None
                    }
                },
                _ => None,
            },
            action = actions.recv() => {
                match action {
                    Some(action) => apply(&mut swarm, action, &mut outbound, &mut inbound, &mut close_after, &mut announce, &inputs),
                    None => return,
                }
                None
            }
        };
        if let Some(input) = input {
            if inputs.send(crate::driver::Input::Swarm(input)).is_err() {
                return;
            }
        }
    }
}

fn apply(
    swarm: &mut Swarm<Behaviour>,
    action: SwarmAction,
    outbound: &mut HashMap<OutboundRequestId, u64>,
    inbound: &mut BTreeMap<u64, (PeerId, ResponseChannel<Response>)>,
    close_after: &mut BTreeSet<PeerId>,
    announce: &mut Announce,
    inputs: &std_mpsc::Sender<crate::driver::Input>,
) {
    match action {
        SwarmAction::Send {
            peer,
            token,
            request,
            addrs,
        } => {
            let id = swarm
                .behaviour_mut()
                .room
                .send_request_with_addresses(&peer, request, addrs);
            outbound.insert(id, token);
        }
        SwarmAction::Respond {
            token,
            response,
            close,
        } => {
            if let Some((peer, channel)) = inbound.remove(&token) {
                let sent = swarm.behaviour_mut().room.send_response(channel, response);
                if close {
                    if sent.is_ok() {
                        close_after.insert(peer);
                    } else {
                        let _ = swarm.disconnect_peer_id(peer);
                    }
                }
            }
        }
        SwarmAction::Dial(opts) => {
            let connection = opts.connection_id();
            if swarm.dial(opts).is_err() {
                let failed = SwarmInput::DialFailed(connection);
                let _ = inputs.send(crate::driver::Input::Swarm(failed));
            }
        }
        SwarmAction::Disconnect(peer) => {
            let _ = swarm.disconnect_peer_id(peer);
        }
        SwarmAction::Close(connection) => {
            swarm.close_connection(connection);
        }
        SwarmAction::Block(peer) => {
            swarm.behaviour_mut().blocked.block_peer(peer);
        }
        SwarmAction::Unblock(peer) => {
            swarm.behaviour_mut().blocked.unblock_peer(peer);
        }
        SwarmAction::Announce(code) => announce.set(swarm, code),
    }
}

#[cfg(test)]
mod tests {
    use cipher_cards_protocol::testing::test_key;

    use super::*;

    #[test]
    fn the_peer_id_is_the_session_key() {
        let key = test_key(3);
        let mut secret = key.to_bytes();
        let keypair = identity::Keypair::ed25519_from_bytes(&mut secret).unwrap();
        assert_eq!(
            peer_id(&key.verifying_key()).unwrap(),
            keypair.public().to_peer_id()
        );
        assert_ne!(
            peer_id(&test_key(4).verifying_key()).unwrap(),
            keypair.public().to_peer_id()
        );
    }

    #[test]
    fn a_manual_address_dials_quic_then_tcp() {
        let [quic, tcp] = manual_addrs("192.168.1.20:4100".parse().unwrap());
        assert_eq!(quic.to_string(), "/ip4/192.168.1.20/udp/4100/quic-v1");
        assert_eq!(tcp.to_string(), "/ip4/192.168.1.20/tcp/4100");
        let [quic, _] = manual_addrs("[::1]:9".parse().unwrap());
        assert_eq!(quic.to_string(), "/ip6/::1/udp/9/quic-v1");
    }

    #[test]
    fn port_zero_becomes_one_port_for_quic_and_tcp() {
        let listen = manual_addrs("127.0.0.1:0".parse().unwrap());
        let shared = shared_port(&listen).unwrap();
        let port = shared[1].iter().find_map(|p| match p {
            Protocol::Tcp(n) => Some(n),
            _ => None,
        });
        let port = port.unwrap();
        assert_ne!(port, 0);
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        assert_eq!(shared, manual_addrs(addr));
        // Fixed ports and other transports are left alone.
        let fixed = [manual_addrs("127.0.0.1:4100".parse().unwrap())[0].clone()];
        assert_eq!(shared_port(&fixed).unwrap(), fixed);
        let memory = [Multiaddr::empty().with(Protocol::Memory(0))];
        assert_eq!(shared_port(&memory).unwrap(), memory);
    }
}
