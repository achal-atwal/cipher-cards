//! The redaction rule (`crates/net/CONTEXT.md`): a whole mental-dealt game, a late
//! spectator joining from a trimmed log included, logged at every level, never writes a
//! card, a session key or a dealer seed.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cipher_cards_core::testing::{HighCard, HighCardAction, HighCardOptions};
use cipher_cards_core::{
    Coins, ConnectionLimit, GameId, GamePlugin, Phase, RoomSettings, ShuffleRounds, StallTimeout,
};
use cipher_cards_net::{fresh_key, Address, ManualClock, NetConfig, Node, NodeSetup, Snapshot};
use cipher_cards_protocol::testing::test_name;
use cipher_cards_protocol::RoomInput;
use libp2p::multiaddr::Protocol;
use tracing_subscriber::EnvFilter;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Every log line written so far.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    fn text(&self) -> String {
        let bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What a secret looks like in a log line: its bytes in hex (either case) and as a
/// `Debug` byte list (the first 8 bytes are enough to recognise it).
fn forms(secret: &[u8]) -> Vec<String> {
    let lower = hex(secret);
    let list = secret[..8]
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    vec![lower.to_uppercase(), lower, list]
}

/// Lines of `logs` that show a card or one of `secrets`.
fn leaks(logs: &str, secrets: &[Vec<u8>]) -> Vec<String> {
    let mut needles: Vec<String> = ["♣", "♦", "♥", "♠", "Clubs", "Diamonds", "Hearts", "Spades"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    needles.extend(["Card {".to_owned(), "rank:".to_owned()]);
    for secret in secrets {
        needles.extend(forms(secret));
    }
    logs.lines()
        .filter(|line| needles.iter().any(|n| line.contains(n.as_str())))
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_leak_check_finds_planted_secrets() {
    let key = [7u8; 32];
    let seed: Vec<u8> = (0..32).collect();
    let clean = "INFO node{peer=12D3KooW}: cipher_cards_net::driver: joined seat=seat 1";
    assert!(leaks(clean, &[key.to_vec(), seed.clone()]).is_empty());
    for planted in [
        "DEBUG shown card=A♠".to_owned(),
        "DEBUG Card { suit: Hearts, rank: Ten }".to_owned(),
        format!("TRACE key={}", hex(&key)),
        format!("TRACE seed={}", hex(&seed).to_uppercase()),
        "TRACE seed=[0, 1, 2, 3, 4, 5, 6, 7, 8]".to_owned(),
    ] {
        assert_eq!(
            leaks(&planted, &[key.to_vec(), seed.clone()]),
            vec![planted]
        );
    }
}

static NEXT_PORT: AtomicU64 = AtomicU64::new(47_000);

fn port() -> u64 {
    NEXT_PORT.fetch_add(1, Ordering::Relaxed)
}

fn memory_addr(port: u64) -> Address {
    Address::empty().with(Protocol::Memory(port))
}

fn plugins() -> Vec<Box<dyn GamePlugin>> {
    vec![Box::new(HighCard::plugin())]
}

/// Three seats of 100 coins paying 30 a hand: the room ends once a seat cannot cover the
/// stake, after a few hands.
fn settings() -> Result<RoomSettings> {
    Ok(RoomSettings {
        game: GameId::new("high-card")?,
        options: HighCardOptions {
            stake: Coins::new(30),
        }
        .to_bytes()?,
        starting_coins: Coins::new(100),
        rejoin_timeout_secs: 60,
        shuffle_rounds: Some(ShuffleRounds::MIN),
        stall_timeout: StallTimeout::DEFAULT,
        connection_limit: ConnectionLimit::DEFAULT,
    })
}

/// Node `n`'s setup on memory port `port`, with a fresh key and a fixed seed, both added
/// to `secrets`.
fn setup(port: u64, clock: &ManualClock, n: u8, secrets: &mut Vec<Vec<u8>>) -> Result<NodeSetup> {
    let key = fresh_key()?;
    let mut seed = [0u8; 32];
    for (i, byte) in (0u8..).zip(seed.iter_mut()) {
        *byte = i.wrapping_mul(29).wrapping_add(n.wrapping_mul(101));
    }
    secrets.push(key.to_bytes().to_vec());
    secrets.push(seed.to_vec());
    Ok(NodeSetup::new(NetConfig::memory(port), key, plugins())
        .with_clock(Arc::new(clock.clone()))
        .fixed_seed(seed))
}

async fn until(
    nodes: &[Node],
    what: &str,
    done: impl Fn(&[Snapshot]) -> bool,
) -> Result<Vec<Snapshot>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(240);
    loop {
        let mut all = Vec::new();
        for node in nodes {
            all.push(node.snapshot().await?);
        }
        if done(&all) {
            return Ok(all);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("timed out waiting for {what}").into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn ended(s: &Snapshot) -> bool {
    matches!(s.phase, Some(Phase::Ended { .. }))
}

fn playing(s: &Snapshot) -> bool {
    s.phase == Some(Phase::Playing) && !s.awaiting_dealer
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_whole_mental_game_logs_no_cards_keys_or_seeds() {
    let capture = Capture::default();
    let writer = capture.clone();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("debug,cipher_cards_net=trace"))
        .with_writer(move || writer.clone())
        .init();

    let clock = ManualClock::new();
    let mut secrets = Vec::new();
    let at = port();
    let host = Node::create(
        setup(at, &clock, 1, &mut secrets).unwrap(),
        test_name(1),
        settings().unwrap(),
    )
    .unwrap();
    let mut nodes = vec![host];
    for n in 2..=3u8 {
        let node = Node::join(
            setup(port(), &clock, n, &mut secrets).unwrap(),
            test_name(n),
            vec![memory_addr(at)],
            None,
        )
        .unwrap();
        nodes.push(node);
        let count = nodes.len();
        until(&nodes, "the join", |s| {
            s.iter().all(|s| s.seats.len() == count && s.live)
        })
        .await
        .unwrap();
    }
    nodes[0].submit(RoomInput::Start).unwrap();
    until(&nodes, "the deal", |s| s.iter().all(playing))
        .await
        .unwrap();

    // Every seat shows its card in turn, hand after hand, until the room ends; a spectator
    // joins once the logs are trimmed, from the snapshot.
    let show = HighCardAction::Show.to_bytes().unwrap();
    let mut watcher = None;
    loop {
        let all = until(&nodes, "a snapshot", |_| true).await.unwrap();
        if all.iter().all(ended) {
            break;
        }
        if watcher.is_none() && all[0].log_base > 0 {
            let spectator = Node::spectate(
                setup(port(), &clock, 9, &mut secrets).unwrap(),
                vec![memory_addr(at)],
                None,
            )
            .unwrap();
            until(std::slice::from_ref(&spectator), "the follow", |s| {
                s[0].live
            })
            .await
            .unwrap();
            watcher = Some(spectator);
        }
        let turn = all
            .iter()
            .position(|s| playing(s) && s.legal_actions.contains(&show));
        match turn {
            Some(i) => {
                let len = all[i].log_len;
                nodes[i].act(show.clone()).unwrap();
                until(&nodes[i..=i], "the action", |s| {
                    s[0].log_len > len || ended(&s[0])
                })
                .await
                .unwrap();
            }
            None => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
    let watcher = watcher.expect("the logs were trimmed before the room ended");
    let all = until(std::slice::from_ref(&watcher), "the end", |s| ended(&s[0]))
        .await
        .unwrap();
    assert!(all[0].log_base > 0);
    let hands = until(&nodes, "a snapshot", |_| true).await.unwrap()[0].hand_number;
    assert!(hands >= 3, "the game lasted {hands} hands");
    nodes.push(watcher);
    let peers: Vec<_> = nodes.iter().map(Node::peer_id).collect();
    for node in nodes {
        node.shutdown().await.unwrap();
    }

    let logs = capture.text();
    // Logging was on: every node's events, the trimming and the snapshot join are there.
    for peer in peers {
        assert!(logs.contains(&peer.to_string()), "no events of {peer}");
    }
    for event in [
        "hosting a new room",
        "joined",
        "sequenced",
        "checkpoint co-signed",
        "log trimmed",
        "trimmed: serving the snapshot",
        "snapshot fetched",
    ] {
        assert!(logs.contains(event), "no {event:?} in the logs");
    }
    let leaked = leaks(&logs, &secrets);
    assert!(leaked.is_empty(), "secrets in the logs: {leaked:#?}");
}
