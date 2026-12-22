//! The relay with real `cipher-cards-net` nodes over loopback TCP: nodes that do not listen
//! (as if behind NAT) reserve on it, find a room by its code on its DHT and play through
//! its circuits.

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

use cipher_cards_core::testing::{HighCard, HighCardOptions};
use cipher_cards_core::{
    Coins, ConnectionLimit, GameId, GamePlugin, RoomSettings, Seat, ShuffleRounds, StallTimeout,
};
use cipher_cards_net::{
    fresh_key, Address, InternetConfig, NetConfig, NetError, Node, NodeSetup, Route, Snapshot,
};
use cipher_cards_protocol::testing::test_name;
use libp2p::identity::Keypair;
use libp2p::multiaddr::Protocol;
use relay::{addrs_at, load_or_create_key, Limits, Relay, RelayEvent, Settings};

const PATIENCE: Duration = Duration::from_secs(120);

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn free_port() -> Result<u16> {
    let socket = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(socket.local_addr()?.port())
}

/// A relay on loopback TCP, reachable at `127.0.0.1`, and its TCP address.
async fn start_relay() -> Result<(Relay, Address)> {
    let port = free_port()?;
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let settings = Settings {
        listen: vec![addrs_at(loopback, port)[0].clone()],
        ..Settings::new(port, &[loopback])
    };
    let relay = Relay::start(Keypair::generate_ed25519(), settings).await?;
    let tcp = relay
        .addrs()
        .iter()
        .find(|a| a.iter().any(|p| matches!(p, Protocol::Tcp(_))))
        .ok_or("no TCP address")?
        .clone();
    Ok((relay, tcp))
}

/// A node that does not listen, using the relay for its relayed address and its DHT.
fn behind_nat(relay: &Address) -> Result<NodeSetup> {
    setup(nat_config(relay))
}

fn nat_config(relay: &Address) -> NetConfig {
    NetConfig::memory(0).with_internet(
        InternetConfig::new(vec![relay.clone()])
            .with_bootstrap(vec![relay.clone()])
            .with_upnp(false),
    )
}

fn setup(config: NetConfig) -> Result<NodeSetup> {
    let plugins: Vec<Box<dyn GamePlugin>> = vec![Box::new(HighCard::plugin())];
    Ok(NodeSetup::new(config, fresh_key()?, plugins))
}

fn settings() -> Result<RoomSettings> {
    Ok(RoomSettings {
        game: GameId::new("high-card")?,
        options: HighCardOptions {
            stake: Coins::new(10),
        }
        .to_bytes()?,
        starting_coins: Coins::new(100),
        rejoin_timeout_secs: 60,
        shuffle_rounds: Some(ShuffleRounds::MIN),
        stall_timeout: StallTimeout::DEFAULT,
        connection_limit: ConnectionLimit::DEFAULT,
    })
}

async fn until(nodes: &[&Node], what: &str, done: impl Fn(&[Snapshot]) -> bool) -> Result<()> {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    loop {
        let mut all = Vec::new();
        for node in nodes {
            all.push(node.snapshot().await?);
        }
        if done(&all) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("timed out waiting for {what}: {all:#?}").into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn relayed_addr(node: &Node) -> Result<()> {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !node
        .listen_addrs()
        .await?
        .iter()
        .any(|a| a.iter().any(|p| p == Protocol::P2pCircuit))
    {
        if tokio::time::Instant::now() >= deadline {
            return Err("no reservation".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

/// Reads relay events until one matches.
async fn event(relay: &mut Relay, what: &str, found: impl Fn(&RelayEvent) -> bool) -> Result<()> {
    let wait = async {
        while let Some(event) = relay.next_event().await {
            if found(&event) {
                return true;
            }
        }
        false
    };
    match tokio::time::timeout(PATIENCE, wait).await {
        Ok(true) => Ok(()),
        _ => Err(format!("the relay never reported {what}").into()),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn players_behind_nat_find_a_room_by_its_code_and_play_through_the_relay() {
    let (mut relay, addr) = start_relay().await.unwrap();
    let host = Node::create(
        behind_nat(&addr).unwrap(),
        test_name(1),
        settings().unwrap(),
    )
    .unwrap();
    relayed_addr(&host).await.unwrap();
    let host_id = host.peer_id();
    event(
        &mut relay,
        "the host's reservation",
        |e| matches!(e, RelayEvent::Reserved { peer, .. } if *peer == host_id),
    )
    .await
    .unwrap();
    let code = host.snapshot().await.unwrap().room_code().unwrap();
    let joiner = Node::join_code(behind_nat(&addr).unwrap(), test_name(2), code)
        .await
        .unwrap();
    let joiner_id = joiner.peer_id();
    until(&[&host, &joiner], "the join", |s| {
        s.iter().all(|s| s.live && s.seats.len() == 2)
    })
    .await
    .unwrap();
    event(&mut relay, "the joiner's circuit to the host", |e| {
        matches!(e, RelayEvent::CircuitOpened { src, dst } if *src == joiner_id && *dst == host_id)
    })
    .await.unwrap();
    // Neither node listens directly, so the room runs on the relay's circuit.
    let joined = joiner.snapshot().await.unwrap();
    assert_eq!(joined.routes, [(Seat(0), Route::Relayed)].into());
    host.submit(cipher_cards_protocol::RoomInput::Start)
        .unwrap();
    until(&[&host, &joiner], "the deal", |s| {
        s.iter().all(|s| s.hand_number == 1)
    })
    .await
    .unwrap();
    host.shutdown().await.unwrap();
    joiner.shutdown().await.unwrap();
    relay.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_code_nobody_hosts_is_not_found_on_the_relay() {
    let (relay, addr) = start_relay().await.unwrap();
    let mut config = nat_config(&addr);
    config.code_lookup_timeout = Duration::from_secs(3);
    let code = "ABCDE-12345".parse().unwrap();
    let refused = Node::join_code(setup(config).unwrap(), test_name(1), code).await;
    assert!(
        matches!(refused, Err(NetError::RoomNotFound { .. })),
        "{refused:?}"
    );
    relay.shutdown().await;
}

#[tokio::test]
async fn a_relay_without_a_public_address_does_not_start() {
    let settings = Settings::new(free_port().unwrap(), &[]);
    let refused = Relay::start(Keypair::generate_ed25519(), settings).await;
    let message = refused.err().unwrap().to_string();
    assert!(message.contains("public address"), "{message}");
}

/// A fresh path in the temp directory, removed when dropped.
struct TempPath(PathBuf);

impl TempPath {
    fn new(name: &str) -> Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "cipher-cards-relay-{name}-{}-{}",
            std::process::id(),
            free_port()?
        ));
        let _ = std::fs::remove_file(&path);
        Ok(TempPath(path))
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn the_key_file_keeps_the_relay_identity_across_restarts() {
    let path = TempPath::new("key").unwrap();
    let (first, created) = load_or_create_key(&path.0).unwrap();
    assert!(created);
    let (again, created) = load_or_create_key(&path.0).unwrap();
    assert!(!created);
    assert_eq!(first.public().to_peer_id(), again.public().to_peer_id());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path.0).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn a_file_that_is_not_a_key_is_refused() {
    let path = TempPath::new("garbage").unwrap();
    std::fs::write(&path.0, b"not a key").unwrap();
    let refused = load_or_create_key(&path.0).err().unwrap().to_string();
    assert!(refused.contains("not a relay key file"), "{refused}");
}

#[test]
fn settings_listen_everywhere_and_name_each_public_address() {
    let v4: IpAddr = "203.0.113.7".parse().unwrap();
    let v6: IpAddr = "2001:db8::7".parse().unwrap();
    let only_v4 = Settings::new(4001, &[v4]);
    let text = |addrs: &[Address]| addrs.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    assert_eq!(
        text(&only_v4.listen),
        ["/ip4/0.0.0.0/tcp/4001", "/ip4/0.0.0.0/udp/4001/quic-v1"]
    );
    assert_eq!(
        text(&only_v4.external),
        [
            "/ip4/203.0.113.7/tcp/4001",
            "/ip4/203.0.113.7/udp/4001/quic-v1"
        ]
    );
    let both = Settings::new(4001, &[v4, v6])
        .with_external(["/dns4/relay.example.com/tcp/4001".parse().unwrap()]);
    assert_eq!(both.listen.len(), 4);
    assert_eq!(
        text(&both.external)[2..],
        [
            "/ip6/2001:db8::7/tcp/4001",
            "/ip6/2001:db8::7/udp/4001/quic-v1",
            "/dns4/relay.example.com/tcp/4001"
        ]
    );
}

#[test]
fn game_limits_outlast_public_relays() {
    // Public relays cut a circuit after about 2 minutes and 128 KiB.
    let limits = Limits::default();
    assert!(limits.max_circuit_duration >= Duration::from_secs(60 * 60));
    assert!(limits.max_circuit_bytes >= 1 << 30);
    assert_eq!(Limits::default(), Limits::GAME);
}
