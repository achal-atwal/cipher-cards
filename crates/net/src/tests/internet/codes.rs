//! Room codes: one `XXXXX-XXXXX` code per room, found on the DHT in internet play (the
//! in-process relay is the DHT server) and by mDNS or a given address on the LAN, and
//! checked against the room the host serves. A squatter announcing another room's code
//! and a stale announcement from a former host are skipped.

use super::*;
use crate::{JoinCode, RoomCode};

/// A host behind NAT on the relay's DHT (its key from `seed`), once it has a relayed
/// address, and its room code.
async fn dht_host(relay: &Multiaddr, clock: &ManualClock, seed: u8) -> (Node, RoomCode) {
    let host = Node::create(
        setup(behind_nat_on_dht(relay), clock, seed),
        test_name(seed),
        settings(),
    )
    .unwrap();
    relayed_addr(&host).await;
    let code = host.snapshot().await.unwrap().room_code().unwrap();
    (host, code)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_player_and_a_spectator_join_by_room_code_over_the_dht() {
    let relay = start_relay();
    let clock = ManualClock::new();
    let (host, code) = dht_host(&relay, &clock, 1).await;
    // The code as a player would type it.
    let typed = code.to_string().to_lowercase().replace('-', " ");
    let JoinCode::Room(parsed) = JoinCode::parse(&typed).unwrap() else {
        panic!("{typed} is not a room code");
    };
    let joiner = Node::join_code(
        setup(behind_nat_on_dht(&relay), &clock, 2),
        test_name(2),
        parsed,
    )
    .await
    .unwrap();
    let watcher = Node::spectate_code(setup(behind_nat_on_dht(&relay), &clock, 3), code)
        .await
        .unwrap();
    let nodes = [host, joiner, watcher];
    let all = until(&nodes, "the join", |s| {
        s.iter().all(|s| s.live && s.seats.len() == 2)
    })
    .await;
    assert!(all.iter().all(|s| s.room_code() == Some(code)));
    assert!(all[2].spectator);
    assert_eq!(all[1].routes, [(Seat(0), Route::Relayed)].into());
    for node in nodes {
        node.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_room_code_nobody_hosts_is_not_found() {
    let relay = start_relay();
    let clock = ManualClock::new();
    let (host, code) = dht_host(&relay, &clock, 1).await;
    let other = (0..)
        .map(|n: u64| RoomCode::decode(&format!("{n:010}")).unwrap())
        .find(|c| *c != code)
        .unwrap();
    let mut config = behind_nat_on_dht(&relay);
    config.code_lookup_timeout = Duration::from_secs(3);
    let refused = Node::join_code(setup(config, &clock, 2), test_name(2), other).await;
    assert!(
        matches!(&refused, Err(NetError::RoomNotFound { code }) if *code == other),
        "{refused:?}"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_seat_that_takes_over_announces_the_room_code() {
    let relay = start_relay();
    let clock = ManualClock::new();
    let (host, code) = dht_host(&relay, &clock, 1).await;
    let host_addr = relayed_addr(&host).await;
    let peer = Node::join(
        setup(behind_nat_on_dht(&relay), &clock, 2),
        test_name(2),
        vec![host_addr],
        None,
    )
    .unwrap();
    relayed_addr(&peer).await;
    let mut nodes = vec![host, peer];
    until(&nodes, "the join", |s| {
        s.iter().all(|s| s.live && s.seats.len() == 2)
    })
    .await;
    nodes.remove(0).shutdown().await.unwrap();
    until(&nodes, "the takeover", |s| s[0].host && s[0].live).await;
    // The old host's announcement is stale; the new host's leads the joiner to it.
    let joiner = Node::join_code(
        setup(behind_nat_on_dht(&relay), &clock, 3),
        test_name(3),
        code,
    )
    .await
    .unwrap();
    nodes.push(joiner);
    // In the lobby the old host's seat was freed, so the joiner takes it.
    let all = until(&nodes, "the join", |s| {
        s.iter()
            .all(|s| s.live && s.seats == seats(&[0, 1]) && s.room_host == Some(Seat(1)))
    })
    .await;
    assert!(all[0].host);
    assert_eq!(all[1].seat, Some(Seat(0)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_squatter_announcing_a_rooms_code_is_never_joined() {
    let relay = start_relay();
    let clock = ManualClock::new();
    let (host, code) = dht_host(&relay, &clock, 1).await;
    // The host of another room announces this room's code instead of its own.
    let (squatter, _) = dht_host(&relay, &clock, 2).await;
    let squatted = squatter.snapshot().await.unwrap().room_id;
    squatter.squat_code(code).unwrap();
    let joiner = Node::join_code(
        setup(behind_nat_on_dht(&relay), &clock, 3),
        test_name(3),
        code,
    )
    .await
    .unwrap();
    let nodes = [host, joiner];
    let all = until(&nodes, "the join", |s| {
        s.iter().all(|s| s.live && s.seats.len() == 2)
    })
    .await;
    assert_eq!(all[1].room_code(), Some(code));
    assert_ne!(all[1].room_id, squatted);
    let [host, joiner] = nodes;
    host.shutdown().await.unwrap();
    joiner.shutdown().await.unwrap();
    // With the room's host gone, only the squatter answers for the code: it describes
    // its own room, which the code does not name, so the code is not found. The lookup
    // runs past one DHT retry.
    let mut config = behind_nat_on_dht(&relay);
    config.code_lookup_timeout = InternetConfig::RELAY_RETRY + Duration::from_secs(2);
    let refused = Node::join_code(setup(config, &clock, 4), test_name(4), code).await;
    assert!(
        matches!(&refused, Err(NetError::RoomNotFound { code: c }) if *c == code),
        "{refused:?}"
    );
    assert_eq!(squatter.snapshot().await.unwrap().seats.len(), 1);
    squatter.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_former_host_still_announced_on_the_dht_is_skipped() {
    let relay = start_relay();
    let clock = ManualClock::new();
    let (host, code) = dht_host(&relay, &clock, 1).await;
    let host_addr = relayed_addr(&host).await;
    let mut nodes = vec![host];
    // Three seats, so the new host keeps a subscriber while the old one is away (in a
    // two-seat room either side may keep the room when the other returns).
    for seed in 2..=3 {
        let peer = Node::join(
            setup(behind_nat_on_dht(&relay), &clock, seed),
            test_name(seed),
            vec![host_addr.clone()],
            None,
        )
        .unwrap();
        relayed_addr(&peer).await;
        nodes.push(peer);
        let n = nodes.len();
        until(&nodes, "the join", |s| {
            s.iter().all(|s| s.live && s.seats.len() == n)
        })
        .await;
    }
    // The host drops off; the next seat takes over and announces the code too.
    nodes[0].set_offline(true).unwrap();
    until(&nodes[1..], "the takeover", |s| {
        s[0].host && hosted_by(s, 1)
    })
    .await;
    // Back online, the old host steps down and plays on as a peer. Its announcement
    // stays on the DHT (records outlive the announcer), but it no longer describes the
    // room, so a joiner by code reaches the new host.
    nodes[0].set_offline(false).unwrap();
    let hosted = |s: &[Snapshot], players: usize| {
        hosted_by(s, 1) && s.iter().all(|s| s.seats.len() == players)
    };
    let all = until(&nodes, "the step-down", |s| hosted(s, 3)).await;
    assert!(!all[0].host && all[1].host);
    let joiner = Node::join_code(
        setup(behind_nat_on_dht(&relay), &clock, 4),
        test_name(4),
        code,
    )
    .await
    .unwrap();
    nodes.push(joiner);
    let all = until(&nodes, "the join", |s| hosted(s, 4)).await;
    assert_eq!(all[3].room_code(), Some(code));
    for node in nodes {
        node.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_browser_finding_a_code_reports_only_that_room() {
    let clock = ManualClock::new();
    let (a, b) = (port(), port());
    let rooms: Vec<Node> = [a, b]
        .into_iter()
        .zip(1..)
        .map(|(at, seed)| {
            Node::create(
                setup(NetConfig::memory(at), &clock, seed),
                test_name(1),
                settings(),
            )
            .unwrap()
        })
        .collect();
    let wanted = rooms[0].snapshot().await.unwrap().room_id.unwrap();
    let mut browser = Browser::start(NetConfig::memory(0)).unwrap();
    browser.find_code(RoomCode::of(&wanted)).unwrap();
    browser.lookup(vec![memory_addr(b)]).unwrap();
    browser.lookup(vec![memory_addr(a)]).unwrap();
    let found = tokio::time::timeout(Duration::from_secs(60), browser.next_room())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.info.room_id, wanted);
    assert_eq!(found.peer, rooms[0].peer_id());
    browser.shutdown().await;
}

#[test]
fn the_public_bootstrap_nodes_name_their_peers() {
    for addr in InternetConfig::PUBLIC_BOOTSTRAP {
        let addr: Multiaddr = addr.parse().unwrap();
        assert!(
            matches!(addr.iter().last(), Some(Protocol::P2p(_))),
            "{addr}"
        );
    }
}

/// Needs a LAN interface with multicast, so it does not run in CI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs mDNS multicast on a real network interface"]
async fn mdns_finds_a_room_by_its_code_on_the_lan() {
    let clock = ManualClock::new();
    let host = Node::create(
        setup(NetConfig::lan(0), &clock, 1),
        test_name(1),
        settings(),
    )
    .unwrap();
    let code = host.snapshot().await.unwrap().room_code().unwrap();
    let joiner = Node::join_code(setup(NetConfig::lan(0), &clock, 2), test_name(2), code)
        .await
        .unwrap();
    let nodes = [host, joiner];
    until(&nodes, "the join", |s| {
        s.iter().all(|s| s.live && s.seats.len() == 2)
    })
    .await;
}
