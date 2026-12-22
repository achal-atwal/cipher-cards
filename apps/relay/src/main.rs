//! `cipher-cards-relay --public-ip <ip> [--port <n>] [--external <addr>] [--key <file>] [--log <file>]
//! [limits]`: a self-hostable relay and DHT server for CipherCards internet play.

use std::io::{self, Write as _};
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context as _};
use clap::Parser;
use libp2p::Multiaddr;
use relay::{load_or_create_key, log_to_file, Limits, Relay, RelayEvent, Settings, DEFAULT_PORT};

/// A relay and room-code (DHT) server for CipherCards internet play. Run it on a machine
/// with a public IP (or a forwarded port), then give players its address.
#[derive(Debug, Parser)]
#[command(name = "cipher-cards-relay", version, about)]
struct Args {
    /// The machine's public IP (repeat for IPv4 and IPv6). The relay names it in every
    /// reservation, so it must be reachable from the internet on --port.
    #[arg(long = "public-ip", value_name = "IP")]
    public_ips: Vec<IpAddr>,
    /// Another public address, for example `/dns4/relay.example.com/tcp/4001` (repeatable).
    #[arg(long, value_name = "MULTIADDR")]
    external: Vec<Multiaddr>,
    /// Port to listen on, over TCP and QUIC (UDP).
    #[arg(long, default_value_t = DEFAULT_PORT)]
    port: u16,
    /// The relay's identity, made on first start. Keep it: players' settings name the
    /// relay by the peer id it holds.
    #[arg(long, value_name = "FILE", default_value = "relay.key")]
    key: PathBuf,
    /// Relayed connections open at once.
    #[arg(long, default_value_t = Limits::GAME.max_circuits)]
    max_circuits: usize,
    /// Minutes one relayed connection may stay open.
    #[arg(long, default_value_t = Limits::GAME.max_circuit_duration.as_secs() / 60)]
    max_circuit_minutes: u64,
    /// MiB one relayed connection may carry.
    #[arg(long, default_value_t = Limits::GAME.max_circuit_bytes >> 20)]
    max_circuit_mib: u64,
    /// Peers that may hold a relayed address at once.
    #[arg(long, default_value_t = Limits::GAME.max_reservations)]
    max_reservations: usize,
    /// Append diagnostics to this file (off by default; RUST_LOG filters them, default
    /// `info`). Peer ids and addresses only: the relay sees nothing of a game.
    #[arg(long, value_name = "FILE")]
    log: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if args.public_ips.is_empty() && args.external.is_empty() {
        bail!("give the relay's public address: --public-ip <IP> or --external <MULTIADDR>");
    }
    if let Some(path) = &args.log {
        log_to_file(path, std::env::var("RUST_LOG").ok().as_deref())?;
    }
    let limits = Limits {
        max_reservations: args.max_reservations,
        max_circuits: args.max_circuits,
        max_circuit_duration: Duration::from_secs(args.max_circuit_minutes.saturating_mul(60)),
        max_circuit_bytes: args.max_circuit_mib.saturating_mul(1 << 20),
        ..Limits::GAME
    };
    let settings = Settings::new(args.port, &args.public_ips)
        .with_external(args.external)
        .with_limits(limits);
    let (key, created) = load_or_create_key(&args.key)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    runtime.block_on(run(key, settings, created, &args.key))
}

async fn run(
    key: libp2p::identity::Keypair,
    settings: Settings,
    created: bool,
    key_path: &std::path::Path,
) -> anyhow::Result<()> {
    let mut relay = Relay::start(key, settings).await?;
    let mut out = io::stdout().lock();
    let made = if created {
        "new identity saved to"
    } else {
        "identity from"
    };
    writeln!(
        out,
        "relay {} ({made} {})",
        relay.peer_id(),
        key_path.display()
    )?;
    writeln!(out, "players use as relay and DHT bootstrap node:")?;
    for addr in relay.addrs() {
        writeln!(out, "  {addr}")?;
    }
    drop(out);
    loop {
        tokio::select! {
            event = relay.next_event() => match event {
                Some(event) => log(&event)?,
                None => bail!("the relay stopped"),
            },
            stop = tokio::signal::ctrl_c() => {
                stop.context("waiting for Ctrl-C")?;
                relay.shutdown().await;
                return Ok(());
            }
        }
    }
}

fn log(event: &RelayEvent) -> io::Result<()> {
    let mut out = io::stdout().lock();
    match event {
        RelayEvent::Listening(addr) => writeln!(out, "listening on {addr}"),
        RelayEvent::Reserved {
            peer,
            renewed: false,
        } => writeln!(out, "reserved: {peer}"),
        RelayEvent::Reserved { renewed: true, .. } => Ok(()),
        RelayEvent::ReservationDenied { peer } => writeln!(out, "reservation refused: {peer}"),
        RelayEvent::ReservationEnded { peer } => writeln!(out, "reservation ended: {peer}"),
        RelayEvent::CircuitOpened { src, dst } => writeln!(out, "circuit {src} -> {dst}"),
        RelayEvent::CircuitDenied { src, dst } => {
            writeln!(out, "circuit refused: {src} -> {dst}")
        }
        RelayEvent::CircuitClosed { src, dst } => {
            writeln!(out, "circuit closed: {src} -> {dst}")
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logging_is_off_unless_a_log_file_is_given() {
        let args = Args::try_parse_from(["relay", "--public-ip", "203.0.113.7"]).unwrap();
        assert_eq!(args.log, None);
        let args =
            Args::try_parse_from(["relay", "--public-ip", "203.0.113.7", "--log", "relay.log"])
                .unwrap();
        assert_eq!(args.log, Some(PathBuf::from("relay.log")));
        assert!(Args::try_parse_from(["relay", "--log"]).is_err());
    }

    #[test]
    fn the_log_file_gets_the_events_and_a_bad_filter_is_refused() {
        let path =
            std::env::temp_dir().join(format!("cipher-cards-relay-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(log_to_file(&path, Some("relay=loud")).is_err());
        assert!(!path.exists());
        log_to_file(&path, None).unwrap();
        tracing::info!(peer = "12D3KooW", "reserved");
        tracing::debug!("below the default level");
        let logs = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(logs.contains("reserved") && logs.contains("peer=\"12D3KooW\""));
        assert!(!logs.contains("below the default level"));
    }
}
