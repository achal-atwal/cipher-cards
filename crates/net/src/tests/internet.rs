//! Internet play (M6) over an in-process relay: nodes that do not listen (as if behind
//! NAT) reserve on the relay and are reached only through it (memory transport), and a
//! relayed connection between nodes that can reach each other is upgraded by hole
//! punching (loopback TCP). The relay is also a DHT server, as `apps/relay` will be, for
//! the room code tests in [`codes`].

mod codes;

use std::time::Duration;

use cipher_cards_core::Seat;
use futures::StreamExt;
use libp2p::core::transport::MemoryTransport;
use libp2p::core::upgrade::Version;
use libp2p::core::Transport as _;
use libp2p::multiaddr::Protocol;
use libp2p::swarm::NetworkBehaviour;
use libp2p::{identify, identity, kad, noise, ping, relay, yamux, Multiaddr, SwarmBuilder};

use super::*;
use crate::transport::is_relayed;
use crate::{InternetConfig, Route};

// As for `transport::Behaviour`: the derive's match on `ping`'s events trips newer
// compilers' unreachable-code lint.
#[allow(unreachable_code)]
mod relay_behaviour {
    use super::*;

    #[derive(NetworkBehaviour)]
    pub(super) struct RelayBehaviour {
        pub(super) relay: relay::Behaviour,
        pub(super) ping: ping::Behaviour,
        pub(super) identify: identify::Behaviour,
        pub(super) kad: kad::Behaviour<kad::store::MemoryStore>,
    }
}
use relay_behaviour::RelayBehaviour;

/// A relay at a fresh `/memory/<port>` with no rate limits and no circuit limits a room would hit
/// (public relays cut a circuit after about 2 minutes and 128 KiB), and its address with
/// its peer id. It runs until the test's runtime stops.
fn start_relay() -> Multiaddr {
    start_relay_at(memory_addr(port()))
}

/// [`start_relay`] listening at `at` (memory or loopback TCP), with identify, so nodes
/// learn the addresses it sees them at (hole-punching candidates).
fn start_relay_at(at: Multiaddr) -> Multiaddr {
    let keypair = identity::Keypair::generate_ed25519();
    let id = keypair.public().to_peer_id();
    let config = relay::Config {
        reservation_rate_limiters: Vec::new(),
        circuit_src_rate_limiters: Vec::new(),
        max_circuit_duration: Duration::from_secs(60 * 60),
        max_circuit_bytes: 1 << 30,
        ..relay::Config::default()
    };
    let mut swarm = SwarmBuilder::with_existing_identity(keypair)
        .with_tokio()
        .with_tcp(
            libp2p::tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )
        .unwrap()
        .with_other_transport(|key| {
            let noise = noise::Config::new(key)?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
                MemoryTransport::default()
                    .upgrade(Version::V1)
                    .authenticate(noise)
                    .multiplex(yamux::Config::default()),
            )
        })
        .unwrap()
        .with_behaviour(|key| RelayBehaviour {
            relay: relay::Behaviour::new(id, config),
            ping: ping::Behaviour::default(),
            identify: identify::Behaviour::new(identify::Config::new(
                "/cipher-cards/id/1".into(),
                key.public(),
            )),
            kad: {
                let mut kad = kad::Behaviour::with_config(
                    id,
                    kad::store::MemoryStore::new(id),
                    kad::Config::new(kad::PROTOCOL_NAME),
                );
                kad.set_mode(Some(kad::Mode::Server));
                kad
            },
        })
        .unwrap()
        .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(3600)))
        .build();
    swarm.listen_on(at.clone()).unwrap();
    // A relay names its own reachable addresses in each reservation.
    swarm.add_external_address(at.clone());
    tokio::spawn(async move {
        loop {
            swarm.select_next_some().await;
        }
    });
    at.with(Protocol::P2p(id))
}

/// A node that does not listen directly, reserving on `relay`.
fn behind_nat(relay: &Multiaddr) -> NetConfig {
    NetConfig::memory(0).with_internet(InternetConfig::new(vec![relay.clone()]).with_upnp(false))
}

/// [`behind_nat`], also using `relay` as its DHT bootstrap node.
fn behind_nat_on_dht(relay: &Multiaddr) -> NetConfig {
    NetConfig::memory(0).with_internet(
        InternetConfig::new(vec![relay.clone()])
            .with_bootstrap(vec![relay.clone()])
            .with_upnp(false),
    )
}

/// The relayed address a node listens on once its reservation is accepted (ending in the
/// node's own `/p2p/<id>`, ready to dial).
async fn relayed_addr(node: &Node) -> Multiaddr {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let addrs = node.listen_addrs().await.unwrap();
        if let Some(addr) = addrs.into_iter().find(is_relayed) {
            return addr;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no relay reservation"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A host and `players - 1` joiners, none listening directly, all reserved on one relay;
/// node `i` holds seat `i`.
async fn relayed_table(players: u8) -> (ManualClock, Vec<Node>) {
    let relay = start_relay();
    let clock = ManualClock::new();
    let host = Node::create(
        setup(behind_nat(&relay), &clock, 1),
        test_name(1),
        settings(),
    )
    .unwrap();
    let host_addr = relayed_addr(&host).await;
    let mut nodes = vec![host];
    for seat in 1..players {
        let node = Node::join(
            setup(behind_nat(&relay), &clock, seat + 1),
            test_name(seat + 1),
            vec![host_addr.clone()],
            None,
        )
        .unwrap();
        relayed_addr(&node).await;
        nodes.push(node);
        let n = usize::from(seat) + 1;
        until(&nodes, "the join", |s| {
            s.iter().all(|s| s.seats.len() == n && s.live)
        })
        .await;
    }
    (clock, nodes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_room_plays_through_a_relay() {
    let (_clock, nodes) = relayed_table(3).await;
    nodes[0].submit(RoomInput::Start).unwrap();
    until(&nodes, "the deal", |s| s.iter().all(playing)).await;
    play_hand(&nodes, 1).await;
    let all = until(&nodes, "agreement", agree).await;
    assert_eq!(all[0].hand_number, 2);
    // Nobody listens directly, so every connection goes through the relay.
    assert_eq!(
        all[0].routes,
        [(Seat(1), Route::Relayed), (Seat(2), Route::Relayed)].into()
    );
    for s in &all[1..] {
        assert_eq!(s.routes, [(Seat(0), Route::Relayed)].into());
    }
    for node in nodes {
        node.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_next_seat_takes_over_through_the_relay() {
    let (_clock, mut nodes) = relayed_table(3).await;
    nodes[0].submit(RoomInput::Start).unwrap();
    until(&nodes, "the deal", |s| s.iter().all(playing)).await;
    nodes.remove(0).shutdown().await.unwrap();
    // Seat 2 reaches seat 1 only by the relayed address in the host's address book.
    let all = until(&nodes, "the takeover", |s| {
        hosted_by(s, 1) && s.iter().all(|s| s.disconnected == seats(&[0]))
    })
    .await;
    assert!(all[0].host);
    assert_eq!(all[1].routes, [(Seat(1), Route::Relayed)].into());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lan_node_contacts_no_relay_and_advertises_only_direct_addresses() {
    let clock = ManualClock::new();
    let at = port();
    let host = Node::create(
        setup(NetConfig::memory(at), &clock, 1),
        test_name(1),
        settings(),
    )
    .unwrap();
    let joiner = Node::join(
        setup(NetConfig::memory(port()), &clock, 2),
        test_name(2),
        vec![memory_addr(at)],
        None,
    )
    .unwrap();
    let nodes = [host, joiner];
    let all = until(&nodes, "the join", |s| {
        s.iter().all(|s| s.seats.len() == 2 && s.live)
    })
    .await;
    assert_eq!(all[0].routes, [(Seat(1), Route::Direct)].into());
    assert_eq!(all[1].routes, [(Seat(0), Route::Direct)].into());
    for node in &nodes {
        let addrs = node.listen_addrs().await.unwrap();
        assert!(addrs.iter().all(|a| !is_relayed(a)), "{addrs:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relayed_connection_is_upgraded_by_hole_punching_and_shown_as_such() {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let relay_port = free.local_addr().unwrap().port();
    drop(free);
    let relay = start_relay_at(format!("/ip4/127.0.0.1/tcp/{relay_port}").parse().unwrap());
    let clock = ManualClock::new();
    let direct = |relay: &Multiaddr| {
        NetConfig::loopback(0)
            .with_internet(InternetConfig::new(vec![relay.clone()]).with_upnp(false))
    };
    let host = Node::create(setup(direct(&relay), &clock, 1), test_name(1), settings()).unwrap();
    // The joiner is given only the relayed address; DCUtR finds the direct one (without
    // it the route stays relayed), and both ends show it as hole-punched.
    let host_addr = relayed_addr(&host).await;
    let joiner = Node::join(
        setup(direct(&relay), &clock, 2),
        test_name(2),
        vec![host_addr],
        None,
    )
    .unwrap();
    let nodes = [host, joiner];
    until(&nodes, "the hole-punched connection", |s| {
        s[1].live
            && s[1].routes.get(&Seat(0)) == Some(&Route::HolePunched)
            && s[0].routes.get(&Seat(1)) == Some(&Route::HolePunched)
    })
    .await;
    for node in nodes {
        node.shutdown().await.unwrap();
    }
}
