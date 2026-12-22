//! Rooms of real nodes over the libp2p memory transport (and loopback TCP and QUIC, for
//! invites).

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cipher_cards_core::testing::{HighCard, HighCardAction, HighCardOptions, HighCardView};
use cipher_cards_core::{
    Coins, ConnectionLimit, DisplayName, GameId, GamePlugin, Phase, RoomSettings, Seat, SeatSet,
    ShuffleRounds, StallTimeout,
};
use cipher_cards_protocol::testing::test_name;
use cipher_cards_protocol::{decode, RoomInput, MAX_ENVELOPE_BYTES};
use cipher_cards_session::EvidenceKind;
use libp2p::multiaddr::Protocol;
use libp2p::Multiaddr;

use crate::wire::MAX_FRAME_BYTES;
use crate::{
    fresh_key, manual_addrs, Browser, Invite, InviteError, ManualClock, NetConfig, NetError, Node,
    NodeEvent, NodeSetup, Removal, RemovalReason, Snapshot, INVITE_PREFIX,
};

/// The memory transport is process-wide: every test listens on its own ports.
static NEXT_PORT: AtomicU64 = AtomicU64::new(40_000);

fn port() -> u64 {
    NEXT_PORT.fetch_add(1, Ordering::Relaxed)
}

fn memory_addr(port: u64) -> Multiaddr {
    Multiaddr::empty().with(Protocol::Memory(port))
}

fn plugins() -> Vec<Box<dyn GamePlugin>> {
    vec![Box::new(HighCard::plugin())]
}

fn settings() -> RoomSettings {
    RoomSettings {
        game: GameId::new("high-card").unwrap(),
        options: HighCardOptions {
            stake: Coins::new(10),
        }
        .to_bytes()
        .unwrap(),
        starting_coins: Coins::new(100),
        rejoin_timeout_secs: 60,
        shuffle_rounds: Some(ShuffleRounds::MIN),
        stall_timeout: StallTimeout::DEFAULT,
        connection_limit: ConnectionLimit::DEFAULT,
    }
}

fn setup(config: NetConfig, clock: &ManualClock, seed: u8) -> NodeSetup {
    NodeSetup::new(config, fresh_key().unwrap(), plugins())
        .with_clock(Arc::new(clock.clone()))
        .fixed_seed([seed; 32])
}

fn seats(s: &[u8]) -> SeatSet {
    s.iter().map(|&s| Seat(s)).collect()
}

/// A host and its joined peers, sharing one manual clock; node `i` holds seat `i`. Every
/// node listens, so any of them can take over as host.
struct Table {
    clock: ManualClock,
    /// The host's memory port.
    at: u64,
    nodes: Vec<Node>,
}

impl Table {
    async fn new(players: u8) -> Table {
        Self::with(players, settings()).await
    }

    async fn with(players: u8, settings: RoomSettings) -> Table {
        Self::with_parallel_proofs(players, settings, |_| true).await
    }

    /// [`with`](Self::with), seat `i`'s node with parallel proofs `parallel(i)`.
    async fn with_parallel_proofs(
        players: u8,
        settings: RoomSettings,
        parallel: impl Fn(u8) -> bool,
    ) -> Table {
        let clock = ManualClock::new();
        let at = port();
        let host = Node::create(
            setup(
                NetConfig::memory(at).with_parallel_proofs(parallel(0)),
                &clock,
                1,
            ),
            test_name(1),
            settings,
        )
        .unwrap();
        let mut table = Table {
            clock,
            at,
            nodes: vec![host],
        };
        for seat in 1..players {
            let config = NetConfig::memory(port()).with_parallel_proofs(parallel(seat));
            let node = Node::join(
                setup(config, &table.clock, seat + 1),
                test_name(seat + 1),
                vec![memory_addr(at)],
                None,
            )
            .unwrap();
            table.nodes.push(node);
            // One join at a time keeps seat numbers equal to node indexes.
            let n = usize::from(seat) + 1;
            table
                .until("the join", |s| {
                    s[..n].iter().all(|s| s.seats.len() == n && s.live)
                })
                .await;
        }
        table
    }

    async fn snapshots(&self) -> Vec<Snapshot> {
        let mut all = Vec::new();
        for node in &self.nodes {
            all.push(node.snapshot().await.unwrap());
        }
        all
    }

    /// Polls every node until `done` holds.
    async fn until(&self, what: &str, done: impl Fn(&[Snapshot]) -> bool) -> Vec<Snapshot> {
        until(&self.nodes, what, done).await
    }

    async fn start(&self) {
        self.nodes[0].submit(RoomInput::Start).unwrap();
        self.until("the deal", |s| s.iter().all(playing)).await;
    }

    async fn play_hand(&self, hand: u32) {
        play_hand(&self.nodes, hand).await;
    }
}

/// Every seated node in turn shows its card until the hand after `hand` is dealt.
async fn play_hand(nodes: &[Node], hand: u32) {
    loop {
        let all = until(nodes, "a snapshot", |_| true).await;
        if all.iter().all(|s| s.hand_number > hand && playing(s)) {
            return;
        }
        let turn = all
            .iter()
            .position(|s| playing(s) && s.hand_number == hand && !s.legal_actions.is_empty());
        match turn {
            Some(i) => {
                let show = HighCardAction::Show.to_bytes().unwrap();
                assert!(all[i].legal_actions.contains(&show));
                let len = all[i].log_len;
                nodes[i].act(show).unwrap();
                until(&nodes[i..=i], "the action", |s| s[0].log_len > len).await;
            }
            None => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
}

async fn until(nodes: &[Node], what: &str, done: impl Fn(&[Snapshot]) -> bool) -> Vec<Snapshot> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(240);
    loop {
        let mut all = Vec::new();
        for node in nodes {
            all.push(node.snapshot().await.unwrap());
        }
        if done(&all) {
            return all;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}: {all:#?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn playing(s: &Snapshot) -> bool {
    s.phase == Some(Phase::Playing) && !s.awaiting_dealer
}

fn agree(all: &[Snapshot]) -> bool {
    all.iter()
        .all(|s| s.log_len == all[0].log_len && s.head == all[0].head && s.state_hash.is_some())
        && all.iter().all(|s| s.state_hash == all[0].state_hash)
}

/// The removal `node` is told of when its seat is removed.
async fn removed(node: &mut Node) -> Removal {
    match event(node, |e| matches!(e, NodeEvent::Removed(_))).await {
        NodeEvent::Removed(removal) => removal,
        _ => unreachable!(),
    }
}

/// Seat 2's removal in hand 1 for `reason`, as every node reports it.
fn seat_2_removed(reason: RemovalReason) -> Vec<Removal> {
    vec![Removal {
        seat: Seat(2),
        hand: 1,
        was_host: false,
        reason,
    }]
}

/// The next event matching `want`, failing after a deadline.
async fn event(node: &mut Node, want: impl Fn(&NodeEvent) -> bool) -> NodeEvent {
    let wait = async {
        loop {
            match node.next_event().await {
                Some(e) if want(&e) => return e,
                Some(_) => {}
                None => panic!("the node stopped"),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(240), wait)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_peers_join_play_and_agree() {
    let table = Table::new(3).await;
    let all = table.snapshots().await;
    assert!(all[0].host && !all[1].host);
    assert_eq!(all[0].connected, 2);
    assert!(all.iter().all(|s| s.room_id == all[0].room_id));
    assert_eq!(
        all.iter().map(|s| s.seat).collect::<Vec<_>>(),
        [Some(Seat(0)), Some(Seat(1)), Some(Seat(2))]
    );

    table.start().await;
    // Each seat sees its own card, from its own session, and no other.
    let all = table.until("agreement", agree).await;
    let views: Vec<HighCardView> = all
        .iter()
        .map(|s| decode(s.view.as_ref().unwrap(), "view").unwrap())
        .collect();
    let own: Vec<_> = views.iter().map(|v| v.own_card.unwrap()).collect();
    assert!(own[0] != own[1] && own[1] != own[2] && own[0] != own[2]);
    assert!(views.iter().all(|v| v.shown.is_empty()));

    table.play_hand(1).await;
    table.play_hand(2).await;
    let all = table.until("agreement", agree).await;
    assert_eq!(all[0].hand_number, 3);
    assert!(all.iter().all(|s| s.removed.is_empty()));
    // Every voter co-signed each hand end; every node holds the same checkpoint.
    let all = table
        .until("the checkpoints", |all| {
            all.iter()
                .all(|s| s.checkpoint.is_some() && s.checkpoint == all[0].checkpoint)
        })
        .await;
    let cp = all[0].checkpoint.clone().unwrap();
    assert!(cp.checkpoint.seq < all[0].log_len);
    assert_eq!(cp.sigs.len(), 3);
    for node in table.nodes {
        node.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peers_with_parallel_proofs_on_and_off_agree() {
    // The host and seat 2 prove on their logic threads alone, seat 1 on every core.
    let table = Table::with_parallel_proofs(3, settings(), |seat| seat == 1).await;
    table.start().await;
    table.play_hand(1).await;
    let all = table.until("agreement", agree).await;
    assert!(all.iter().all(|s| s.removed.is_empty()));
    for node in table.nodes {
        node.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_peer_pauses_the_room_and_reconnects() {
    let table = Table::new(3).await;
    table.start().await;
    table.nodes[2].set_offline(true).unwrap();
    let all = table
        .until("the disconnect", |s| {
            s[..2].iter().all(|s| {
                s.disconnected == seats(&[2]) && matches!(s.phase, Some(Phase::Paused { .. }))
            })
        })
        .await;
    assert_eq!(all[0].connected, 1);
    assert!(!all[2].live);

    table.nodes[2].set_offline(false).unwrap();
    table
        .until("the reconnect", |s| {
            agree(s) && s.iter().all(|s| s.disconnected.is_empty() && playing(s))
        })
        .await;
    table.play_hand(1).await;
    table.until("agreement", agree).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_seat_is_timed_out_banned_and_the_game_goes_on() {
    let mut table = Table::new(3).await;
    table.start().await;
    table.nodes[2].set_offline(true).unwrap();
    until(&table.nodes[..2], "the disconnect", |s| {
        s.iter().all(|s| s.rejoin_waits.len() == 1)
    })
    .await;
    table.clock.advance(Duration::from_secs(61));
    let timed_out = seat_2_removed(RemovalReason::TimedOut {
        after: Duration::from_secs(60),
    });
    until(&table.nodes[..2], "the timeout", |s| {
        s.iter().all(|s| {
            s.removed == seats(&[2])
                && s.removals == timed_out
                && s.phase == Some(Phase::HandAborted)
        })
    })
    .await;

    // Back online, the removed peer is shown the log, sees its removal and why, and stops;
    // the host then blocks it.
    table.nodes[2].set_offline(false).unwrap();
    assert_eq!(vec![removed(&mut table.nodes[2]).await], timed_out);
    let all = until(&table.nodes[..2], "the ban", |s| s[0].connected == 1).await;
    assert_eq!(all[0].seats, seats(&[0, 1]));

    table.nodes[0].submit(RoomInput::NextHand).unwrap();
    let all = until(&table.nodes[..2], "the next hand", |s| {
        s.iter().all(|s| s.hand_number == 2 && playing(s))
    })
    .await;
    assert_eq!(all[0].seats, seats(&[0, 1]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bad_dealer_message_gets_its_sender_kicked() {
    let mut table = Table::new(3).await;
    table.start().await;
    let hand = table.nodes[2].snapshot().await.unwrap().hand_number;
    table.nodes[2]
        .submit(RoomInput::Dealer {
            hand,
            body: vec![0xff; 3],
        })
        .unwrap();
    let rejected = event(&mut table.nodes[2], |e| {
        matches!(
            e,
            NodeEvent::Rejected {
                input: "dealer message",
                ..
            }
        )
    })
    .await;
    assert!(matches!(rejected, NodeEvent::Rejected { .. }));
    // The kicked peer is told (it applies its own kick) before it is disconnected. The
    // evidence is named by its kind only: these bytes are no dealer message at all.
    let cheated = seat_2_removed(RemovalReason::Cheated(EvidenceKind::Unreadable));
    assert_eq!(vec![removed(&mut table.nodes[2]).await], cheated);
    let all = until(&table.nodes[..2], "the kick", |s| {
        s.iter().all(|s| s.removed == seats(&[2])) && s[0].connected == 1
    })
    .await;
    assert!(all.iter().all(|s| s.removals == cheated));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_sending_an_illegal_move_is_kicked() {
    let mut table = Table::new(3).await;
    table.start().await;
    // An honest node will not even sign it.
    table.nodes[2].act(vec![0xff]).unwrap();
    let refused = event(&mut table.nodes[2], |e| {
        matches!(e, NodeEvent::Rejected { .. })
    })
    .await;
    assert!(matches!(refused, NodeEvent::Rejected { input: "act", .. }));
    // A cheating one does: the host rejects it, keeps it and the players kick its signer.
    table.nodes[2].cheat(RoomInput::Act(vec![0xff])).unwrap();
    let illegal = seat_2_removed(RemovalReason::IllegalMove);
    assert_eq!(vec![removed(&mut table.nodes[2]).await], illegal);
    let all = until(&table.nodes[..2], "the kick", |s| {
        s.iter().all(|s| s.removed == seats(&[2])) && s[0].connected == 1
    })
    .await;
    assert!(all.iter().all(|s| s.removals == illegal));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stalling_dealer_is_kicked() {
    let mut table = Table::new(3).await;
    table.nodes[2].hold_dealer(true).unwrap();
    table.nodes[0].submit(RoomInput::Start).unwrap();
    until(&table.nodes[..2], "the stall", |s| {
        s.iter().all(|s| {
            s.dealer_wait
                .as_ref()
                .is_some_and(|w| w.seats == seats(&[2]))
        })
    })
    .await;
    table.clock.advance(Duration::from_secs(61));
    let stalled = seat_2_removed(RemovalReason::Stalled {
        after: Duration::from_secs(60),
    });
    until(&table.nodes[..2], "the kick", |s| {
        s.iter()
            .all(|s| s.removed == seats(&[2]) && s.removals == stalled)
    })
    .await;
    assert_eq!(vec![removed(&mut table.nodes[2]).await], stalled);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_player_leaving_mid_game_is_removed_as_departed() {
    let mut table = Table::new(3).await;
    table.start().await;
    table.nodes[2].submit(RoomInput::Leave).unwrap();
    let left = seat_2_removed(RemovalReason::Left);
    assert_eq!(vec![removed(&mut table.nodes[2]).await], left);
    until(&table.nodes[..2], "the departure", |s| {
        s.iter().all(|s| {
            s.removed == seats(&[2]) && s.removals == left && s.phase == Some(Phase::HandAborted)
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_inputs_are_refused() {
    let mut table = Table::new(2).await;
    table.start().await;
    let before = table.snapshots().await;
    // Over the frame cap: refused before it is sent. (An honest node does not even sign
    // these moves, which the rules refuse.)
    table.nodes[1]
        .cheat(RoomInput::Act(vec![0; MAX_FRAME_BYTES]))
        .unwrap();
    let NodeEvent::Rejected { input, reason } = event(&mut table.nodes[1], |e| {
        matches!(e, NodeEvent::Rejected { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(input, "act");
    assert!(reason.contains("over the"), "{reason}");
    // Within a frame but over the envelope cap: the host refuses it.
    table.nodes[1]
        .cheat(RoomInput::Act(vec![0; MAX_ENVELOPE_BYTES]))
        .unwrap();
    let NodeEvent::Rejected { reason, .. } = event(&mut table.nodes[1], |e| {
        matches!(e, NodeEvent::Rejected { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert!(reason.contains("envelope"), "{reason}");
    // Nothing was logged and the peer is still connected.
    let all = table.until("agreement", agree).await;
    assert_eq!(all[0].log_len, before[0].log_len);
    assert!(all[1].live && all[0].connected == 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_joiner_tries_the_host_addresses_in_order() {
    let clock = ManualClock::new();
    let at = port();
    let host = Node::create(
        setup(NetConfig::memory(at), &clock, 1),
        test_name(1),
        settings(),
    )
    .unwrap();
    let addrs = vec![memory_addr(port()), memory_addr(at)];
    let peer = Node::join(
        setup(NetConfig::memory(0), &clock, 2),
        test_name(2),
        addrs,
        None,
    )
    .unwrap();
    let nodes = [host, peer];
    until(&nodes, "the join", |s| s.iter().all(|s| s.seats.len() == 2)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_joiner_checks_the_room_it_asked_for() {
    let clock = ManualClock::new();
    let (a, b) = (port(), port());
    let one = Node::create(
        setup(NetConfig::memory(a), &clock, 1),
        test_name(1),
        settings(),
    )
    .unwrap();
    let other = Node::create(
        setup(NetConfig::memory(b), &clock, 2),
        test_name(2),
        settings(),
    )
    .unwrap();
    let wanted = one.snapshot().await.unwrap().room_id;
    let mut peer = Node::join(
        setup(NetConfig::memory(0), &clock, 3),
        test_name(3),
        vec![memory_addr(b)],
        wanted,
    )
    .unwrap();
    let stopped = event(&mut peer, |e| matches!(e, NodeEvent::Stopped(_))).await;
    assert!(matches!(stopped, NodeEvent::Stopped(r) if r.contains("room")));
    assert_eq!(other.snapshot().await.unwrap().seats.len(), 1);
}

/// Joins a host listening on loopback through `pick`ed addresses only.
async fn join_over(pick: impl Fn(&Multiaddr) -> bool) {
    let clock = ManualClock::new();
    let mut config = NetConfig::memory(0);
    config.listen = manual_addrs(SocketAddr::from(([127, 0, 0, 1], 0))).to_vec();
    let host = Node::create(setup(config, &clock, 1), test_name(1), settings()).unwrap();
    let mut addrs = Vec::new();
    while addrs.is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
        addrs = host.listen_addrs().await.unwrap();
        addrs.retain(&pick);
    }
    let peer = Node::join(
        setup(NetConfig::memory(0), &clock, 2),
        test_name(2),
        addrs,
        None,
    )
    .unwrap();
    let nodes = [host, peer];
    until(&nodes, "the join", |s| s.iter().all(|s| s.seats.len() == 2)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peers_join_over_loopback_tcp() {
    join_over(|a| a.iter().any(|p| matches!(p, Protocol::Tcp(_)))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peers_join_over_loopback_quic() {
    join_over(|a| a.iter().any(|p| matches!(p, Protocol::QuicV1))).await;
}

/// Needs a LAN interface with multicast, so it does not run in CI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs mDNS multicast on a real network interface"]
async fn mdns_finds_a_host_on_the_lan() {
    let clock = ManualClock::new();
    let host = Node::create(
        setup(NetConfig::lan(0), &clock, 1),
        test_name(1),
        settings(),
    )
    .unwrap();
    let mut peer = Node::join(
        setup(NetConfig::lan(0), &clock, 2),
        test_name(2),
        Vec::new(),
        None,
    )
    .unwrap();
    let found = event(
        &mut peer,
        |e| matches!(e, NodeEvent::Discovered { peer, .. } if *peer == host.peer_id()),
    )
    .await;
    assert!(matches!(found, NodeEvent::Discovered { .. }));
}

fn spectate(at: u64, clock: &ManualClock, seed: u8) -> Node {
    Node::spectate(
        setup(NetConfig::memory(0), clock, seed),
        vec![memory_addr(at)],
        None,
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_spectator_follows_the_room_without_a_seat() {
    let mut table = Table::new(2).await;
    let watcher = spectate(table.at, &table.clock, 9);
    until(std::slice::from_ref(&watcher), "the follow", |s| s[0].live).await;
    table.start().await;
    table.play_hand(1).await;
    table.nodes.push(watcher);
    let all = table.until("agreement", agree).await;
    let watcher = &all[2];
    assert!(watcher.spectator && watcher.seat.is_none() && watcher.view.is_none());
    assert_eq!(watcher.seats, seats(&[0, 1]));
    // The watcher gets the game's public view (no face-down card), the players none.
    let public: HighCardView = decode(watcher.public_view.as_ref().unwrap(), "view").unwrap();
    assert_eq!(public.own_card, None);
    let seated: HighCardView = decode(all[0].view.as_ref().unwrap(), "view").unwrap();
    assert_eq!(public.shown, seated.shown);
    assert_eq!(public.winner, seated.winner);
    assert!(all[..2].iter().all(|s| s.public_view.is_none()));
    assert_eq!(all[0].connected, 2);
    let mut watcher = table.nodes.pop().unwrap();
    watcher.submit(RoomInput::Start).unwrap();
    let NodeEvent::Rejected { reason, .. } =
        event(&mut watcher, |e| matches!(e, NodeEvent::Rejected { .. })).await
    else {
        unreachable!()
    };
    assert!(reason.contains("spectator"), "{reason}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_connection_limit_refuses_excess_peers_but_keeps_seats_reserved() {
    // High card seats up to 10, so its rooms take at least 10 peers.
    let limit = ConnectionLimit::new(10).unwrap();
    let table = Table::with(
        2,
        RoomSettings {
            connection_limit: limit,
            ..settings()
        },
    )
    .await;
    table.start().await;
    // The host, the player and eight spectators fill the ten places.
    let mut watchers = Vec::new();
    for seed in 0..limit.peers() - 2 {
        watchers.push(spectate(table.at, &table.clock, 10 + seed));
    }
    until(&watchers, "the spectators", |s| s.iter().all(|s| s.live)).await;
    let mut extra = spectate(table.at, &table.clock, 30);
    let NodeEvent::Stopped(reason) =
        event(&mut extra, |e| matches!(e, NodeEvent::Stopped(_))).await
    else {
        unreachable!()
    };
    assert!(reason.contains("full"), "{reason}");
    assert!(matches!(
        extra.shutdown().await,
        Err(crate::NetError::RoomFull { limit: 10 })
    ));

    // An away player keeps its place: a newcomer is still refused, the player is not.
    table.nodes[1].set_offline(true).unwrap();
    until(&table.nodes[..1], "the disconnect", |s| {
        s[0].disconnected == seats(&[1])
    })
    .await;
    let mut extra = spectate(table.at, &table.clock, 31);
    event(&mut extra, |e| matches!(e, NodeEvent::Stopped(_))).await;
    table.nodes[1].set_offline(false).unwrap();
    table
        .until("the reconnect", |s| {
            agree(s) && s.iter().all(|s| s.disconnected.is_empty() && s.live)
        })
        .await;
    let all = table.snapshots().await;
    assert_eq!(all[0].connected, usize::from(limit.peers()) - 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_dropped_in_the_lobby_joins_again() {
    let mut table = Table::new(3).await;
    table.nodes[2].set_offline(true).unwrap();
    until(&table.nodes[..2], "the leave", |s| {
        s.iter().all(|s| s.seats == seats(&[0, 1]))
    })
    .await;
    table.nodes[2].set_offline(false).unwrap();
    event(&mut table.nodes[2], |e| matches!(e, NodeEvent::SeatLost)).await;
    let joined = event(&mut table.nodes[2], |e| {
        matches!(e, NodeEvent::Joined { .. })
    })
    .await;
    assert_eq!(joined, NodeEvent::Joined { seat: Seat(2) });
    table
        .until("the re-join", |s| {
            agree(s) && s.iter().all(|s| s.seats == seats(&[0, 1, 2]))
        })
        .await;
    table.start().await;
    table.play_hand(1).await;
    table.until("agreement", agree).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_browser_reads_a_room_at_an_address() {
    let table = Table::new(2).await;
    let mut browser = Browser::start(NetConfig::memory(0)).unwrap();
    browser
        .lookup(vec![memory_addr(port()), memory_addr(table.at)])
        .unwrap();
    let found = tokio::time::timeout(Duration::from_secs(60), browser.next_room())
        .await
        .unwrap()
        .unwrap();
    let host = table.nodes[0].snapshot().await.unwrap();
    assert_eq!(found.peer, table.nodes[0].peer_id());
    assert_eq!(Some(found.info.room_id), host.room_id);
    assert_eq!(found.info.game, GameId::new("high-card").unwrap());
    assert_eq!(found.info.phase, "lobby");
    assert_eq!(found.info.players, 2);
    assert_eq!(found.info.peers, 2);
    assert_eq!(
        found.info.connection_limit,
        ConnectionLimit::DEFAULT.peers()
    );
    browser.shutdown().await;
    // Browsing joined nothing.
    let all = table.until("agreement", agree).await;
    assert_eq!(all[0].seats, seats(&[0, 1]));
}

/// Needs a LAN interface with multicast, so it does not run in CI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs mDNS multicast on a real network interface"]
async fn mdns_browsing_finds_a_room_on_the_lan() {
    let clock = ManualClock::new();
    let host = Node::create(
        setup(NetConfig::lan(0), &clock, 1),
        test_name(1),
        settings(),
    )
    .unwrap();
    let mut browser = Browser::start(NetConfig::lan(0)).unwrap();
    let room = host.snapshot().await.unwrap().room_id;
    let found = loop {
        let found = tokio::time::timeout(Duration::from_secs(60), browser.next_room())
            .await
            .unwrap()
            .unwrap();
        if Some(found.info.room_id) == room {
            break found;
        }
    };
    assert_eq!(found.peer, host.peer_id());
    assert!(!found.addrs.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_room_is_created_only_with_a_limit_that_holds_a_full_table() {
    let clock = ManualClock::new();
    let low = RoomSettings {
        connection_limit: ConnectionLimit::new(9).unwrap(),
        ..settings()
    };
    let refused = Node::create(setup(NetConfig::memory(0), &clock, 1), test_name(1), low);
    assert!(
        matches!(&refused, Err(e) if e.to_string().contains("full table")),
        "{refused:?}"
    );
    let unknown = RoomSettings {
        game: GameId::new("no-such-game").unwrap(),
        ..settings()
    };
    assert!(Node::create(
        setup(NetConfig::memory(0), &clock, 1),
        test_name(1),
        unknown
    )
    .is_err());
}

/// Whether every node in `all` agrees, is live, and names `seat` the room's host.
fn hosted_by(all: &[Snapshot], seat: u8) -> bool {
    agree(all)
        && all
            .iter()
            .all(|s| s.live && s.room_host == Some(Seat(seat)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_host_drops_mid_hand_and_the_next_seat_takes_over() {
    let mut table = Table::new(3).await;
    table.start().await;
    table.nodes.remove(0).shutdown().await.unwrap();
    // Node `i` now holds seat `i + 1`.
    let all = table
        .until("the takeover", |s| {
            hosted_by(s, 1) && s.iter().all(|s| s.disconnected == seats(&[0]))
        })
        .await;
    assert!(all[0].host && !all[1].host);
    assert!(matches!(all[0].phase, Some(Phase::Paused { .. })));
    let new_host = table.nodes[0].peer_id();
    let changed = event(&mut table.nodes[1], |e| {
        matches!(e, NodeEvent::HostChanged { .. })
    })
    .await;
    assert_eq!(changed, NodeEvent::HostChanged { peer: new_host });
    let changed = event(&mut table.nodes[0], |e| {
        matches!(e, NodeEvent::HostChanged { .. })
    })
    .await;
    assert_eq!(changed, NodeEvent::HostChanged { peer: new_host });

    // The new host times the old one out and the game goes on.
    table
        .until("the rejoin clocks", |s| {
            s.iter().all(|s| s.rejoin_waits.len() == 1)
        })
        .await;
    table.clock.advance(Duration::from_secs(61));
    table
        .until("the timeout", |s| {
            agree(s)
                && s.iter()
                    .all(|s| s.removed == seats(&[0]) && s.phase == Some(Phase::HandAborted))
        })
        .await;
    table.nodes[0].submit(RoomInput::NextHand).unwrap();
    table
        .until("the next hand", |s| {
            s.iter().all(|s| s.hand_number == 2 && playing(s))
        })
        .await;
    table.play_hand(2).await;
    let all = table.until("agreement", agree).await;
    assert_eq!(all[0].seats, seats(&[1, 2]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trimmed_logs_serve_late_joiners_rejoins_and_a_failover() {
    let mut table = Table::new(4).await;
    table.start().await;
    // Seat 3 leaves in hand 1; two more hands trim its departure out of every log.
    table.nodes[3].submit(RoomInput::Leave).unwrap();
    let left = vec![Removal {
        seat: Seat(3),
        hand: 1,
        was_host: false,
        reason: RemovalReason::Left,
    }];
    assert_eq!(vec![removed(&mut table.nodes[3]).await], left);
    table.nodes.pop().unwrap().shutdown().await.unwrap();
    table
        .until("the departure", |s| {
            s.iter()
                .all(|s| s.removals == left && s.phase == Some(Phase::HandAborted))
        })
        .await;
    let departed_at = table.snapshots().await[0].log_len - 1;
    table.nodes[0].submit(RoomInput::NextHand).unwrap();
    table
        .until("hand 2", |s| {
            s.iter().all(|s| s.hand_number == 2 && playing(s))
        })
        .await;
    table.play_hand(2).await;
    table.play_hand(3).await;
    let all = table
        .until("the trim", |s| {
            agree(s) && s.iter().all(|s| s.log_base > departed_at)
        })
        .await;
    // One hand of slack: the trim keeps hand 3 and the current hand 4.
    let cp = all[0].checkpoint.clone().unwrap();
    assert!(all[0].log_base <= cp.checkpoint.seq);

    // A late spectator starts from the snapshot and still sees why seat 3 is gone.
    let watcher = spectate(table.at, &table.clock, 9);
    table.nodes.push(watcher);
    let all = table
        .until("the late follow", |s| agree(s) && s[3].live)
        .await;
    assert_eq!(all[3].removals, left);
    assert_eq!(all[3].log_base, all[0].log_base);

    // A dropped player rejoins from the snapshot.
    table.nodes[2].set_offline(true).unwrap();
    until(&table.nodes[..2], "the drop", |s| {
        s.iter().all(|s| s.disconnected == seats(&[2]))
    })
    .await;
    table.nodes[2].set_offline(false).unwrap();
    table
        .until("the rejoin", |s| {
            agree(s) && s.iter().all(|s| s.disconnected.is_empty() && s.live)
        })
        .await;

    // The host drops; seat 1 takes over from its own trimmed log, and every node follows.
    table.nodes.remove(0).shutdown().await.unwrap();
    let all = table
        .until("the takeover", |s| {
            hosted_by(s, 1) && s.iter().all(|s| s.disconnected == seats(&[0]))
        })
        .await;
    assert!(all
        .iter()
        .all(|s| s.removals == left && s.log_base > departed_at));
    for node in table.nodes {
        node.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_host_drops_in_the_lobby_and_the_next_seat_hosts_the_game() {
    let mut table = Table::new(3).await;
    let watcher = spectate(table.at, &table.clock, 9);
    until(std::slice::from_ref(&watcher), "the follow", |s| s[0].live).await;
    table.nodes.remove(0).shutdown().await.unwrap();
    table.nodes.push(watcher);
    let all = table
        .until("the takeover", |s| {
            hosted_by(s, 1) && s.iter().all(|s| s.seats == seats(&[1, 2]))
        })
        .await;
    assert!(all[0].host && !all[1].host && all[2].spectator);

    // The new host starts the game; the spectator keeps following.
    table.nodes[0].submit(RoomInput::Start).unwrap();
    let players = &table.nodes[..2];
    until(players, "the deal", |s| s.iter().all(playing)).await;
    play_hand(players, 1).await;
    let all = table.until("agreement", agree).await;
    assert_eq!(all[2].hand_number, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn players_kick_a_stalling_host_and_the_next_seat_takes_over() {
    let table = Table::new(3).await;
    table.nodes[0].hold_dealer(true).unwrap();
    table.nodes[0].submit(RoomInput::Start).unwrap();
    let players = &table.nodes[1..];
    until(players, "the stall", |s| {
        s.iter().all(|s| {
            s.dealer_wait
                .as_ref()
                .is_some_and(|w| w.seats == seats(&[0]))
        })
    })
    .await;
    table.clock.advance(Duration::from_secs(61));
    let all = until(players, "the kick", |s| {
        hosted_by(s, 1) && s.iter().all(|s| s.removed == seats(&[0]))
    })
    .await;
    assert!(all[0].host);
    assert_eq!(all[0].phase, Some(Phase::HandAborted));

    table.nodes[1].submit(RoomInput::NextHand).unwrap();
    until(players, "the next hand", |s| {
        s.iter().all(|s| s.hand_number == 2 && playing(s))
    })
    .await;
    play_hand(players, 2).await;
    until(players, "agreement", agree).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn players_fail_over_from_a_host_sequencing_an_illegal_move_and_kick_it() {
    let mut table = Table::new(3).await;
    table.start().await;
    // The host sequences its own illegal move without applying it: the players reject it,
    // fail over to seat 1, and kick the old host with the move as evidence.
    table.nodes[0].cheat(RoomInput::Act(vec![0xff])).unwrap();
    for node in &mut table.nodes[1..] {
        let rejected = event(node, |e| matches!(e, NodeEvent::HostRejected { .. })).await;
        assert!(matches!(rejected, NodeEvent::HostRejected { .. }));
    }
    let players = &table.nodes[1..];
    let kicked = vec![Removal {
        seat: Seat(0),
        hand: 1,
        was_host: true,
        reason: RemovalReason::IllegalMove,
    }];
    let all = until(players, "the kick", |s| {
        hosted_by(s, 1)
            && s.iter()
                .all(|s| s.removed == seats(&[0]) && s.removals == kicked)
    })
    .await;
    assert!(all[0].host);
    assert_eq!(all[0].phase, Some(Phase::HandAborted));

    table.nodes[1].submit(RoomInput::NextHand).unwrap();
    until(players, "the next hand", |s| {
        s.iter().all(|s| s.hand_number == 2 && playing(s))
    })
    .await;
    play_hand(players, 2).await;
    until(players, "agreement", agree).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_returning_host_steps_down_and_rejoins_as_a_player() {
    let mut table = Table::new(3).await;
    table.start().await;
    table.nodes[0].set_offline(true).unwrap();
    until(&table.nodes[1..], "the takeover", |s| {
        hosted_by(s, 1) && s.iter().all(|s| s.disconnected == seats(&[0]))
    })
    .await;

    // Back online, the old host finds the room's new host, steps down, replaces its log
    // with the new host's and reconnects; the hand goes on.
    table.nodes[0].set_offline(false).unwrap();
    let new_host = table.nodes[1].peer_id();
    let changed = event(&mut table.nodes[0], |e| {
        matches!(e, NodeEvent::HostChanged { .. })
    })
    .await;
    assert_eq!(changed, NodeEvent::HostChanged { peer: new_host });
    let all = table
        .until("the reconnect", |s| {
            hosted_by(s, 1) && s.iter().all(|s| s.disconnected.is_empty() && playing(s))
        })
        .await;
    assert!(!all[0].host && all[1].host);
    assert_eq!(all[0].seats, seats(&[0, 1, 2]));
    table.play_hand(1).await;
    table.until("agreement", agree).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_joiner_takes_a_pending_seat_and_plays_from_the_next_hand() {
    let mut table = Table::new(2).await;
    table.start().await;
    let mut late = Node::join(
        setup(NetConfig::memory(port()), &table.clock, 3),
        test_name(3),
        vec![memory_addr(table.at)],
        None,
    )
    .unwrap();
    let joined = event(&mut late, |e| matches!(e, NodeEvent::Joined { .. })).await;
    assert_eq!(joined, NodeEvent::Joined { seat: Seat(2) });
    table.nodes.push(late);
    // Pending until the hand boundary: the current hand goes on between the two seats.
    let all = table.until("the pending seat", agree).await;
    assert!(all.iter().all(|s| s.seats == seats(&[0, 1])));
    assert!(all[2].legal_actions.is_empty());
    play_hand(&table.nodes[..2], 1).await;
    table
        .until("the next hand", |s| {
            agree(s) && s.iter().all(|s| s.seats == seats(&[0, 1, 2]) && playing(s))
        })
        .await;
    table.play_hand(2).await;
    table.until("agreement", agree).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_host_swaps_seats_in_the_lobby_and_everyone_plays_from_them() {
    let mut table = Table::new(3).await;
    // The host moves itself to the last seat: it still hosts and sequences from there.
    table.nodes[0]
        .submit(RoomInput::SwapSeats(Seat(0), Seat(2)))
        .unwrap();
    let all = table
        .until("the swap", |s| {
            let first = |s: &Snapshot| s.names.get(&Seat(0)).map(ToString::to_string);
            s.iter().all(|s| first(s) == Some(test_name(3).to_string()))
        })
        .await;
    assert_eq!(
        all.iter().map(|s| s.seat).collect::<Vec<_>>(),
        [Some(Seat(2)), Some(Seat(1)), Some(Seat(0))]
    );
    assert!(all[0].host && all.iter().all(|s| s.room_host == Some(Seat(2))));
    // A player's own input is signed as its new seat; a non-host swap is refused.
    let player = &mut table.nodes[2];
    player
        .submit(RoomInput::SwapSeats(Seat(1), Seat(2)))
        .unwrap();
    let rejected = event(player, |e| matches!(e, NodeEvent::Rejected { .. })).await;
    assert!(
        format!("{rejected:?}").contains("seat 0 is not the host"),
        "{rejected:?}"
    );
    table.start().await;
    table.play_hand(1).await;
    let all = table.until("agreement", agree).await;
    assert_eq!(all[0].hand_number, 2);
    assert_eq!(all[2].seat, Some(Seat(0)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn players_join_under_their_names_and_equal_names_are_numbered() {
    let clock = ManualClock::new();
    let at = port();
    let name = |s| DisplayName::new(s).unwrap();
    let host = Node::create(
        setup(NetConfig::memory(at), &clock, 1),
        name("Achal"),
        settings(),
    );
    let mut nodes = vec![host.unwrap()];
    for (seed, chosen) in [(2, "achal"), (3, " Bea  ")] {
        let config = NetConfig::memory(port());
        let node = Node::join(
            setup(config, &clock, seed),
            name(chosen),
            vec![memory_addr(at)],
            None,
        );
        nodes.push(node.unwrap());
        let n = nodes.len();
        until(&nodes, "the join", |s| s.iter().all(|s| s.seats.len() == n)).await;
    }
    let all = until(&nodes, "agreement", agree).await;
    for s in &all {
        let shown: Vec<(Seat, String)> = s.names.iter().map(|(&k, v)| (k, v.to_string())).collect();
        assert_eq!(
            shown,
            [
                (Seat(0), "Achal".to_string()),
                (Seat(1), "achal (2)".to_string()),
                (Seat(2), "Bea".to_string()),
            ]
        );
    }
}

/// A host on loopback (QUIC and TCP on one free port) once it listens, and its port.
async fn loopback_host(clock: &ManualClock) -> (Node, u16) {
    let config = NetConfig::loopback(0);
    let host = Node::create(setup(config, clock, 1), test_name(1), settings()).unwrap();
    let mut addrs = Vec::new();
    while addrs.len() < 2 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        addrs = host.listen_addrs().await.unwrap();
    }
    let ports: Vec<u16> = addrs
        .iter()
        .filter_map(|a| {
            a.iter().find_map(|p| match p {
                Protocol::Tcp(n) | Protocol::Udp(n) => Some(n),
                _ => None,
            })
        })
        .collect();
    assert!(ports.iter().all(|&p| p == ports[0] && p != 0), "{addrs:?}");
    (host, ports[0])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_player_joins_by_an_invite_code_from_the_host_or_a_peer() {
    let clock = ManualClock::new();
    let (host, port) = loopback_host(&clock).await;
    let code = host.invite().await.unwrap().to_string();
    assert!(code.starts_with(INVITE_PREFIX));
    assert_eq!(code.len(), 35, "{code}");
    let invite: Invite = code.parse().unwrap();
    assert_eq!(invite.first(), SocketAddr::from(([127, 0, 0, 1], port)));
    assert_eq!(invite.second(), None);
    let room_id = host.snapshot().await.unwrap().room_id.unwrap();
    assert!(invite.room_prefix().matches(&room_id));
    assert_eq!(host.invite_with_second().await.unwrap(), invite);

    // A peer that joined by the invite learns the full room id and gives the same invite.
    let mut nodes = vec![host];
    for seed in [2, 3] {
        let setup = setup(NetConfig::memory(0), &clock, seed);
        let mut joiner = Node::join_invite(setup, test_name(seed), &invite).unwrap();
        let joined = event(&mut joiner, |e| matches!(e, NodeEvent::Joined { .. })).await;
        assert_eq!(
            joined,
            NodeEvent::Joined {
                seat: Seat(seed - 1)
            }
        );
        nodes.push(joiner);
        let n = nodes.len();
        until(&nodes, "the invited player", |s| {
            agree(s) && s.iter().all(|s| s.seats.len() == n)
        })
        .await;
    }
    let peer = nodes[1].snapshot().await.unwrap();
    assert_eq!(peer.room_id, Some(room_id));
    assert_eq!(nodes[1].invite().await.unwrap(), invite);

    let watcher = Node::spectate_invite(setup(NetConfig::memory(0), &clock, 4), &invite);
    let watcher = watcher.unwrap();
    until(std::slice::from_ref(&watcher), "the spectator", |s| {
        s[0].live
    })
    .await;
    assert!(watcher.snapshot().await.unwrap().spectator);
    assert_eq!(watcher.snapshot().await.unwrap().room_id, Some(room_id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invite_to_another_room_is_refused() {
    let clock = ManualClock::new();
    let (host, _) = loopback_host(&clock).await;
    let invite = host.invite().await.unwrap();
    let mut other = invite.room_prefix();
    other.0[9] ^= 1;
    let wrong = Invite::new(other, invite.first()).unwrap();
    let setup2 = setup(NetConfig::memory(0), &clock, 2);
    let mut peer = Node::join_invite(setup2, test_name(2), &wrong).unwrap();
    let stopped = event(&mut peer, |e| matches!(e, NodeEvent::Stopped(_))).await;
    assert!(matches!(stopped, NodeEvent::Stopped(r) if r.contains("room")));
    assert_eq!(host.snapshot().await.unwrap().seats.len(), 1);
    // A node that has not reached any room has no invite to give, nor has a host on the
    // memory transport (no IP address).
    let lost = Node::join(
        setup(NetConfig::memory(0), &clock, 3),
        test_name(3),
        vec![memory_addr(port())],
        None,
    );
    assert!(matches!(
        lost.unwrap().invite().await,
        Err(NetError::Invite(InviteError::NoRoom))
    ));
    let table = Table::new(1).await;
    assert!(matches!(
        table.nodes[0].invite().await,
        Err(NetError::Invite(InviteError::NoAddress))
    ));
}

mod internet;
