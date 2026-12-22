//! `cipher-cards-bot --profile <name> (--host --players <n> [--game <id>] [--choices <i,..>] | --join
//! <invite or room code>) [--internet [--relay <addr>].. [--bootstrap <addr>]..]
//! [--no-parallel-proofs]`: a headless
//! player for the multi-process tests. It runs the app and its network side like `tui` does,
//! over loopback, and presses keys from a script instead of a terminal. With `--internet` a
//! hosted room plays over the internet too and a room code is looked up online after 1 s on
//! this network (without UPnP: the bots share one machine).
//!
//! Standard output gets `INVITE <code>` and `CODE <room code>` once a hosted room is open, and
//! `RESULT winner=<names> state=<hash> moves=<n>` when the game ends (a Seep side's players
//! joined by `&`; at Bhabhi, everyone who got away, in order; at 3-2-5, the
//! players with the most points); never any cards. It exits 0 after the results, or non-zero on a timeout
//! or a failed join.

use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use cipher_cards_core::Phase;
use cipher_cards_net::{Address, InternetConfig, NetConfig, Snapshot};
use clap::Parser;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use tokio::sync::mpsc::{self, UnboundedSender};

use tui::app::{App, Effect, RoomScreen, Screen};
use tui::backend::{self, BackendConfig, Request};
use tui::bot::Bot;
use tui::table::Table;

/// A scripted CipherCards player.
#[derive(Debug, Parser)]
#[command(name = "cipher-cards-bot", about)]
struct Args {
    /// The display name.
    #[arg(long)]
    profile: String,
    /// Port to listen on (0: any free port).
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Create a room and start it once this many players sit.
    #[arg(long, requires = "host")]
    players: Option<usize>,
    /// The game to host, by id.
    #[arg(long, default_value = "bluff", requires = "host")]
    game: String,
    /// The game's option choices, by index in each option's list (e.g. `1,1`); the rest
    /// keep their defaults.
    #[arg(long, value_delimiter = ',', requires = "host")]
    choices: Vec<usize>,
    /// Host the room.
    #[arg(long, conflicts_with = "join")]
    host: bool,
    /// Join the room with this invite code or room code.
    #[arg(long)]
    join: Option<String>,
    /// Host over the internet too, and look a room code up online.
    #[arg(long)]
    internet: bool,
    /// A relay to reserve on in internet play (repeatable), as for `tui`.
    #[arg(long, value_name = "MULTIADDR", requires = "internet")]
    relay: Vec<Address>,
    /// A DHT node to find room codes through (repeatable), in place of the public ones.
    #[arg(long, value_name = "MULTIADDR", requires = "internet")]
    bootstrap: Vec<Address>,
    /// Run shuffle proofs on one thread, as for `tui`.
    #[arg(long)]
    no_parallel_proofs: bool,
    /// Call bluff on the first chance.
    #[arg(long)]
    challenge: bool,
    /// Give up after this many seconds.
    #[arg(long, default_value_t = 120)]
    timeout: u64,
}

/// How long to stay after the end, so the other players see it before this node goes.
const LINGER: Duration = Duration::from_secs(3);

/// How long a room code is looked for on this network (no mDNS here) before going online.
const LAN_LOOKUP: Duration = Duration::from_secs(1);

/// Internet play's settings from the flags, as in `tui` but without UPnP.
fn internet_config(args: &Args) -> InternetConfig {
    let internet = InternetConfig::public()
        .with_relays(args.relay.clone())
        .with_upnp(false);
    if args.bootstrap.is_empty() {
        internet
    } else {
        internet.with_bootstrap(args.bootstrap.clone())
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if !args.host && args.join.is_none() {
        bail!("give --host --players <n> or --join <invite or room code>");
    }
    let (request_tx, request_rx) = mpsc::unbounded_channel();
    let (update_tx, mut update_rx) = mpsc::unbounded_channel();
    let mut config = BackendConfig {
        node: NetConfig::loopback(args.port).with_parallel_proofs(!args.no_parallel_proofs),
        browse: NetConfig::memory(0),
        ..BackendConfig::lan(0)
    };
    if args.internet {
        config.internet = internet_config(&args);
        config.lan_lookup = LAN_LOOKUP;
    }
    let network = tokio::spawn(backend::run(config, request_rx, update_tx));
    let mut app = App::new(cipher_cards_registry::all(), Some(args.profile.clone()));
    app.internet = args.internet;
    let result = play(&args, &mut app, &request_tx, &mut update_rx).await;
    if let Some(status) = &app.status {
        let _ = writeln!(std::io::stderr(), "status: {status}");
    }
    let _ = request_tx.send(Request::Leave);
    drop(request_tx);
    let _ = network.await;
    result
}

async fn play(
    args: &Args,
    app: &mut App,
    requests: &UnboundedSender<Request>,
    updates: &mut mpsc::UnboundedReceiver<backend::Update>,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(args.timeout);
    let mut out = std::io::stdout();
    match &args.join {
        Some(code) => {
            press(app, requests, &[KeyCode::Char('j')]);
            press(app, requests, &[KeyCode::Down; 3]);
            app.on_paste(code);
            press(app, requests, &[KeyCode::Enter]);
        }
        None => {
            let game = app
                .games()
                .iter()
                .position(|g| g.meta().id().as_str() == args.game)
                .with_context(|| format!("no game {:?}", args.game))?;
            // The name, then the game row, then one row per option.
            press(app, requests, &[KeyCode::Char('c'), KeyCode::Down]);
            press(app, requests, &vec![KeyCode::Right; game]);
            for choice in &args.choices {
                press(app, requests, &[KeyCode::Down]);
                press(app, requests, &vec![KeyCode::Right; *choice]);
            }
            press(app, requests, &[KeyCode::Enter]);
        }
    }
    let mut bot = Bot::new(args.challenge);
    let mut invited = false;
    let mut coded = false;
    let mut started_at: Option<Instant> = None;
    let mut ticks = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            update = updates.recv() => {
                let effects = app.on_update(update.context("the network side stopped")?);
                send(requests, effects);
            }
            _ = ticks.tick() => {}
            _ = tokio::time::sleep_until(deadline) => bail!("timed out"),
        }
        let Screen::Room(room) = &app.screen else {
            bail!("left the room");
        };
        if let (false, Some(code)) = (invited, &room.invite) {
            if args.host {
                writeln!(out, "INVITE {code}")?;
                out.flush()?;
            }
            invited = true;
        }
        let Some(snapshot) = room.snapshot.as_deref() else {
            continue;
        };
        if let (false, true, Some(code)) = (coded, args.host, snapshot.room_code()) {
            writeln!(out, "CODE {code}")?;
            out.flush()?;
            coded = true;
        }
        if let Some(Phase::Ended { .. }) = snapshot.phase {
            writeln!(
                out,
                "RESULT {} moves={}",
                result(room, snapshot),
                bot.moves()
            )?;
            out.flush()?;
            tokio::time::sleep(LINGER).await;
            press(app, requests, &[KeyCode::Char('l')]);
            return Ok(());
        }
        let seated = snapshot.names.len();
        let ready = args.players.is_some_and(|n| seated >= n) && room.is_host() && room.in_lobby();
        // A start refused while the last joiner settles is tried again a moment later.
        if ready && started_at.is_none_or(|at| at.elapsed() > Duration::from_secs(1)) {
            started_at = Some(Instant::now());
            press(app, requests, &[KeyCode::Enter]);
        }
        let keys = bot.keys(app);
        press(app, requests, &keys);
    }
}

fn result(room: &RoomScreen, snapshot: &Snapshot) -> String {
    let winners = match &room.table {
        Some(Table::Bluff(table)) => table.view().and_then(|v| v.winner).into_iter().collect(),
        Some(Table::Seep(table)) => table
            .view()
            .and_then(|v| {
                let [a, b] = v.result.as_ref()?.after.baazis;
                v.teams.get(usize::from(b > a)).cloned()
            })
            .unwrap_or_default(),
        Some(Table::Bhabhi(table)) => table.view().map(|v| v.away.clone()).unwrap_or_default(),
        Some(Table::ThreeTwoFive(table)) => table
            .view()
            .and_then(|v| Some(v.result.as_ref()?.after.leaders()))
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let names: Vec<String> = winners
        .iter()
        .filter_map(|seat| snapshot.names.get(seat))
        .map(|n| n.to_string())
        .collect();
    let name = if names.is_empty() {
        "none".into()
    } else {
        names.join("&")
    };
    let state = snapshot
        .state_hash
        .map(|h| h.to_string())
        .unwrap_or_default();
    format!("winner={name} state={state}")
}

fn press(app: &mut App, requests: &UnboundedSender<Request>, keys: &[KeyCode]) {
    for key in keys {
        let effects = app.on_key(KeyEvent::from(*key));
        send(requests, effects);
    }
}

fn send(requests: &UnboundedSender<Request>, effects: Vec<Effect>) {
    for effect in effects {
        if let Effect::Net(request) = effect {
            let _ = requests.send(request);
        }
    }
}
