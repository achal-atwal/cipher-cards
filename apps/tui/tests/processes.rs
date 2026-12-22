//! `cipher-cards-bot` processes play over real loopback networking: the host opens a room and prints
//! its invite, the others join with it, and all play to the end. Every process must report
//! the same winner and the same final room state. Three play Bluff; four play Seep in two
//! partnerships; three play Bhabhi; three play a 3-2-5 match. Three play Bluff over the
//! internet path, meeting by room code through an `apps/relay` run in the test process.

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

const BOT: &str = env!("CARGO_BIN_EXE_cipher-cards-bot");
const PATIENCE: Duration = Duration::from_secs(150);

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// A child process, killed if the test ends early.
struct Bot {
    name: &'static str,
    child: Child,
    out: BufReader<ChildStdout>,
}

impl Drop for Bot {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn(name: &'static str, args: &[&str]) -> Result<Bot> {
    let mut child = Command::new(BOT)
        .args(["--profile", name, "--timeout", "120"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let out = BufReader::new(child.stdout.take().ok_or("no stdout")?);
    Ok(Bot { name, child, out })
}

/// Reads lines until one starts with `prefix`; returns the rest of it.
fn line(bot: &mut Bot, prefix: &str) -> Result<String> {
    let mut text = String::new();
    loop {
        text.clear();
        if bot.out.read_line(&mut text)? == 0 {
            return Err(format!("{} ended before printing {prefix}", bot.name).into());
        }
        if let Some(rest) = text.trim_end().strip_prefix(prefix) {
            return Ok(rest.to_owned());
        }
    }
}

/// Waits for the bot to exit successfully; returns its remaining output.
fn finish(bot: &mut Bot, deadline: Instant) -> Result<String> {
    loop {
        if let Some(status) = bot.child.try_wait()? {
            let mut rest = String::new();
            bot.out.read_to_string(&mut rest)?;
            return if status.success() {
                Ok(rest)
            } else {
                Err(format!("{} failed ({status}): {rest}", bot.name).into())
            };
        }
        if Instant::now() > deadline {
            return Err(format!("{} did not finish", bot.name).into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Every bot's result without its move count, and the moves made between them.
fn results(bots: &mut [&mut Bot], deadline: Instant) -> Result<(Vec<String>, usize)> {
    let mut results = Vec::new();
    let mut moves = 0;
    for bot in bots.iter_mut() {
        let output = finish(bot, deadline)?;
        let found =
            result(&output).ok_or_else(|| format!("{}: no result in {output:?}", bot.name))?;
        let (end, made) = found.rsplit_once(" moves=").ok_or("no move count")?;
        moves += made.parse::<usize>()?;
        results.push(end.to_owned());
    }
    Ok((results, moves))
}

fn result(output: &str) -> Option<&str> {
    output.lines().find_map(|line| line.strip_prefix("RESULT "))
}

#[test]
fn three_processes_play_bluff_to_the_same_end() -> Result<()> {
    let deadline = Instant::now() + PATIENCE;
    // The host proves on one thread, the joiners on every core: the same shuffles.
    let mut host = spawn(
        "Achal",
        &["--host", "--players", "3", "--no-parallel-proofs"],
    )?;
    let invite = line(&mut host, "INVITE ")?;
    assert!(invite.starts_with("CC1-"), "{invite}");
    let mut bea = spawn("Bea", &["--join", &invite, "--challenge"])?;
    let mut cy = spawn("Cy", &["--join", &invite])?;
    let (results, moves) = results(&mut [&mut host, &mut bea, &mut cy], deadline)?;
    // 52 cards over three seats: the winner leads at least five times, the others answer.
    assert!(moves >= 10, "{moves} moves: {results:?}");
    let first = &results[0];
    assert!(
        ["winner=Achal ", "winner=Bea ", "winner=Cy "]
            .iter()
            .any(|w| first.starts_with(w)),
        "{results:?}"
    );
    assert!(results.iter().all(|r| r == first), "{results:?}");
    Ok(())
}

#[test]
fn four_processes_play_seep_in_partnerships() -> Result<()> {
    let deadline = Instant::now() + PATIENCE;
    // A 50-point lead for the baazi keeps the game to a few deals.
    let mut host = spawn(
        "Achal",
        &[
            "--host",
            "--players",
            "4",
            "--game",
            "seep",
            "--choices",
            "1",
        ],
    )?;
    let invite = line(&mut host, "INVITE ")?;
    let mut bea = spawn("Bea", &["--join", &invite])?;
    let mut cy = spawn("Cy", &["--join", &invite])?;
    let mut dan = spawn("Dan", &["--join", &invite])?;
    let (results, moves) = results(&mut [&mut host, &mut bea, &mut cy, &mut dan], deadline)?;
    // A deal is 48 plays, each a card and then what it does, and a bid.
    assert!(moves >= 97, "{moves} moves: {results:?}");
    let first = &results[0];
    // Seats follow the order the joiners connect in, so either pair of players may be partners.
    let side = first
        .strip_prefix("winner=")
        .and_then(|rest| rest.split_once(' '))
        .and_then(|(side, _)| side.split_once('&'))
        .ok_or_else(|| format!("no winning side: {results:?}"))?;
    let players = ["Achal", "Bea", "Cy", "Dan"];
    assert!(
        side.0 != side.1 && players.contains(&side.0) && players.contains(&side.1),
        "{results:?}"
    );
    assert!(results.iter().all(|r| r == first), "{results:?}");
    Ok(())
}

#[test]
fn three_processes_play_bhabhi_until_one_is_left_holding_cards() -> Result<()> {
    let deadline = Instant::now() + PATIENCE;
    let mut host = spawn("Achal", &["--host", "--players", "3", "--game", "bhabhi"])?;
    let invite = line(&mut host, "INVITE ")?;
    let mut bea = spawn("Bea", &["--join", &invite])?;
    let mut cy = spawn("Cy", &["--join", &invite])?;
    let (results, moves) = results(&mut [&mut host, &mut bea, &mut cy], deadline)?;
    // The 52 cards are all played at least once.
    assert!(moves >= 52, "{moves} moves: {results:?}");
    let first = &results[0];
    // The two who got away, in order; the third lost.
    let away = first
        .strip_prefix("winner=")
        .and_then(|rest| rest.split_once(' '))
        .and_then(|(away, _)| away.split_once('&'))
        .ok_or_else(|| format!("nobody got away: {results:?}"))?;
    let players = ["Achal", "Bea", "Cy"];
    assert!(
        away.0 != away.1 && players.contains(&away.0) && players.contains(&away.1),
        "{results:?}"
    );
    assert!(results.iter().all(|r| r == first), "{results:?}");
    Ok(())
}

#[test]
fn three_processes_play_a_three_deal_match_of_three_two_five() -> Result<()> {
    let deadline = Instant::now() + PATIENCE;
    // The second "Deals in a match" choice: three deals, one with each quota.
    let mut host = spawn(
        "Achal",
        &[
            "--host",
            "--players",
            "3",
            "--game",
            "three-two-five",
            "--choices",
            "1",
        ],
    )?;
    let invite = line(&mut host, "INVITE ")?;
    let mut bea = spawn("Bea", &["--join", &invite])?;
    let mut cy = spawn("Cy", &["--join", &invite])?;
    let (results, moves) = results(&mut [&mut host, &mut bea, &mut cy], deadline)?;
    // Each deal is a trump call and 30 cards, plus a pull and a card back per card pulled.
    assert!(
        moves >= 3 * 31 && (moves - 3 * 31) % 2 == 0,
        "{moves} moves: {results:?}"
    );
    let first = &results[0];
    let leaders = first
        .strip_prefix("winner=")
        .and_then(|rest| rest.split_once(' '))
        .map(|(leaders, _)| leaders)
        .ok_or_else(|| format!("no winner: {results:?}"))?;
    assert!(
        leaders
            .split('&')
            .all(|name| ["Achal", "Bea", "Cy"].contains(&name)),
        "{results:?}"
    );
    assert!(results.iter().all(|r| r == first), "{results:?}");
    Ok(())
}

/// An `apps/relay` on loopback TCP in `runtime`, and its address (with its peer id).
fn start_relay(runtime: &tokio::runtime::Runtime) -> Result<(relay::Relay, String)> {
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let loopback = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
    let settings = relay::Settings {
        listen: vec![relay::addrs_at(loopback, port)[0].clone()],
        ..relay::Settings::new(port, &[loopback])
    };
    let key = libp2p::identity::Keypair::generate_ed25519();
    let relay = runtime.block_on(relay::Relay::start(key, settings))?;
    let addr = relay
        .addrs()
        .first()
        .ok_or("the relay has no address")?
        .to_string();
    Ok((relay, addr))
}

#[test]
fn three_processes_meet_by_room_code_through_a_relay_and_play_bluff() -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let (relay, addr) = start_relay(&runtime)?;
    let online = ["--internet", "--relay", &addr, "--bootstrap", &addr];
    let deadline = Instant::now() + PATIENCE;
    let mut host = spawn(
        "Achal",
        &[&["--host", "--players", "3"][..], &online].concat(),
    )?;
    let code = line(&mut host, "CODE ")?;
    assert!(
        code.len() == 11 && code.as_bytes().get(5) == Some(&b'-'),
        "{code}"
    );
    // The code is on no LAN, so each joiner finds it on the relay's DHT.
    let join = [&["--join", code.as_str()][..], &online].concat();
    let mut bea = spawn("Bea", &[&join[..], &["--challenge"]].concat())?;
    let mut cy = spawn("Cy", &join)?;
    let (results, moves) = results(&mut [&mut host, &mut bea, &mut cy], deadline)?;
    assert!(moves >= 10, "{moves} moves: {results:?}");
    let first = &results[0];
    assert!(first.starts_with("winner="), "{results:?}");
    assert!(results.iter().all(|r| r == first), "{results:?}");
    runtime.block_on(relay.shutdown());
    Ok(())
}
