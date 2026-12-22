//! A self-hostable relay for CipherCards internet play (M6): a libp2p circuit relay (v2)
//! server with limits sized for a card game, a Kademlia DHT server for room codes, and
//! identify, AutoNAT and ping, so players' nodes behind NAT can reserve on it, find each
//! other by room code and learn their observed addresses for hole punching.
//!
//! The relay never sees a game: it forwards encrypted, authenticated libp2p streams
//! between peers (Noise end to end) and stores the DHT's provider records (a room code
//! key and the host's peer id and addresses). It needs a public address of its own,
//! which it names in every reservation it grants.

use std::fs;
use std::io::{self, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context as _};
use futures::StreamExt;
use libp2p::identity::Keypair;
use libp2p::multiaddr::Protocol;
use libp2p::swarm::SwarmEvent;
use libp2p::{
    autonat, identify, kad, noise, ping, relay, tcp, yamux, Multiaddr, PeerId, Swarm, SwarmBuilder,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// The identify protocol version the relay announces (the one `cipher-cards-net` nodes use).
pub const IDENTIFY_PROTOCOL: &str = "/cipher-cards/id/1";

/// The port the relay listens on by default, over TCP and QUIC.
pub const DEFAULT_PORT: u16 = 4001;

/// How many relay events wait for the reader before newer ones are dropped.
const EVENT_QUEUE: usize = 256;

/// What the relay serves, sized for card games rather than for public relays' limits
/// (about 2 minutes and 128 KiB per circuit), which cut a room off mid-game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Peers that may hold a reservation (a relayed address) at once.
    pub max_reservations: usize,
    /// Relayed connections open at once, over all peers.
    pub max_circuits: usize,
    /// Relayed connections one peer may open at once.
    pub max_circuits_per_peer: usize,
    /// How long one relayed connection may stay open.
    pub max_circuit_duration: Duration,
    /// How many bytes one relayed connection may carry, both ways together.
    pub max_circuit_bytes: u64,
}

impl Limits {
    /// 128 reservations (every voter of several rooms keeps one), 64 circuits (two full
    /// rooms of 32 relayed peers), 8 per peer, each open up to 12 hours and up to 4 GiB
    /// (a 52-card shuffle message is about 1 MiB and the host forwards each to every
    /// peer, so a long evening of a 10-player game fits).
    pub const GAME: Limits = Limits {
        max_reservations: 128,
        max_circuits: 64,
        max_circuits_per_peer: 8,
        max_circuit_duration: Duration::from_secs(12 * 60 * 60),
        max_circuit_bytes: 4 << 30,
    };

    /// The relay server's config: these limits, libp2p's defaults otherwise (reservations
    /// last an hour and are renewed; per-peer and per-IP rate limits on new reservations
    /// and circuits).
    fn relay_config(&self) -> relay::Config {
        relay::Config {
            max_reservations: self.max_reservations,
            max_circuits: self.max_circuits,
            max_circuits_per_peer: self.max_circuits_per_peer,
            max_circuit_duration: self.max_circuit_duration,
            max_circuit_bytes: self.max_circuit_bytes,
            ..relay::Config::default()
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::GAME
    }
}

/// Where the relay listens and how it is reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Local addresses to listen on.
    pub listen: Vec<Multiaddr>,
    /// The relay's public addresses (without `/p2p`), named in every reservation, so
    /// they must be reachable from the internet (the public IP, or a DNS name, and a
    /// forwarded port).
    pub external: Vec<Multiaddr>,
    /// What the relay serves.
    pub limits: Limits,
}

impl Settings {
    /// Listens on `port` over TCP and QUIC on every IPv4 interface (and IPv6 too when a
    /// public IP is IPv6), reachable at each of `public_ips` on that port.
    pub fn new(port: u16, public_ips: &[IpAddr]) -> Self {
        let mut listen = addrs_at(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port).to_vec();
        if public_ips.iter().any(IpAddr::is_ipv6) {
            listen.extend(addrs_at(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port));
        }
        let external = public_ips
            .iter()
            .flat_map(|ip| addrs_at(*ip, port))
            .collect();
        Self {
            listen,
            external,
            limits: Limits::GAME,
        }
    }

    /// Also reachable at `addrs` (for example `/dns4/relay.example.com/tcp/4001`).
    pub fn with_external(mut self, addrs: impl IntoIterator<Item = Multiaddr>) -> Self {
        self.external.extend(addrs);
        self
    }

    /// With these limits.
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }
}

/// The TCP and QUIC addresses at `ip` and `port`.
pub fn addrs_at(ip: IpAddr, port: u16) -> [Multiaddr; 2] {
    let ip = Multiaddr::empty().with(match ip {
        IpAddr::V4(ip) => Protocol::Ip4(ip),
        IpAddr::V6(ip) => Protocol::Ip6(ip),
    });
    [
        ip.clone().with(Protocol::Tcp(port)),
        ip.with(Protocol::Udp(port)).with(Protocol::QuicV1),
    ]
}

/// Reads the relay's identity from `path`, or makes a new one and saves it there (only
/// the owner may read it, on Unix). Players configure the relay by an address that ends
/// in its peer id, so the identity must outlive restarts. Returns whether it was new.
pub fn load_or_create_key(path: &Path) -> anyhow::Result<(Keypair, bool)> {
    match fs::read(path) {
        Ok(bytes) => {
            let key = Keypair::from_protobuf_encoding(&bytes)
                .with_context(|| format!("{} is not a relay key file", path.display()))?;
            Ok((key, false))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let key = Keypair::generate_ed25519();
            let bytes = key
                .to_protobuf_encoding()
                .context("encoding the new relay key")?;
            let mut file = new_private_file(path)
                .with_context(|| format!("creating the key file {}", path.display()))?;
            file.write_all(&bytes)
                .and_then(|()| file.sync_all())
                .with_context(|| format!("writing the key file {}", path.display()))?;
            Ok((key, true))
        }
        Err(e) => Err(e).with_context(|| format!("reading the key file {}", path.display())),
    }
}

/// Creates `path`, refusing to replace a file, readable only by its owner on Unix.
fn new_private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Something the relay did, for its log. Peer ids and addresses are public; the relay
/// sees nothing else of a room.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RelayEvent {
    /// Listening on a local address.
    Listening(Multiaddr),
    /// A peer holds a reservation (a relayed address) now, or renewed it.
    Reserved {
        /// The peer.
        peer: PeerId,
        /// Whether it renewed one it held.
        renewed: bool,
    },
    /// A reservation was refused (limits or rate limits).
    ReservationDenied {
        /// The peer.
        peer: PeerId,
    },
    /// A peer's reservation ran out without renewal.
    ReservationEnded {
        /// The peer.
        peer: PeerId,
    },
    /// A relayed connection opened.
    CircuitOpened {
        /// The peer that asked for it.
        src: PeerId,
        /// The peer it reaches.
        dst: PeerId,
    },
    /// A relayed connection was refused (limits, rate limits, or no reservation).
    CircuitDenied {
        /// The peer that asked for it.
        src: PeerId,
        /// The peer it was to reach.
        dst: PeerId,
    },
    /// A relayed connection closed (its limits, or either side).
    CircuitClosed {
        /// The peer that asked for it.
        src: PeerId,
        /// The peer it reached.
        dst: PeerId,
    },
}

// The derive's match on `ping`'s events trips newer compilers' unreachable-code lint.
#[allow(unreachable_code)]
mod behaviour {
    use super::*;

    /// The relay's libp2p behaviours.
    #[derive(libp2p::swarm::NetworkBehaviour)]
    pub(super) struct Behaviour {
        pub(super) relay: relay::Behaviour,
        pub(super) kad: kad::Behaviour<kad::store::MemoryStore>,
        pub(super) identify: identify::Behaviour,
        pub(super) autonat: autonat::Behaviour,
        pub(super) ping: ping::Behaviour,
    }
}
use behaviour::{Behaviour, BehaviourEvent};

/// A running relay. It serves until [`Relay::shutdown`] or until the runtime stops.
pub struct Relay {
    peer_id: PeerId,
    addrs: Vec<Multiaddr>,
    events: mpsc::Receiver<RelayEvent>,
    task: JoinHandle<()>,
}

impl Relay {
    /// Starts a relay with identity `key` on the current tokio runtime. Fails if it has no
    /// public address (a relay cannot grant a reservation without one) or cannot listen on
    /// any of its listen addresses.
    pub async fn start(key: Keypair, settings: Settings) -> anyhow::Result<Relay> {
        if settings.external.is_empty() {
            bail!("the relay needs its public address: give its public IP or DNS name");
        }
        let peer_id = key.public().to_peer_id();
        let mut swarm = build_swarm(key, &settings.limits)?;
        let mut listening = 0;
        let mut failures = Vec::new();
        for addr in &settings.listen {
            match swarm.listen_on(addr.clone()) {
                Ok(_) => listening += 1,
                Err(e) => failures.push(format!("{addr}: {e}")),
            }
        }
        if listening == 0 {
            bail!("the relay could not listen: {}", failures.join("; "));
        }
        for addr in &settings.external {
            swarm.add_external_address(addr.clone());
        }
        let addrs = settings
            .external
            .iter()
            .map(|a| a.clone().with(Protocol::P2p(peer_id)))
            .collect();
        let (events_tx, events) = mpsc::channel(EVENT_QUEUE);
        let task = tokio::spawn(serve(swarm, events_tx));
        Ok(Relay {
            peer_id,
            addrs,
            events,
            task,
        })
    }

    /// The relay's peer id.
    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    /// The relay's public addresses with its peer id: what players configure as their
    /// relay and DHT bootstrap node.
    pub fn addrs(&self) -> &[Multiaddr] {
        &self.addrs
    }

    /// The next thing the relay did (`None` once it stopped). Events that are not read
    /// in time are dropped, never the relay's work.
    pub async fn next_event(&mut self) -> Option<RelayEvent> {
        self.events.recv().await
    }

    /// Stops the relay, closing every connection.
    pub async fn shutdown(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

fn build_swarm(key: Keypair, limits: &Limits) -> anyhow::Result<Swarm<Behaviour>> {
    let swarm = SwarmBuilder::with_existing_identity(key)
        .with_tokio()
        .with_tcp(
            tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )
        .context("the TCP transport")?
        .with_quic()
        .with_behaviour(|key| {
            let id = key.public().to_peer_id();
            let mut kad = kad::Behaviour::with_config(
                id,
                kad::store::MemoryStore::new(id),
                kad::Config::new(kad::PROTOCOL_NAME),
            );
            // Serve records from the start: the relay is publicly reachable by design.
            kad.set_mode(Some(kad::Mode::Server));
            Behaviour {
                relay: relay::Behaviour::new(id, limits.relay_config()),
                kad,
                identify: identify::Behaviour::new(identify::Config::new(
                    IDENTIFY_PROTOCOL.into(),
                    key.public(),
                )),
                autonat: autonat::Behaviour::new(id, autonat::Config::default()),
                ping: ping::Behaviour::default(),
            }
        })
        .context("the relay's behaviours")?
        .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(60)))
        .build();
    Ok(swarm)
}

async fn serve(mut swarm: Swarm<Behaviour>, events: mpsc::Sender<RelayEvent>) {
    loop {
        let event = match swarm.select_next_some().await {
            SwarmEvent::NewListenAddr { address, .. } => Some(RelayEvent::Listening(address)),
            SwarmEvent::Behaviour(BehaviourEvent::Relay(event)) => relay_event(event),
            SwarmEvent::Behaviour(BehaviourEvent::Kad(kad::Event::InboundRequest { request })) => {
                tracing::debug!(request = dht_request(&request), "DHT request");
                None
            }
            SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                tracing::debug!(peer = %peer_id, "connected");
                None
            }
            SwarmEvent::ConnectionClosed {
                peer_id,
                num_established: 0,
                ..
            } => {
                tracing::debug!(peer = %peer_id, "disconnected");
                None
            }
            _ => None,
        };
        if let Some(event) = event {
            log_event(&event);
            // A full queue drops the event; the relay keeps serving.
            let _ = events.try_send(event);
        }
    }
}

/// Logs a relay event: peer ids and addresses only, which are public.
fn log_event(event: &RelayEvent) {
    match event {
        RelayEvent::Listening(addr) => tracing::info!(%addr, "listening"),
        RelayEvent::Reserved { peer, renewed } => tracing::info!(%peer, renewed, "reserved"),
        RelayEvent::ReservationDenied { peer } => tracing::warn!(%peer, "reservation refused"),
        RelayEvent::ReservationEnded { peer } => tracing::info!(%peer, "reservation ended"),
        RelayEvent::CircuitOpened { src, dst } => tracing::info!(%src, %dst, "circuit opened"),
        RelayEvent::CircuitDenied { src, dst } => tracing::warn!(%src, %dst, "circuit refused"),
        RelayEvent::CircuitClosed { src, dst } => tracing::info!(%src, %dst, "circuit closed"),
    }
}

/// A DHT request's kind (never its key or records).
fn dht_request(request: &kad::InboundRequest) -> &'static str {
    match request {
        kad::InboundRequest::FindNode { .. } => "find node",
        kad::InboundRequest::GetProvider { .. } => "get providers",
        kad::InboundRequest::AddProvider { .. } => "add provider",
        kad::InboundRequest::GetRecord { .. } => "get record",
        kad::InboundRequest::PutRecord { .. } => "put record",
    }
}

/// Appends the relay's events (and libp2p's) passing `rust_log` (the `RUST_LOG` value;
/// `info` if unset or empty) to `path`, created if missing, as plain text. Logging is off
/// unless this is called (`--log <file>`).
pub fn log_to_file(path: &Path, rust_log: Option<&str>) -> anyhow::Result<()> {
    let filter = log_filter(rust_log)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening the log file {}", path.display()))?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::sync::Mutex::new(file))
        .try_init()
        .map_err(|_| anyhow::anyhow!("logging is already on"))
}

/// The log filter for `rust_log` (`info` if unset or empty).
fn log_filter(rust_log: Option<&str>) -> anyhow::Result<tracing_subscriber::EnvFilter> {
    let directives = rust_log
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("info");
    tracing_subscriber::EnvFilter::try_new(directives).context("RUST_LOG is not a log filter")
}

fn relay_event(event: relay::Event) -> Option<RelayEvent> {
    Some(match event {
        relay::Event::ReservationReqAccepted {
            src_peer_id,
            renewed,
        } => RelayEvent::Reserved {
            peer: src_peer_id,
            renewed,
        },
        relay::Event::ReservationReqDenied { src_peer_id, .. } => {
            RelayEvent::ReservationDenied { peer: src_peer_id }
        }
        relay::Event::ReservationTimedOut { src_peer_id } => {
            RelayEvent::ReservationEnded { peer: src_peer_id }
        }
        relay::Event::CircuitReqAccepted {
            src_peer_id,
            dst_peer_id,
        } => RelayEvent::CircuitOpened {
            src: src_peer_id,
            dst: dst_peer_id,
        },
        relay::Event::CircuitReqDenied {
            src_peer_id,
            dst_peer_id,
            ..
        } => RelayEvent::CircuitDenied {
            src: src_peer_id,
            dst: dst_peer_id,
        },
        relay::Event::CircuitClosed {
            src_peer_id,
            dst_peer_id,
            ..
        } => RelayEvent::CircuitClosed {
            src: src_peer_id,
            dst: dst_peer_id,
        },
        _ => return None,
    })
}
