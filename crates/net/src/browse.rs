//! [`Browser`]: finds rooms on the LAN (mDNS), at given addresses or by room code on the
//! DHT, and asks their hosts to describe them, without joining.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use futures::StreamExt;
use libp2p::core::ConnectedPoint;
use libp2p::request_response::{self, OutboundRequestId};
use libp2p::swarm::dial_opts::DialOpts;
use libp2p::swarm::{ConnectionId, SwarmEvent};
use libp2p::{kad, mdns, Multiaddr, PeerId, Swarm};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::node::fresh_key;
use crate::transport::{build_swarm, join_dht, Behaviour, BehaviourEvent};
use crate::wire::{Request, Response, RoomInfo};
use crate::{InternetConfig, NetConfig, NetError, RoomCode};

/// A room a host described to a [`Browser`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RoomFound {
    /// The host (the room's creator).
    pub peer: PeerId,
    /// Where to dial it: pass these, with [`RoomInfo::room_id`], to
    /// [`Node::join`](crate::Node::join) or [`Node::spectate`](crate::Node::spectate).
    pub addrs: Vec<Multiaddr>,
    /// The host's description of its room.
    pub info: RoomInfo,
}

/// Browses rooms: each peer mDNS finds (with [`NetConfig::mdns`]) and each address passed
/// to [`Browser::lookup`] is asked to describe its room once; hosts answer and the
/// connection is closed. [`Browser::find_code`] looks for one room: only rooms whose id
/// starts with the code are reported, and with [`NetConfig::internet`] the hosts
/// announcing the code on the DHT are asked too. A browser has a throwaway identity of its
/// own and never joins.
pub struct Browser {
    commands: mpsc::UnboundedSender<BrowseCommand>,
    found: mpsc::UnboundedReceiver<RoomFound>,
    task: JoinHandle<()>,
}

impl fmt::Debug for Browser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Browser").finish_non_exhaustive()
    }
}

impl Browser {
    /// Starts browsing with `config` (its `listen` addresses are not used). Must run inside
    /// a tokio runtime.
    pub fn start(config: NetConfig) -> Result<Browser, NetError> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| NetError::NoRuntime)?;
        let swarm = build_swarm(&fresh_key()?, &config)?;
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (found_tx, found) = mpsc::unbounded_channel();
        let bootstrap = config
            .internet
            .as_ref()
            .map(|i| i.bootstrap.clone())
            .unwrap_or_default();
        let task = runtime.spawn(browse(swarm, bootstrap, command_rx, found_tx));
        Ok(Browser {
            commands,
            found,
            task,
        })
    }

    /// Asks the node at `addrs` (dialed in order until one connects) to describe its room.
    pub fn lookup(&self, addrs: Vec<Multiaddr>) -> Result<(), NetError> {
        self.commands
            .send(BrowseCommand::Lookup(addrs))
            .map_err(|_| NetError::Stopped)
    }

    /// From now on reports only the room `code` names, and (in internet play) looks the
    /// code up on the DHT every [`InternetConfig::RELAY_RETRY`] until a host answers,
    /// asking each host found there to describe its room. A stale announcement (an old
    /// host, a peer that stepped down) is skipped, since only a room's host describes it.
    pub fn find_code(&self, code: RoomCode) -> Result<(), NetError> {
        self.commands
            .send(BrowseCommand::Find(code))
            .map_err(|_| NetError::Stopped)
    }

    /// The next room found, or `None` once the browser has stopped.
    pub async fn next_room(&mut self) -> Option<RoomFound> {
        self.found.recv().await
    }

    /// Stops browsing.
    pub async fn shutdown(self) {
        drop(self.commands);
        let _ = self.task.await;
    }
}

enum BrowseCommand {
    Lookup(Vec<Multiaddr>),
    Find(RoomCode),
}

/// An address list being dialed for a lookup.
struct Lookup {
    addrs: Vec<Multiaddr>,
    next: usize,
}

struct Browse {
    swarm: Swarm<Behaviour>,
    found: mpsc::UnboundedSender<RoomFound>,
    /// Peers asked already (until mDNS reports them expired).
    asked: BTreeSet<PeerId>,
    /// Addresses mDNS reported, by peer.
    known: BTreeMap<PeerId, Vec<Multiaddr>>,
    lookups: BTreeMap<ConnectionId, Lookup>,
    /// The address list of each outstanding `Describe`, by request.
    pending: BTreeMap<OutboundRequestId, Vec<Multiaddr>>,
    /// The room looked for, if any: other rooms are not reported.
    want: Option<RoomCode>,
    /// Hosts announcing it on the DHT, being dialed.
    providers: BTreeMap<ConnectionId, PeerId>,
    /// Whether the DHT can be asked (internet play with bootstrap nodes).
    dht: bool,
    found_want: bool,
}

async fn browse(
    swarm: Swarm<Behaviour>,
    bootstrap: Vec<Multiaddr>,
    mut commands: mpsc::UnboundedReceiver<BrowseCommand>,
    found: mpsc::UnboundedSender<RoomFound>,
) {
    let mut swarm = swarm;
    let dht = join_dht(&mut swarm, &bootstrap);
    let mut b = Browse {
        swarm,
        found,
        asked: BTreeSet::new(),
        known: BTreeMap::new(),
        lookups: BTreeMap::new(),
        pending: BTreeMap::new(),
        want: None,
        providers: BTreeMap::new(),
        dht,
        found_want: false,
    };
    let mut retry = tokio::time::interval(InternetConfig::RELAY_RETRY);
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            event = b.swarm.select_next_some() => b.on_event(event),
            _ = retry.tick(), if b.want.is_some() && b.dht && !b.found_want => b.look_up(),
            command = commands.recv() => match command {
                Some(BrowseCommand::Lookup(addrs)) => b.dial(Lookup { addrs, next: 0 }),
                Some(BrowseCommand::Find(code)) => {
                    b.want = Some(code);
                    b.found_want = false;
                    // Peers asked before the code was known may host it.
                    b.asked.clear();
                    let known: Vec<_> = b.known.iter().map(|(p, a)| (*p, a.clone())).collect();
                    for (peer, addrs) in known {
                        b.describe(peer, addrs);
                    }
                    retry.reset_immediately();
                }
                None => return,
            },
        }
    }
}

impl Browse {
    /// Asks the DHT for the hosts announcing the wanted code.
    fn look_up(&mut self) {
        let (Some(code), Some(kad)) = (self.want, self.swarm.behaviour_mut().kad.as_mut()) else {
            return;
        };
        kad.get_providers(kad::RecordKey::new(&code.dht_key()));
    }

    /// Dials a host the DHT names. The provider's addresses are known only while the
    /// lookup runs, so it is dialed at once (`dial` asks the DHT for them now).
    fn dial_provider(&mut self, peer: PeerId) {
        if self.asked.contains(&peer) || self.providers.values().any(|p| *p == peer) {
            return;
        }
        let opts = DialOpts::peer_id(peer).build();
        let id = opts.connection_id();
        if self.swarm.dial(opts).is_ok() {
            self.providers.insert(id, peer);
        }
    }

    fn dial(&mut self, mut lookup: Lookup) {
        while let Some(addr) = lookup.addrs.get(lookup.next).cloned() {
            lookup.next += 1;
            let opts = DialOpts::unknown_peer_id().address(addr).build();
            let id = opts.connection_id();
            if self.swarm.dial(opts).is_ok() {
                self.lookups.insert(id, lookup);
                return;
            }
        }
    }

    fn describe(&mut self, peer: PeerId, addrs: Vec<Multiaddr>) {
        self.asked.insert(peer);
        let id = self
            .swarm
            .behaviour_mut()
            .room
            .send_request(&peer, Request::Describe);
        self.pending.insert(id, addrs);
    }

    fn on_event(&mut self, event: SwarmEvent<BehaviourEvent>) {
        match event {
            SwarmEvent::Behaviour(BehaviourEvent::Mdns(mdns::Event::Discovered(list))) => {
                let mut new = BTreeSet::new();
                for (peer, addr) in list {
                    let addrs = self.known.entry(peer).or_default();
                    if !addrs.contains(&addr) {
                        addrs.push(addr);
                    }
                    if !self.asked.contains(&peer) {
                        new.insert(peer);
                    }
                }
                // The request dials the peer at the addresses mDNS reported.
                for peer in new {
                    let addrs = self.known.get(&peer).cloned().unwrap_or_default();
                    self.describe(peer, addrs);
                }
            }
            SwarmEvent::Behaviour(BehaviourEvent::Mdns(mdns::Event::Expired(list))) => {
                for (peer, _) in list {
                    self.asked.remove(&peer);
                    self.known.remove(&peer);
                }
            }
            SwarmEvent::ConnectionEstablished {
                peer_id,
                connection_id,
                endpoint,
                ..
            } => {
                if let Some(lookup) = self.lookups.remove(&connection_id) {
                    self.describe(peer_id, lookup.addrs);
                } else if self.providers.remove(&connection_id).is_some() {
                    // Where it was reached is where a joiner dials it.
                    let addrs = match endpoint {
                        ConnectedPoint::Dialer { address, .. } => vec![address],
                        ConnectedPoint::Listener { .. } => Vec::new(),
                    };
                    self.describe(peer_id, addrs);
                }
            }
            SwarmEvent::OutgoingConnectionError { connection_id, .. } => {
                if let Some(lookup) = self.lookups.remove(&connection_id) {
                    self.dial(lookup);
                }
                self.providers.remove(&connection_id);
            }
            SwarmEvent::Behaviour(BehaviourEvent::Kad(kad::Event::OutboundQueryProgressed {
                result:
                    kad::QueryResult::GetProviders(Ok(kad::GetProvidersOk::FoundProviders {
                        providers,
                        ..
                    })),
                ..
            })) => {
                for peer in providers {
                    self.dial_provider(peer);
                }
            }
            SwarmEvent::Behaviour(BehaviourEvent::Room(request_response::Event::Message {
                peer,
                message:
                    request_response::Message::Response {
                        request_id,
                        response,
                    },
                ..
            })) => {
                let addrs = self.pending.remove(&request_id).unwrap_or_default();
                if let Response::Info(info) = response {
                    let wanted = self.want.is_none_or(|code| code.matches(&info.room_id));
                    if wanted {
                        self.found_want |= self.want.is_some();
                        let _ = self.found.send(RoomFound { peer, addrs, info });
                    }
                }
                let _ = self.swarm.disconnect_peer_id(peer);
            }
            SwarmEvent::Behaviour(BehaviourEvent::Room(
                request_response::Event::OutboundFailure {
                    peer, request_id, ..
                },
            )) => {
                self.pending.remove(&request_id);
                let _ = self.swarm.disconnect_peer_id(peer);
            }
            _ => {}
        }
    }
}
