//! libp2p networking for CipherCards rooms.
//!
//! A [`Node`] runs one peer of one room: a libp2p swarm (QUIC, TCP + Noise + Yamux, and
//! the in-process memory transport for tests; optional mDNS LAN discovery) on a tokio
//! task, and the peer's synchronous [`Session`](cipher_cards_session::Session) on a thread of
//! its own, so checking a shuffle proof never holds up heartbeats. Its libp2p identity is
//! the room session key.
//!
//! - The room creator's node is the **host** and the room's sequencer: peers submit signed
//!   envelopes to it, its session verifies and applies each, and it rebroadcasts the
//!   accepted ones in log order to every subscribed peer (a star around the host).
//! - A joining node dials the host (an address list tried in order: QUIC, then TCP for a
//!   manual `IP:port`, see [`manual_addrs`]), checks the room it answers for, fetches and
//!   replays the log in frame-sized chunks, checks that the host holds the room's host
//!   seat by it, then sequences its `Join`. A peer that loses the host redials it,
//!   resyncs from the log and sends `Reconnect`.
//! - Peers tell the host their listen addresses and the host shares the address book.
//!   When the host stays lost (or stalls the dealing), the next seat in seat order takes
//!   over: it catches up from the longest valid log among the voters, kicks the stalled
//!   host or disconnects the lost one, and collects a majority's co-signed `HostHandover`;
//!   the peers follow it ([`NodeEvent::HostChanged`]). A host that returns to find its
//!   peers gone looks for the new host and steps down.
//! - Heartbeats (libp2p ping) close a connection that stops answering. When a seated
//!   peer's last connection closes, the host sequences its `Disconnect`. Every node feeds
//!   its [`Clock`] to its session on every tick, and the host proposes a co-signed
//!   timeout or kick once its session finds one due, asking the other voters to endorse
//!   it over the wire ([`wire::Request::Endorse`]).
//! - Removed seats (kicked, timed out, departed) are banned: a removed peer may still read
//!   the log for a short grace, so it learns of its removal ([`NodeEvent::Removed`]), and
//!   is then blocked, which closes its connections and refuses new ones.
//! - A room holds at most its
//!   [`connection_limit`](cipher_cards_core::RoomSettings::connection_limit) of peers, the
//!   host included; the host keeps a place for every player and refuses the rest
//!   ([`NetError::RoomFull`]).
//! - [`Node::spectate`] follows a room without a seat; a [`Browser`] asks hosts found by
//!   mDNS or at an address to describe their room ([`wire::RoomInfo`]).
//! - An [`Invite`] code names the room (a prefix of its id) and one or two of its host's
//!   addresses with a checksum; [`Node::invite`] makes one and [`Node::join_invite`]
//!   joins by one (FR-2).
//! - Players join under a display name ([`DisplayName`](cipher_cards_core::DisplayName),
//!   FR-3), carried in their signed `Join` (the creator's in the room genesis); the room
//!   numbers equal names ([`Snapshot::names`]).
//! - At every hand end the voters co-sign a checkpoint of the log through the host
//!   ([`Snapshot::checkpoint`]).
//! - Every frame is length-prefixed and refused before it is buffered if it is over
//!   [`wire::MAX_FRAME_BYTES`].
//! - Internet play ([`NetConfig::with_internet`]): a node reserves on relays and
//!   advertises its relayed address, so it can be reached behind NAT; DCUtR upgrades a
//!   relayed connection to a direct one, UPnP asks the router for a port, and
//!   [`Snapshot::routes`] tells direct, hole-punched and relayed apart. Room codes come next (see
//!   `CONTEXT.md`).
//!
//! Only mental-poker dealing runs over the network: a trusted dealer would have to send
//! cards in plaintext.

mod browse;
mod clock;
mod code;
#[cfg(feature = "diagnostics")]
pub mod diagnostics;
mod driver;
mod error;
mod invite;
mod node;
#[cfg(test)]
mod tests;
mod transport;
pub mod wire;
mod workers;

use std::time::Duration;

use libp2p::Multiaddr;

pub use browse::{Browser, RoomFound};
pub use clock::{Clock, ManualClock, SystemClock};
pub use code::{JoinCode, JoinCodeError, RoomCode, RoomCodeError, ROOM_CODE_BITS, ROOM_CODE_CHARS};
pub use error::NetError;
pub use invite::{Invite, InviteError, RoomPrefix, INVITE_PREFIX, ROOM_PREFIX_BYTES};
pub use libp2p::{Multiaddr as Address, PeerId};
pub use node::{fresh_key, Node, NodeEvent, NodeSetup, Removal, RemovalReason, Snapshot};
pub use transport::{default_route_ip, manual_addrs, peer_id};

/// How a node listens and keeps time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetConfig {
    /// Addresses to listen on; a joining node needs none.
    pub listen: Vec<Multiaddr>,
    /// Advertise and discover peers on the LAN with mDNS ([`NodeEvent::Discovered`]).
    pub mdns: bool,
    /// Ping interval on every connection.
    pub heartbeat: Duration,
    /// A ping not answered within this closes the connection.
    pub heartbeat_timeout: Duration,
    /// How often the node passes the time to its session, checks for due timeouts and
    /// kicks (host) and redials a lost host (peer).
    pub tick: Duration,
    /// How long a request waits for its answer.
    pub request_timeout: Duration,
    /// How long [`Node::join_code`] looks for a room code's host.
    pub code_lookup_timeout: Duration,
    /// Internet play (M6): relays, hole punching and port mapping. `None` keeps the node
    /// on the LAN: it contacts no relay or public server and advertises no relayed or
    /// external address.
    pub internet: Option<InternetConfig>,
    /// Run each shuffle proof of the node's session (its own, and its checks of every
    /// other seat's) on one thread per core (`std::thread::available_parallelism`, with
    /// `std::thread::scope`), the default; `false` runs them on the node's logic thread
    /// alone, starting no thread (M7 PR 6). Proofs are the same bytes either way, so peers
    /// of one room may differ; only the time a shuffle takes changes.
    pub parallel_proofs: bool,
}

/// How a node reaches and is reached across the internet ([`NetConfig::with_internet`]).
///
/// With it, the node runs identify (observed addresses), AutoNAT (whether it is publicly
/// reachable), DCUtR (hole punching over a relayed connection), a Kademlia DHT client (room
/// codes) and, if `upnp`, asks the router to map its listen port. It reserves a slot on
/// every relay in `relays` (and, with `auto_relay`, on relays it meets on the DHT) and
/// advertises the relayed address, so peers behind NAT can reach it and a relayed
/// connection can be upgraded to a direct one. A host announces its room code on the DHT.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InternetConfig {
    /// Relays to reserve a slot on, each a multiaddr ending in the relay's `/p2p/<id>`.
    /// Public relays limit each relayed connection (about 2 minutes and 128 KiB), enough
    /// to set up hole punching but not to play through; a relay run for the room (a
    /// player's own) lets players whose NATs cannot be punched play through it.
    pub relays: Vec<Multiaddr>,
    /// Ask the router (UPnP IGD) to forward the listen port, so the node can be reached
    /// directly with no relay.
    pub upnp: bool,
    /// DHT nodes to join the DHT through, each a multiaddr ending in `/p2p/<id>`
    /// (`/dnsaddr/` names are resolved). Without any, room codes are found on the LAN only.
    pub bootstrap: Vec<Multiaddr>,
    /// Also reserve on up to [`AUTO_RELAYS`](Self::AUTO_RELAYS) relays met on the DHT (peers
    /// offering the relay protocol), dropping one whose reservation fails.
    pub auto_relay: bool,
}

impl InternetConfig {
    /// How often a relay whose reservation failed or closed is tried again, and a room
    /// code announcement or lookup that failed is repeated.
    pub const RELAY_RETRY: Duration = Duration::from_secs(5);

    /// Most relays met on the DHT that a node reserves on.
    pub const AUTO_RELAYS: usize = 2;

    /// The public libp2p bootstrap nodes (the IPFS Amino DHT), the default for
    /// [`public`](Self::public).
    pub const PUBLIC_BOOTSTRAP: [&'static str; 5] = [
        "/dnsaddr/bootstrap.libp2p.io/p2p/QmNnooDu7bfjPFoTZYxMNLWUQJyrVwtbZg5gBMjTezGAJN",
        "/dnsaddr/bootstrap.libp2p.io/p2p/QmQCU2EcMqAqQPR2i9bChDtGNJchTbq5TbXJJ16u19uLTa",
        "/dnsaddr/bootstrap.libp2p.io/p2p/QmbLHAnMoJPWSCR5Zhtx6BHJX9KiKNN6tpvbUcqanj75Nb",
        "/dnsaddr/bootstrap.libp2p.io/p2p/QmcZf59bWwK5XFi76CZX8cbJ4BhTzzA3gU1ZjYZcYW3dwt",
        "/ip4/104.131.131.82/tcp/4001/p2p/QmaCpDMGvV2BGHeYERUEnRQAwe3N8SzbUtfsmvsqQLuvuJ",
    ];

    /// Reserve on `relays`, with UPnP on, no DHT and no auto relays.
    pub fn new(relays: Vec<Multiaddr>) -> Self {
        InternetConfig {
            relays,
            upnp: true,
            bootstrap: Vec::new(),
            auto_relay: false,
        }
    }

    /// Public servers only (requirement NFR-6): the public bootstrap nodes, relays met on
    /// the DHT, UPnP on. Public relays limit each relayed connection, so a room through
    /// one plays only once hole punching succeeds; add a relay of the room's own with
    /// [`with_relays`](Self::with_relays) for players whose NATs cannot be punched.
    pub fn public() -> Self {
        InternetConfig {
            relays: Vec::new(),
            upnp: true,
            bootstrap: Self::PUBLIC_BOOTSTRAP
                .iter()
                .filter_map(|a| a.parse().ok())
                .collect(),
            auto_relay: true,
        }
    }

    /// The same, also reserving on `relays`.
    pub fn with_relays(mut self, relays: Vec<Multiaddr>) -> Self {
        self.relays.extend(relays);
        self
    }

    /// The same, joining the DHT through `bootstrap` instead.
    pub fn with_bootstrap(mut self, bootstrap: Vec<Multiaddr>) -> Self {
        self.bootstrap = bootstrap;
        self
    }

    /// The same, with auto relays set to `auto_relay`.
    pub fn with_auto_relay(mut self, auto_relay: bool) -> Self {
        self.auto_relay = auto_relay;
        self
    }

    /// The same, with UPnP set to `upnp`.
    pub fn with_upnp(mut self, upnp: bool) -> Self {
        self.upnp = upnp;
        self
    }
}

/// How this node is connected to a peer ([`Snapshot::routes`]), best first: a peer with
/// several connections gets the best one's route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Route {
    /// A direct connection dialed or accepted as such (on the LAN, a public address, a
    /// forwarded port).
    Direct,
    /// A direct connection made by hole punching (DCUtR) from a relayed one.
    HolePunched,
    /// Only through a relay.
    Relayed,
}

impl NetConfig {
    /// Heartbeat every 2 s.
    pub const HEARTBEAT: Duration = Duration::from_secs(2);
    /// A connection is dead after 10 s without a ping answer.
    pub const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(10);
    /// Tick every 250 ms.
    pub const TICK: Duration = Duration::from_millis(250);
    /// Requests wait up to 60 s: a large shuffle takes a few seconds to verify.
    pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
    /// Room code lookups give up after 60 s: on the public DHT they can take tens of
    /// seconds.
    pub const CODE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(60);

    /// LAN play: listen on every interface on `port` (0 for one free port, the same for
    /// both) over QUIC and TCP, and run mDNS.
    pub fn lan(port: u16) -> Self {
        let [quic, tcp] = manual_addrs(std::net::SocketAddr::from(([0, 0, 0, 0], port)));
        NetConfig {
            listen: vec![quic, tcp],
            mdns: true,
            ..Self::quiet()
        }
    }

    /// Same-device play: listen on `127.0.0.1` at `port` (0 for one free port, the same
    /// for both) over QUIC and TCP, without mDNS: for tests and several app instances on
    /// one device.
    pub fn loopback(port: u16) -> Self {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        NetConfig {
            listen: manual_addrs(addr).to_vec(),
            ..Self::quiet()
        }
    }

    /// In-process play over the memory transport at `/memory/<port>` (`0` for a dialing
    /// node that does not listen), without mDNS: for tests and simulators.
    pub fn memory(port: u64) -> Self {
        let listen = (port != 0)
            .then(|| Multiaddr::empty().with(libp2p::core::multiaddr::Protocol::Memory(port)))
            .into_iter()
            .collect();
        NetConfig {
            listen,
            ..Self::quiet()
        }
    }

    /// The same config, also playing over the internet ([`InternetConfig`]).
    pub fn with_internet(mut self, internet: InternetConfig) -> Self {
        self.internet = Some(internet);
        self
    }

    /// The same config, with parallel shuffle proofs on or off
    /// ([`parallel_proofs`](Self::parallel_proofs)).
    pub fn with_parallel_proofs(mut self, parallel: bool) -> Self {
        self.parallel_proofs = parallel;
        self
    }

    fn quiet() -> Self {
        NetConfig {
            listen: Vec::new(),
            mdns: false,
            heartbeat: Self::HEARTBEAT,
            heartbeat_timeout: Self::HEARTBEAT_TIMEOUT,
            tick: Self::TICK,
            request_timeout: Self::REQUEST_TIMEOUT,
            code_lookup_timeout: Self::CODE_LOOKUP_TIMEOUT,
            internet: None,
            parallel_proofs: true,
        }
    }
}

impl Default for NetConfig {
    fn default() -> Self {
        Self::lan(0)
    }
}
