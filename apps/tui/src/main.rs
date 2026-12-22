//! `cipher-cards [--port <n>] [--profile <name>] [--internet] [--relay <addr>].. [--bootstrap
//! <addr>].. [--no-upnp] [--no-parallel-proofs] [--mute]
//! [--no-links] [--no-color] [--ascii] [--log <file>]`: the CipherCards terminal app.

use anyhow::Context;
use std::path::PathBuf;

use cipher_cards_net::diagnostics::log_to_file;
use cipher_cards_net::{Address, InternetConfig};
use clap::Parser;
use ratatui::crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event};
use ratatui::crossterm::execute;
use tokio::sync::mpsc;

use tui::app::{App, Effect};
use tui::backend::{self, BackendConfig, Request};
use tui::clipboard::{Clipboard, Copied};
use tui::links;
use tui::look::Look;
use tui::sound::Speaker;
use tui::view;

/// Card games with friends on the LAN or over the internet.
#[derive(Debug, Parser)]
#[command(name = "cipher-cards", version, about)]
struct Args {
    /// Port to listen on over QUIC and TCP (0: any free port). Give each instance on one
    /// device its own port.
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Name of this instance, to tell several on one device apart; also the default
    /// display name.
    #[arg(long)]
    profile: Option<String>,
    /// New rooms play over the internet too (Create's "Play over" row starts there).
    #[arg(long)]
    internet: bool,
    /// A relay to reserve on in internet play, ending in its /p2p/<id> (repeatable), such
    /// as an `apps/relay` a friend runs; public relays cut relayed games after a few
    /// minutes.
    #[arg(long, value_name = "MULTIADDR")]
    relay: Vec<Address>,
    /// A DHT node to find room codes through, ending in its /p2p/<id> (repeatable); replaces
    /// the public bootstrap nodes (an `apps/relay` is one).
    #[arg(long, value_name = "MULTIADDR")]
    bootstrap: Vec<Address>,
    /// Do not ask the router (UPnP) to forward the port in internet play.
    #[arg(long)]
    no_upnp: bool,
    /// Run shuffle proofs on one thread instead of one per core. Shuffles are the same
    /// either way, only slower.
    #[arg(long)]
    no_parallel_proofs: bool,
    /// Start with sound off (`m` toggles it).
    #[arg(long)]
    mute: bool,
    /// Show the rules sources' URLs as plain text only, without OSC 8 links (for
    /// terminals that print the escape; off by default for TERM=dumb and TERM=linux).
    #[arg(long)]
    no_links: bool,
    /// Draw without colours (also when NO_COLOR is set, and for TERM=dumb); bold, dim and
    /// reverse video still mark the turn, the cursor and the picks.
    #[arg(long)]
    no_color: bool,
    /// Draw with ASCII characters only (`+--+` cards, suits as S H D C), for terminals or
    /// fonts without box drawing or suit symbols (also for TERM=dumb).
    #[arg(long)]
    ascii: bool,
    /// Append diagnostics to this file (off by default; RUST_LOG filters them, default
    /// `info`). Never cards, keys or seeds; nothing is logged to the terminal.
    #[arg(long, value_name = "FILE")]
    log: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    // Before the terminal is taken over, so a bad path or filter is reported readably.
    if let Some(path) = &args.log {
        log_to_file(path, std::env::var("RUST_LOG").ok().as_deref())?;
        tracing::info!(version = env!("CARGO_PKG_VERSION"), "tui started");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let speaker = Speaker::open();
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    let result = runtime.block_on(run(&mut terminal, args, &speaker));
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

async fn run(
    terminal: &mut ratatui::DefaultTerminal,
    args: Args,
    speaker: &Speaker,
) -> anyhow::Result<()> {
    let (request_tx, request_rx) = mpsc::unbounded_channel();
    let (update_tx, mut update_rx) = mpsc::unbounded_channel();
    let network = tokio::spawn(backend::run(
        BackendConfig::lan(args.port)
            .with_internet(internet_config(&args))
            .with_parallel_proofs(!args.no_parallel_proofs),
        request_rx,
        update_tx,
    ));
    let (key_tx, mut key_rx) = mpsc::unbounded_channel();
    // Terminal input blocks, so it is read on a thread of its own; it ends with the app.
    std::thread::Builder::new()
        .name("terminal-input".into())
        .spawn(move || {
            while let Ok(event) = event::read() {
                if key_tx.send(event).is_err() {
                    break;
                }
            }
        })
        .context("starting the input thread")?;
    let mut app = App::new(cipher_cards_registry::all(), args.profile);
    app.sound_available = speaker.available();
    app.muted = args.mute;
    app.internet = args.internet;
    app.look = Look::detect(
        std::env::var("TERM").ok().as_deref(),
        std::env::var("NO_COLOR").ok().as_deref(),
        Look {
            color: !args.no_color,
            ascii: args.ascii,
        },
    );
    let mut clipboard = Clipboard::new();
    let hyperlinks = !args.no_links && links::supported(std::env::var("TERM").ok().as_deref());
    let mut ticks = tokio::time::interval(std::time::Duration::from_millis(250));
    loop {
        app.tick(std::time::Instant::now());
        let mut drawn = view::Drawn::default();
        terminal
            .draw(|frame| drawn = view::draw(frame, &app))
            .context("drawing")?;
        if let Some(max) = drawn.rules_limit {
            app.limit_rules(max);
        }
        if hyperlinks && !drawn.links.is_empty() {
            // A link the terminal cannot show is still on screen as plain text.
            let _ = links::emit(&mut std::io::stdout(), &drawn.links);
        }
        let effects = tokio::select! {
            event = key_rx.recv() => match event {
                Some(Event::Key(key)) => app.on_key(key),
                Some(Event::Paste(text)) => {
                    app.on_paste(&text);
                    Vec::new()
                }
                Some(_) => Vec::new(),
                None => vec![Effect::Quit],
            },
            update = update_rx.recv() => match update {
                Some(update) => app.on_update(update),
                None => vec![Effect::Quit],
            },
            _ = ticks.tick() => Vec::new(),
        };
        let mut quit = false;
        for effect in effects {
            match effect {
                Effect::Net(request) => {
                    let _ = request_tx.send(request);
                }
                Effect::Copy(text) => {
                    if clipboard.copy(&text, &mut std::io::stdout()) == Copied::System {
                        app.status = Some("Copied to the clipboard".into());
                    }
                }
                Effect::Sound(cue) => speaker.play(cue),
                Effect::Quit => quit = true,
            }
        }
        if quit {
            break;
        }
    }
    let _ = request_tx.send(Request::Leave);
    drop(request_tx);
    let _ = network.await;
    tracing::info!("tui quit");
    Ok(())
}

/// Internet play's settings from the flags: the public servers, plus `--relay`s, with
/// `--bootstrap` nodes in place of the public ones when given.
fn internet_config(args: &Args) -> InternetConfig {
    let internet = InternetConfig::public()
        .with_relays(args.relay.clone())
        .with_upnp(!args.no_upnp);
    if args.bootstrap.is_empty() {
        internet
    } else {
        internet.with_bootstrap(args.bootstrap.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELAY: &str =
        "/ip4/203.0.113.7/tcp/4001/p2p/12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN";

    #[test]
    fn without_internet_flags_the_public_servers_are_used() {
        let args = Args::try_parse_from(["cipher-cards"]).unwrap();
        assert!(!args.internet);
        let internet = internet_config(&args);
        assert_eq!(internet, InternetConfig::public());
        assert!(internet.upnp && internet.auto_relay && internet.relays.is_empty());
    }

    #[test]
    fn relay_bootstrap_and_upnp_flags_set_internet_play() {
        let args = Args::try_parse_from([
            "cipher-cards",
            "--internet",
            "--relay",
            RELAY,
            "--relay",
            RELAY,
            "--bootstrap",
            RELAY,
            "--no-upnp",
        ])
        .unwrap();
        assert!(args.internet);
        let internet = internet_config(&args);
        let relay: Address = RELAY.parse().unwrap();
        assert_eq!(internet.relays, vec![relay.clone(), relay.clone()]);
        assert_eq!(internet.bootstrap, vec![relay]);
        assert!(!internet.upnp && internet.auto_relay);
    }

    #[test]
    fn proofs_run_on_every_core_unless_turned_off() {
        let args = Args::try_parse_from(["cipher-cards"]).unwrap();
        assert!(!args.no_parallel_proofs);
        let args = Args::try_parse_from(["cipher-cards", "--no-parallel-proofs"]).unwrap();
        assert!(args.no_parallel_proofs);
        assert!(Args::try_parse_from(["cipher-cards", "--proof-threads", "4"]).is_err());
        let on = BackendConfig::lan(0);
        assert!(on.node.parallel_proofs);
        assert!(!on.with_parallel_proofs(false).node.parallel_proofs);
    }

    #[test]
    fn logging_is_off_unless_a_log_file_is_given() {
        let args = Args::try_parse_from(["cipher-cards"]).unwrap();
        assert_eq!(args.log, None);
        let args = Args::try_parse_from(["cipher-cards", "--log", "tui.log"]).unwrap();
        assert_eq!(args.log, Some(PathBuf::from("tui.log")));
        assert!(Args::try_parse_from(["cipher-cards", "--log"]).is_err());
    }

    #[test]
    fn the_log_file_gets_the_events_and_a_bad_filter_is_refused() {
        let path = std::env::temp_dir().join(format!("cipher-cards-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(log_to_file(&path, Some("tui=loud")).is_err());
        assert!(!path.exists());
        log_to_file(&path, Some("debug")).unwrap();
        tracing::debug!(seq = 7u64, "applied");
        tracing::trace!("below the filter");
        let logs = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(logs.contains("applied seq=7"), "{logs}");
        assert!(!logs.contains("below the filter"));
    }

    #[test]
    fn a_relay_that_is_not_a_multiaddr_is_refused() {
        assert!(Args::try_parse_from(["cipher-cards", "--relay", "203.0.113.7:4001"]).is_err());
    }
}
