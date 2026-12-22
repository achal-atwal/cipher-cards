//! Several app instances in one process, each with its own network side, hosts on
//! loopback (an invite names an IP address) and the others dialing from the memory
//! transport's side: create, join by invite and from the LAN list, edit settings, swap
//! seats, start, play Bluff, Seep and Bhabhi to the end, watch and leave, driven by key presses as
//! a player would.

use std::time::{Duration, Instant};

use crate::app::{App, Effect, RoomScreen, Screen};
use crate::backend::{self, BackendConfig, Request, Update};
use crate::bot::Bot;
use crate::table::{bluff, BluffTable, Table};
use cipher_cards_core::Phase;
use cipher_cards_net::{Address, Browser, InternetConfig, Invite, NetConfig, RoomFound};
use cipher_cards_protocol::RoomInput;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::Terminal;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

const PATIENCE: Duration = Duration::from_secs(60);

struct Player {
    app: App,
    requests: UnboundedSender<Request>,
    updates: UnboundedReceiver<Update>,
    copied: Vec<String>,
}

impl Player {
    fn start(profile: &str, hosts: bool) -> Player {
        let config = BackendConfig {
            node: if hosts {
                NetConfig::loopback(0)
            } else {
                NetConfig::memory(0)
            },
            browse: NetConfig::memory(0),
            ..BackendConfig::lan(0)
        };
        Player::with(profile, config)
    }

    /// A player behind NAT (listening nowhere) whose internet play uses only `relay`, as
    /// relay and DHT node, without UPnP; codes are looked up for 1 s on the LAN and 10 s
    /// online.
    fn behind_nat(profile: &str, relay: &Address) -> Player {
        let mut node = NetConfig::memory(0);
        node.code_lookup_timeout = Duration::from_secs(10);
        let config = BackendConfig {
            node,
            browse: NetConfig::memory(0),
            internet: InternetConfig::new(vec![relay.clone()])
                .with_bootstrap(vec![relay.clone()])
                .with_upnp(false),
            lan_lookup: Duration::from_secs(1),
        };
        Player::with(profile, config)
    }

    fn with(profile: &str, config: BackendConfig) -> Player {
        let (requests, request_rx) = mpsc::unbounded_channel();
        let (update_tx, updates) = mpsc::unbounded_channel();
        tokio::spawn(backend::run(config, request_rx, update_tx));
        Player {
            app: App::new(cipher_cards_registry::all(), Some(profile.into())),
            requests,
            updates,
            copied: Vec::new(),
        }
    }

    fn apply(&mut self, effects: Vec<Effect>) -> Vec<Effect> {
        for effect in &effects {
            match effect {
                Effect::Net(request) => self.requests.send(request.clone()).unwrap(),
                Effect::Copy(text) => self.copied.push(text.clone()),
                Effect::Sound(_) | Effect::Quit => {}
            }
        }
        effects
    }

    fn press(&mut self, code: KeyCode) -> Vec<Effect> {
        let effects = self.app.on_key(KeyEvent::from(code));
        self.apply(effects)
    }

    fn presses(&mut self, code: KeyCode, times: usize) {
        for _ in 0..times {
            self.press(code);
        }
    }

    fn drain(&mut self) {
        while let Ok(update) = self.updates.try_recv() {
            let effects = self.app.on_update(update);
            self.apply(effects);
        }
    }

    fn room(&self) -> &RoomScreen {
        match &self.app.screen {
            Screen::Room(room) => room,
            other => panic!("not in a room: {other:?} ({:?})", self.app.status),
        }
    }

    fn names(&self) -> Vec<String> {
        match &self.app.screen {
            Screen::Room(RoomScreen {
                snapshot: Some(s), ..
            }) => s.names.values().map(|n| n.to_string()).collect(),
            _ => Vec::new(),
        }
    }

    fn render(&self) -> String {
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        terminal
            .draw(|f| {
                crate::view::draw(f, &self.app);
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }
}

async fn until(players: &mut [&mut Player], what: &str, done: impl Fn(&[&mut Player]) -> bool) {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    loop {
        for p in players.iter_mut() {
            p.drain();
        }
        if done(players) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}: {:?}",
            players.iter().map(|p| &p.app.status).collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn live(p: &Player) -> bool {
    matches!(&p.app.screen, Screen::Room(RoomScreen { snapshot: Some(s), invite: Some(_), .. }) if s.live)
}

fn table(p: &Player) -> Option<&BluffTable> {
    match &p.app.screen {
        Screen::Room(RoomScreen {
            table: Some(Table::Bluff(table)),
            ..
        }) => Some(table),
        _ => None,
    }
}

fn acting(p: &Player) -> bool {
    table(p).is_some_and(|t| t.my_turn())
}

fn ended(p: &Player) -> bool {
    matches!(phase(p), Some(Phase::Ended { .. }))
}

fn acted(effects: &[Effect]) -> bool {
    matches!(effects, [Effect::Net(Request::Submit(RoomInput::Act(_)))])
}

/// Leads up to four cards (claiming Aces), or passes.
fn take_turn(p: &mut Player) {
    let view = table(p).and_then(|t| t.view()).unwrap();
    let (leading, cards) = (view.leading, view.hand.len().min(4));
    let effects = if leading {
        p.presses(KeyCode::Left, 60);
        for i in 0..cards {
            if i > 0 {
                p.press(KeyCode::Right);
            }
            p.press(KeyCode::Char(' '));
        }
        p.press(KeyCode::Enter)
    } else {
        p.press(KeyCode::Char('p'))
    };
    assert!(acted(&effects), "{effects:?} ({:?})", p.app.status);
}

fn phase(p: &Player) -> Option<Phase> {
    match &p.app.screen {
        Screen::Room(RoomScreen {
            snapshot: Some(s), ..
        }) => s.phase.clone(),
        _ => None,
    }
}

/// Creates a Bluff room at High shuffle security as `alice`'s host.
async fn host(profile: &str) -> (Player, String) {
    let mut host = Player::start(profile, true);
    host.press(KeyCode::Char('c'));
    // Name, game, decks, shuffle: raise Low to High.
    host.presses(KeyCode::Down, 3);
    host.presses(KeyCode::Right, 2);
    let effects = host.press(KeyCode::Enter);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Net(Request::Create { .. })]
    ));
    until(&mut [&mut host], "the room", |p| live(p[0])).await;
    let invite = host.room().invite.clone().unwrap();
    (host, invite)
}

async fn lan_entry(invite: &str) -> RoomFound {
    let invite: Invite = invite.parse().unwrap();
    let mut browser = Browser::start(NetConfig::memory(0)).unwrap();
    browser.lookup(invite.addrs().to_vec()).unwrap();
    let found = tokio::time::timeout(PATIENCE, browser.next_room())
        .await
        .unwrap()
        .unwrap();
    browser.shutdown().await;
    found
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn players_create_join_set_up_and_start_a_room() {
    let (mut a, code) = host("Achal").await;
    let lobby = a.render();
    for text in [
        "Lobby: Bluff - 1 of 10 players",
        "Achal",
        "host, you",
        "CC1-",
    ] {
        assert!(lobby.contains(text), "{text:?} missing:\n{lobby}");
    }
    assert!(lobby.contains("High (128 rounds)"), "{lobby}");
    assert!(lobby.contains("s: settings   Enter: start"), "{lobby}");

    // B pastes the invite code.
    let mut b = Player::start("achal", false);
    b.press(KeyCode::Char('j'));
    b.presses(KeyCode::Down, 3);
    b.app.on_paste(&code);
    let effects = b.press(KeyCode::Enter);
    assert!(
        matches!(effects.last(), Some(Effect::Net(Request::Join { .. }))),
        "{effects:?}"
    );
    until(&mut [&mut a, &mut b], "B to join", |p| {
        p.iter().all(|p| p.names() == ["Achal", "achal (2)"])
    })
    .await;

    // C picks the room from the LAN list.
    let found = lan_entry(&code).await;
    let mut c = Player::start("Bea", false);
    c.press(KeyCode::Char('j'));
    c.app.on_update(Update::Found(found));
    let list = c.render();
    assert!(list.contains("Bluff - 2 players - lobby"), "{list}");
    c.presses(KeyCode::Down, 4);
    c.press(KeyCode::Enter);
    until(&mut [&mut a, &mut b, &mut c], "C to join", |p| {
        p.iter().all(|p| p.names().len() == 3 && live(p))
    })
    .await;

    // Every node shows the same invite, and a player can copy it.
    b.press(KeyCode::Char('i'));
    assert_eq!(b.copied, std::slice::from_ref(&code));
    let seen = b.render();
    assert!(seen.contains("Waiting for the host to start"), "{seen}");
    assert!(!seen.contains("s: settings"), "{seen}");
    assert!(b.press(KeyCode::Enter).is_empty());
    assert!(b.press(KeyCode::Char('s')).is_empty());

    // Any player can read the game's rules sources in the lobby.
    assert!(seen.contains("?: rules"), "{seen}");
    b.press(KeyCode::Char('?'));
    let rules = b.render();
    for text in [
        "Rules: Bluff",
        "2 to 10 players",
        "https://www.pagat.com/beating/doubt.html",
    ] {
        assert!(rules.contains(text), "{text:?} missing:\n{rules}");
    }
    b.press(KeyCode::Esc);
    assert!(!b.render().contains("Rules: Bluff"));

    // The host raises the stall timeout; every player sees it.
    a.press(KeyCode::Char('s'));
    a.presses(KeyCode::Down, 3);
    a.press(KeyCode::Right);
    assert!(a.render().contains("< 70 s >"));
    a.press(KeyCode::Enter);
    until(&mut [&mut a, &mut b, &mut c], "the new settings", |p| {
        p.iter().all(|p| p.render().contains("70 s"))
    })
    .await;
    assert!(c.render().contains("High (128 rounds)"));

    // The host starts; everyone is at the table.
    a.press(KeyCode::Enter);
    until(&mut [&mut a, &mut b, &mut c], "the game", |p| {
        p.iter()
            .all(|p| matches!(phase(p), Some(ph) if ph != Phase::Lobby))
    })
    .await;
    until(&mut [&mut a, &mut b, &mut c], "the deal", |p| {
        // 52 cards: 18 to the first seat, 17 to the others.
        p.iter().all(|p| {
            let screen = p.render();
            screen.contains("Your hand: 18 cards") || screen.contains("Your hand: 17 cards")
        })
    })
    .await;
    let table = b.render();
    for text in [
        "Table: Bluff",
        // The others around the table, the pile in the middle, the hand as cards.
        "╭▶ Achal ",
        "╭ Bea ",
        " Pile ",
        "┌───┐",
        "Achal",
        "Bea",
        "Waiting for Achal to lead",
    ] {
        assert!(table.contains(text), "{text:?} missing:\n{table}");
    }

    // B leaves mid-game: back on the Join screen, and the others see it away.
    b.press(KeyCode::Char('l'));
    assert!(matches!(b.app.screen, Screen::Join(_)));
    until(&mut [&mut a, &mut c], "B away", |p| {
        p.iter().all(|p| {
            matches!(&p.app.screen, Screen::Room(RoomScreen { snapshot: Some(s), .. })
                if s.disconnected.contains(cipher_cards_core::Seat(1)))
        })
    })
    .await;
    let away = a.render();
    for text in [
        "╭ achal (2) ",
        "away",
        "Paused: waiting for achal (2) to rejoin",
    ] {
        assert!(away.contains(text), "{text:?} missing:\n{away}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watcher_follows_and_a_wrong_invite_returns_to_join() {
    let (mut a, code) = host("Host").await;
    let mut w = Player::start("w", false);
    w.press(KeyCode::Char('j'));
    w.press(KeyCode::Down);
    w.press(KeyCode::Char(' '));
    w.presses(KeyCode::Down, 2);
    w.app.on_paste(&code);
    w.press(KeyCode::Enter);
    until(&mut [&mut a, &mut w], "the watcher", |p| live(p[1])).await;
    let watching = w.render();
    assert!(
        watching.contains("You are watching without a seat."),
        "{watching}"
    );
    assert!(watching.contains("Host"), "{watching}");
    assert!(watching.contains("j: take a seat"), "{watching}");
    assert_eq!(a.names(), ["Host"]);

    // The watcher takes a seat under its profile name, through the room it watched.
    let effects = w.press(KeyCode::Char('j'));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Net(Request::Join { name: Some(_), .. })]
        ),
        "{effects:?}"
    );
    until(&mut [&mut a, &mut w], "the watcher's seat", |p| {
        p[0].names() == ["Host", "w"]
            && matches!(&p[1].app.screen, Screen::Room(RoomScreen { snapshot: Some(s), .. }) if !s.spectator && s.live && s.seat.is_some())
    })
    .await;
    assert!(!w.render().contains("j: take a seat"));
    assert!(w.press(KeyCode::Char('j')).is_empty());

    // An invite naming another room at the same host is refused, back on the Join screen.
    let invite: Invite = code.parse().unwrap();
    let other = Invite::new(cipher_cards_protocol::RoomId([9; 32]), invite.first())
        .unwrap()
        .to_string();
    let mut x = Player::start("Xena", false);
    x.press(KeyCode::Char('j'));
    x.presses(KeyCode::Down, 3);
    x.app.on_paste(&other);
    x.press(KeyCode::Enter);
    until(&mut [&mut x], "the refusal", |p| {
        matches!(p[0].app.screen, Screen::Join(_))
    })
    .await;
    let status = x.app.status.clone().unwrap_or_default();
    assert!(status.contains("room"), "{status}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watcher_takes_a_seat_for_the_next_hand_mid_game() {
    let (mut a, code) = host("Achal").await;
    let mut b = Player::start("Bea", false);
    b.press(KeyCode::Char('j'));
    b.presses(KeyCode::Down, 3);
    b.app.on_paste(&code);
    b.press(KeyCode::Enter);
    until(&mut [&mut a, &mut b], "B to join", |p| {
        p.iter().all(|p| p.names().len() == 2 && live(p))
    })
    .await;
    a.press(KeyCode::Enter);
    until(&mut [&mut a, &mut b], "A to lead", |p| acting(p[0])).await;

    let mut w = Player::start("Cy", false);
    w.press(KeyCode::Char('j'));
    w.press(KeyCode::Down);
    w.press(KeyCode::Char(' '));
    w.presses(KeyCode::Down, 2);
    w.app.on_paste(&code);
    w.press(KeyCode::Enter);
    until(&mut [&mut a, &mut b, &mut w], "the watcher", |p| {
        live(p[2]) && p[2].room().at_table()
    })
    .await;
    // The watcher sees the table from its public view: both players' counts and the pile,
    // with every hand face down.
    until(&mut [&mut a, &mut b, &mut w], "the watcher's table", |p| {
        p[2].render().contains(" Pile ")
    })
    .await;
    let watching = w.render();
    for text in [
        "You are watching: every hand stays hidden",
        "Achal · 26 cards",
        "Bea",
        "26 cards",
        "Waiting for Achal to lead",
        "j: take a seat",
    ] {
        assert!(watching.contains(text), "{text:?} missing:\n{watching}");
    }
    assert!(!watching.contains("On your turn"), "{watching}");
    for face in ['♠', '♥', '♦', '♣'] {
        assert!(!watching.contains(face), "{face} drawn:\n{watching}");
    }
    // At the table `j` takes a seat rather than acting at the table.
    let effects = w.press(KeyCode::Char('j'));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Net(Request::Join { name: Some(_), .. })]
        ),
        "{effects:?}"
    );
    until(&mut [&mut a, &mut b, &mut w], "a pending seat", |p| {
        let pending = |p: &Player| match &p.app.screen {
            Screen::Room(RoomScreen {
                snapshot: Some(s), ..
            }) => s.pending.len() == 1 && s.seats.len() == 2,
            _ => false,
        };
        pending(p[0])
            && pending(p[2])
            && p[2].room().snapshot.as_ref().is_some_and(|s| !s.spectator)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn players_and_watchers_are_told_who_was_removed_and_why() {
    let (mut a, code) = host("Achal").await;
    let mut players = Vec::new();
    for name in ["Bea", "Cy"] {
        let mut p = Player::start(name, false);
        p.press(KeyCode::Char('j'));
        p.presses(KeyCode::Down, 3);
        p.app.on_paste(&code);
        p.press(KeyCode::Enter);
        players.push(p);
    }
    let [mut b, mut c] = <[Player; 2]>::try_from(players).ok().unwrap();
    until(&mut [&mut a, &mut b, &mut c], "B and C to join", |p| {
        p.iter().all(|p| p.names().len() == 3 && live(p))
    })
    .await;
    a.press(KeyCode::Enter);
    until(&mut [&mut a, &mut b, &mut c], "A to lead", |p| acting(p[0])).await;
    let mut w = Player::start("Dev", false);
    w.press(KeyCode::Char('j'));
    w.press(KeyCode::Down);
    w.press(KeyCode::Char(' '));
    w.presses(KeyCode::Down, 2);
    w.app.on_paste(&code);
    w.press(KeyCode::Enter);
    until(&mut [&mut a, &mut w], "the watcher", |p| {
        live(p[1]) && p[1].room().at_table()
    })
    .await;

    // Cy leaves mid-game: told about itself, back off the room; the others and the watcher
    // see who left over the aborted hand.
    c.requests.send(Request::Submit(RoomInput::Leave)).unwrap();
    until(&mut [&mut c], "C's removal", |p| {
        !matches!(p[0].app.screen, Screen::Room(_))
    })
    .await;
    assert_eq!(c.app.status.as_deref(), Some("You left the game."));
    let banner = "Cy left the game. The hand was aborted";
    until(&mut [&mut a, &mut b, &mut w], "the departure", |p| {
        p.iter().all(|p| p.render().contains(banner))
    })
    .await;

    // Bea leaves too, too few are left, and the results list both departures.
    b.requests.send(Request::Submit(RoomInput::Leave)).unwrap();
    until(&mut [&mut a, &mut w], "the end", |p| {
        p.iter().all(|p| ended(p))
    })
    .await;
    for p in [&a, &w] {
        let results = p.render();
        for text in [
            "Cy left the game.",
            "Bea left the game.",
            "Too few players were left to go on.",
        ] {
            assert!(results.contains(text), "{text:?} missing:\n{results}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_players_call_a_bluff_and_play_to_the_results() {
    let (mut a, code) = host("Achal").await;
    let mut b = Player::start("Bea", false);
    b.press(KeyCode::Char('j'));
    b.presses(KeyCode::Down, 3);
    b.app.on_paste(&code);
    b.press(KeyCode::Enter);
    until(&mut [&mut a, &mut b], "B to join", |p| {
        p.iter().all(|p| p.names().len() == 2 && live(p))
    })
    .await;
    a.press(KeyCode::Enter);
    until(&mut [&mut a, &mut b], "A to lead", |p| acting(p[0])).await;
    let start = a.render();
    for text in [
        "Your hand: 26 cards",
        "Your turn: pick cards",
        "Claim < Aces >",
    ] {
        assert!(start.contains(text), "{text:?} missing:\n{start}");
    }

    // A leads one card as an Ace; B calls bluff, and both see the card for a moment.
    a.press(KeyCode::Char(' '));
    assert!(acted(&a.press(KeyCode::Enter)));
    until(&mut [&mut a, &mut b], "B to answer", |p| acting(p[1])).await;
    assert!(b.render().contains("Your turn: play more Aces"));
    assert!(acted(&b.press(KeyCode::Char('b'))));
    until(&mut [&mut a, &mut b], "the reveal", |p| {
        p.iter().all(|p| p.render().contains("Shown: "))
    })
    .await;
    let reveal = b.render();
    assert!(
        reveal.contains("You called bluff on Achal (claimed Aces):"),
        "{reveal}"
    );
    let later = Instant::now() + bluff::REVEAL;
    for p in [&mut a, &mut b] {
        p.app.tick(later);
        let after = p.render();
        assert!(
            !after.contains("Shown: ") && after.contains("Last: "),
            "{after}"
        );
    }

    // Whoever leads plays four cards a turn, the other passes, until a hand is empty.
    for _ in 0..100 {
        until(&mut [&mut a, &mut b], "a turn or the end", |p| {
            p.iter().any(|p| acting(p)) || p.iter().all(|p| ended(p))
        })
        .await;
        if ended(&a) && ended(&b) {
            break;
        }
        let who = usize::from(!acting(&a));
        take_turn(if who == 0 { &mut a } else { &mut b });
        until(&mut [&mut a, &mut b], "the move", |p| !acting(p[who])).await;
    }
    until(&mut [&mut a, &mut b], "the end", |p| {
        p.iter().all(|p| ended(p))
    })
    .await;
    let winner = table(&a).and_then(|t| t.view()).and_then(|v| v.winner);
    let (won, lost, name) = match winner {
        Some(cipher_cards_core::Seat(0)) => (a.render(), b.render(), "Achal"),
        Some(_) => (b.render(), a.render(), "Bea"),
        None => panic!("no winner:\n{}", a.render()),
    };
    for (screen, text) in [
        (&won, "Results"),
        (&won, "You win!"),
        (&won, "Cards left:"),
        (&lost, &*format!("{name} wins!")),
        (&lost, "Enter or l: leave the room"),
    ] {
        assert!(screen.contains(text), "{text:?} missing:\n{screen}");
    }
    a.press(KeyCode::Enter);
    assert!(matches!(a.app.screen, Screen::Home(_)));
}

/// Creates a Seep room as the host, choosing the lead for a baazi and the baazis to win by
/// their index in the option lists.
async fn seep_host(profile: &str, lead: usize, baazis: usize) -> (Player, String) {
    let mut host = Player::start(profile, true);
    host.press(KeyCode::Char('c'));
    host.press(KeyCode::Down);
    host.press(KeyCode::Right);
    host.press(KeyCode::Down);
    host.presses(KeyCode::Right, lead);
    host.press(KeyCode::Down);
    host.presses(KeyCode::Right, baazis);
    let effects = host.press(KeyCode::Enter);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Net(Request::Create { .. })]
    ));
    until(&mut [&mut host], "the room", |p| live(p[0])).await;
    let invite = host.room().invite.clone().unwrap();
    (host, invite)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_players_play_seep_to_the_end() {
    let started = Instant::now();
    // A 50-point lead keeps each baazi short; two baazis make at least two deals.
    let (mut a, code) = seep_host("Achal", 1, 1).await;
    let lobby = a.render();
    for text in [
        "Seep",
        "Lead for a baazi",
        "50 points",
        "Baazis to win",
        "2",
    ] {
        assert!(lobby.contains(text), "{text:?} missing:\n{lobby}");
    }
    let mut b = Player::start("Bea", false);
    b.press(KeyCode::Char('j'));
    b.presses(KeyCode::Down, 3);
    b.app.on_paste(&code);
    b.press(KeyCode::Enter);
    until(&mut [&mut a, &mut b], "B to join", |p| {
        p.iter().all(|p| p.names().len() == 2 && live(p))
    })
    .await;
    a.press(KeyCode::Enter);
    // The last seat deals the first deal, so the first seat bids.
    until(&mut [&mut a, &mut b], "the bid", |p| {
        (p[0].render().contains("Your bid") || p[0].render().contains("No card above 8"))
            && p[1].render().contains("Waiting for Achal to bid")
    })
    .await;
    let bidding = b.render();
    assert!(bidding.contains("Waiting for Achal to bid"), "{bidding}");
    assert!(bidding.contains("Table: Seep"), "{bidding}");

    let mut bots = [Bot::new(false), Bot::new(false)];
    let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    let marks = [
        "Loose: ",
        "Bid: ",
        "Take ",
        "Build ",
        "Throw it on the floor",
        "-house",
        "Piles: ",
        " Last deal ",
        "Last to capture",
    ];
    // The bots play evenly, so a game can take many deals; a whole one is a few seconds.
    while started.elapsed() < Duration::from_secs(300) {
        for p in [&mut a, &mut b] {
            p.drain();
        }
        if ended(&a) && ended(&b) {
            break;
        }
        for (p, bot) in [&mut a, &mut b].into_iter().zip(bots.iter_mut()) {
            let keys = bot.keys(&p.app);
            if !keys.is_empty() {
                let screen = p.render();
                seen.extend(marks.iter().copied().filter(|m| screen.contains(m)));
            }
            for key in keys {
                p.press(key);
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    until(&mut [&mut a, &mut b], "the end", |p| {
        p.iter().all(|p| ended(p))
    })
    .await;
    for mark in ["Loose: ", "Bid: ", "Take ", "Piles: ", " Last deal "] {
        assert!(seen.contains(mark), "never saw {mark:?}: {seen:?}");
    }
    let results = [a.render(), b.render()];
    let won = results
        .iter()
        .filter(|r| r.contains("You win the game!"))
        .count();
    assert_eq!(won, 1, "{}\n{}", results[0], results[1]);
    for screen in &results {
        for text in [
            "Results",
            "The last deal:",
            "Card points",
            "Total",
            "Baazi to",
        ] {
            assert!(screen.contains(text), "{text:?} missing:\n{screen}");
        }
    }
    assert!(bots.iter().all(|b| b.moves() >= 24), "{seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_host_swaps_seats_to_pick_the_seep_partnerships() {
    let (mut a, code) = seep_host("Achal", 0, 0).await;
    let mut others: Vec<Player> = ["Bea", "Cy", "Dev"]
        .into_iter()
        .map(|name| Player::start(name, false))
        .collect();
    for (i, p) in others.iter_mut().enumerate() {
        p.press(KeyCode::Char('j'));
        p.presses(KeyCode::Down, 3);
        p.app.on_paste(&code);
        p.press(KeyCode::Enter);
        // One at a time, so they sit in this order.
        until(&mut [&mut a, p], "a join", |p| p[0].names().len() == i + 2).await;
    }
    let [b, c, d] = &mut others[..] else {
        unreachable!()
    };
    until(&mut [&mut a, b, c, d], "everyone", |p| {
        p.iter()
            .all(|p| p.names() == ["Achal", "Bea", "Cy", "Dev"] && live(p))
    })
    .await;
    let lobby = a.render();
    for text in [
        "Seats in order of play",
        "Achal                team A, host, you",
        "Bea                  team B",
        "Cy                   team A",
        "r: seats",
    ] {
        assert!(lobby.contains(text), "{text:?} missing:\n{lobby}");
    }
    // Only the host rearranges.
    assert!(b.press(KeyCode::Char('r')).is_empty());
    assert!(!b.render().contains("rearranging"));

    // Achal wants Cy as a partner: Bea (seat 1) and Cy (seat 2) swap.
    a.press(KeyCode::Char('r'));
    a.press(KeyCode::Down);
    a.press(KeyCode::Enter);
    assert!(a.render().contains("> 1  Bea"), "{}", a.render());
    // Picking the same seat again drops it; Esc closes without a swap.
    assert!(a.press(KeyCode::Enter).is_empty());
    assert!(!a.render().contains("> 1  Bea"));
    assert!(a.press(KeyCode::Esc).is_empty());
    assert!(!a.render().contains("rearranging"));
    a.press(KeyCode::Char('r'));
    a.press(KeyCode::Down);
    a.press(KeyCode::Enter);
    a.press(KeyCode::Down);
    let effects = a.press(KeyCode::Enter);
    assert_eq!(
        effects,
        [Effect::Net(Request::Submit(RoomInput::SwapSeats(
            cipher_cards_core::Seat(1),
            cipher_cards_core::Seat(2)
        )))]
    );
    until(&mut [&mut a, b, c, d], "the swap", |p| {
        p.iter().all(|p| p.names() == ["Achal", "Cy", "Bea", "Dev"])
    })
    .await;
    let lobby = b.render();
    for text in [
        "Cy                   team B",
        "Bea                  team A, you",
    ] {
        assert!(lobby.contains(text), "{text:?} missing:\n{lobby}");
    }

    // The game deals to the new seats and plays the new partnerships.
    a.press(KeyCode::Enter);
    // The host sequences the deal's last dealer report, so it reaches the bid before the
    // others have that entry: wait for every node, not just the host.
    until(&mut [&mut a, b, c, d], "the bid", |p| {
        (p[0].render().contains("Your bid") || p[0].render().contains("No card above 8"))
            && p[1..]
                .iter()
                .all(|p| p.render().contains("Waiting for Achal to bid"))
    })
    .await;
    let table = d.render();
    for text in ["Waiting for Achal to bid", "You & Cy", "Achal & Bea"] {
        assert!(table.contains(text), "{text:?} missing:\n{table}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_players_play_bhabhi_to_the_end_while_one_watches() {
    let started = Instant::now();
    let mut a = Player::start("Achal", true);
    a.press(KeyCode::Char('c'));
    a.press(KeyCode::Down);
    a.presses(KeyCode::Right, 2);
    let effects = a.press(KeyCode::Enter);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Net(Request::Create { .. })]
    ));
    until(&mut [&mut a], "the room", |p| live(p[0])).await;
    let code = a.room().invite.clone().unwrap();
    let lobby = a.render();
    for text in [
        "Bhabhi",
        "Last card wins a clean trick",
        "draw from the waste pile",
    ] {
        assert!(lobby.contains(text), "{text:?} missing:\n{lobby}");
    }
    let mut others: Vec<Player> = ["Bea", "Cy"]
        .into_iter()
        .map(|name| Player::start(name, false))
        .collect();
    for p in &mut others {
        p.press(KeyCode::Char('j'));
        p.presses(KeyCode::Down, 3);
        p.app.on_paste(&code);
        p.press(KeyCode::Enter);
    }
    let mut w = Player::start("Wes", false);
    w.press(KeyCode::Char('j'));
    w.press(KeyCode::Down);
    w.press(KeyCode::Char(' '));
    w.presses(KeyCode::Down, 2);
    w.app.on_paste(&code);
    w.press(KeyCode::Enter);
    let [b, c] = &mut others[..] else {
        unreachable!()
    };
    until(&mut [&mut a, b, c, &mut w], "everyone", |p| {
        p.iter().all(|p| live(p)) && p[..3].iter().all(|p| p.names().len() == 3)
    })
    .await;
    a.press(KeyCode::Enter);
    until(&mut [&mut a, b, c, &mut w], "the opening", |p| {
        p.iter().all(|p| p.render().contains("opens the game"))
    })
    .await;
    let watching = w.render();
    for text in [
        "Table: Bhabhi",
        "You are watching: every hand stays hidden",
        "Achal · 18 cards",
        "17 cards",
        "Whoever holds the A♠ opens the game with it",
    ] {
        assert!(watching.contains(text), "{text:?} missing:\n{watching}");
    }
    assert!(!watching.contains("Your hand"), "{watching}");

    let mut bots = [Bot::new(false), Bot::new(false), Bot::new(false)];
    let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    let marks = [
        "You hold the A♠",
        "First trick: to the waste pile",
        "Follow suit: play a ",
        "is a thulla and stops the trick",
        "played a thulla;",
        "everyone followed",
        "got away",
        "Waste ",
    ];
    while started.elapsed() < Duration::from_secs(300) {
        for p in [&mut a, &mut *b, &mut *c, &mut w] {
            p.drain();
        }
        if [&a, &*b, &*c, &w].iter().all(|p| ended(p)) {
            break;
        }
        let screen = w.render();
        seen.extend(marks.iter().copied().filter(|m| screen.contains(m)));
        assert!(
            !screen.contains("Your hand"),
            "the watcher got a hand:\n{screen}"
        );
        for (p, bot) in [&mut a, &mut *b, &mut *c].into_iter().zip(bots.iter_mut()) {
            let keys = bot.keys(&p.app);
            if !keys.is_empty() {
                let screen = p.render();
                seen.extend(marks.iter().copied().filter(|m| screen.contains(m)));
            }
            for key in keys {
                p.press(key);
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    until(&mut [&mut a, b, c, &mut w], "the end", |p| {
        p.iter().all(|p| ended(p))
    })
    .await;
    for mark in [
        "You hold the A♠",
        "First trick: to the waste pile",
        "Follow suit: play a ",
        "got away",
    ] {
        assert!(seen.contains(mark), "never saw {mark:?}: {seen:?}");
    }
    let results = [a.render(), b.render(), c.render()];
    let lost = results
        .iter()
        .filter(|r| r.contains("You lost: the last one holding cards."))
        .count();
    let away = results
        .iter()
        .filter(|r| r.contains("You got away!"))
        .count();
    assert_eq!(
        (lost, away),
        (1, 2),
        "{}\n{}\n{}",
        results[0],
        results[1],
        results[2]
    );
    let watched = w.render();
    for text in [
        "Results",
        "lost: the last one holding cards.",
        "Got away, in order:",
    ] {
        assert!(watched.contains(text), "{text:?} missing:\n{watched}");
    }
    assert!(bots.iter().all(|b| b.moves() >= 10), "{seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_players_play_a_three_two_five_match_while_one_watches() {
    let started = Instant::now();
    let mut a = Player::start("Achal", true);
    a.press(KeyCode::Char('c'));
    a.press(KeyCode::Down);
    a.presses(KeyCode::Right, 3);
    // Three deals instead of six.
    a.press(KeyCode::Down);
    a.press(KeyCode::Right);
    let effects = a.press(KeyCode::Enter);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Net(Request::Create { .. })]
    ));
    until(&mut [&mut a], "the room", |p| live(p[0])).await;
    let code = a.room().invite.clone().unwrap();
    let lobby = a.render();
    for text in [
        "3-2-5",
        "Deals in a match",
        "Under quota",
        "pull cards next deal",
    ] {
        assert!(lobby.contains(text), "{text:?} missing:\n{lobby}");
    }
    let mut others: Vec<Player> = ["Bea", "Cy"]
        .into_iter()
        .map(|name| Player::start(name, false))
        .collect();
    for p in &mut others {
        p.press(KeyCode::Char('j'));
        p.presses(KeyCode::Down, 3);
        p.app.on_paste(&code);
        p.press(KeyCode::Enter);
    }
    let mut w = Player::start("Wes", false);
    w.press(KeyCode::Char('j'));
    w.press(KeyCode::Down);
    w.press(KeyCode::Char(' '));
    w.presses(KeyCode::Down, 2);
    w.app.on_paste(&code);
    w.press(KeyCode::Enter);
    let [b, c] = &mut others[..] else {
        unreachable!()
    };
    until(&mut [&mut a, b, c, &mut w], "everyone", |p| {
        p.iter().all(|p| live(p)) && p[..3].iter().all(|p| p.names().len() == 3)
    })
    .await;
    a.press(KeyCode::Enter);
    until(&mut [&mut a, b, c, &mut w], "the trump call", |p| {
        p[0].render().contains("Name trump:")
            && p.iter().all(|p| p.render().contains("Naming trump"))
    })
    .await;
    let watching = w.render();
    for text in [
        "Table: 3-2-5",
        "You are watching: every hand stays hidden",
        "Achal · 0 of 5 tricks",
        "Deal 1 of 3",
        "Achal must take 5 and names trump on five cards",
    ] {
        assert!(watching.contains(text), "{text:?} missing:\n{watching}");
    }
    assert!(!watching.contains("Your hand"), "{watching}");

    let mut bots = [Bot::new(false), Bot::new(false), Bot::new(false)];
    let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    let marks = [
        "Name trump:",
        "Your lead: pick any card",
        "Follow suit: play a ",
        "Last trick: ",
        "Deal 2 of 3",
        "Deal 3 of 3",
        "Last deal: ",
        "Pick a card to pull",
        "Give a card back",
    ];
    while started.elapsed() < Duration::from_secs(300) {
        for p in [&mut a, &mut *b, &mut *c, &mut w] {
            p.drain();
        }
        if [&a, &*b, &*c, &w].iter().all(|p| ended(p)) {
            break;
        }
        let screen = w.render();
        seen.extend(marks.iter().copied().filter(|m| screen.contains(m)));
        assert!(
            !screen.contains("Your hand"),
            "the watcher got a hand:\n{screen}"
        );
        for (p, bot) in [&mut a, &mut *b, &mut *c].into_iter().zip(bots.iter_mut()) {
            let keys = bot.keys(&p.app);
            if !keys.is_empty() {
                let screen = p.render();
                seen.extend(marks.iter().copied().filter(|m| screen.contains(m)));
            }
            for key in keys {
                p.press(key);
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    until(&mut [&mut a, b, c, &mut w], "the end", |p| {
        p.iter().all(|p| ended(p))
    })
    .await;
    for mark in [
        "Name trump:",
        "Your lead: pick any card",
        "Last trick: ",
        "Deal 3 of 3",
    ] {
        assert!(seen.contains(mark), "never saw {mark:?}: {seen:?}");
    }
    let results = [a.render(), b.render(), c.render()];
    let won = results
        .iter()
        .filter(|r| r.contains("You won the match!") || r.contains("You share the match"))
        .count();
    assert!(won >= 1, "{}\n{}\n{}", results[0], results[1], results[2]);
    let watched = w.render();
    for text in ["Results", "the match", "Points after 3 deals:"] {
        assert!(watched.contains(text), "{text:?} missing:\n{watched}");
    }
    // 31 moves a deal, plus a pull and a give-back for each card pulled.
    let moves = bots.iter().map(Bot::moves).sum::<usize>();
    assert!(
        moves >= 3 * 31 && (moves - 3 * 31) % 2 == 0,
        "{moves}: {seen:?}"
    );
    if moves > 3 * 31 {
        for mark in ["Pick a card to pull", "Give a card back"] {
            assert!(seen.contains(mark), "never saw {mark:?}: {seen:?}");
        }
    }
}

/// An `apps/relay` on loopback TCP, and its address.
async fn start_relay() -> (relay::Relay, Address) {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let loopback = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
    let settings = relay::Settings {
        listen: vec![relay::addrs_at(loopback, port)[0].clone()],
        ..relay::Settings::new(port, &[loopback])
    };
    let relay = relay::Relay::start(libp2p::identity::Keypair::generate_ed25519(), settings)
        .await
        .unwrap();
    let addr = relay.addrs()[0].clone();
    (relay, addr)
}

fn online(p: &Player) -> bool {
    matches!(&p.app.screen, Screen::Room(room) if room.reach.internet && room.reach.relayed
        && room.snapshot.as_ref().is_some_and(|s| s.live))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn players_behind_nat_meet_by_room_code_over_the_internet() {
    let (relay, relay_addr) = start_relay().await;
    let mut host = Player::behind_nat("Achal", &relay_addr);
    host.press(KeyCode::Char('c'));
    // Past the last settings row to "Play over", switched to the internet.
    host.presses(KeyCode::Down, 30);
    host.press(KeyCode::Right);
    let effects = host.press(KeyCode::Enter);
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Net(Request::Create { internet: true, .. })]
        ),
        "{effects:?}"
    );
    until(&mut [&mut host], "the room online", |p| online(p[0])).await;
    let code = host
        .room()
        .snapshot
        .as_ref()
        .and_then(|s| s.room_code())
        .unwrap();
    let lobby = host.render();
    assert!(lobby.contains(&format!("Room code  {code}")), "{lobby}");
    assert!(
        lobby.contains("Online: friends anywhere join with it"),
        "{lobby}"
    );

    // Bea types the code in lower case without the dash; it is not on her network, so
    // her node goes online and finds it through the relay's DHT.
    let mut bea = Player::behind_nat("Bea", &relay_addr);
    bea.press(KeyCode::Char('j'));
    bea.presses(KeyCode::Down, 3);
    bea.app
        .on_paste(&code.to_string().to_lowercase().replace('-', ""));
    let effects = bea.press(KeyCode::Enter);
    assert!(
        matches!(
            effects.as_slice(),
            [_, Effect::Net(Request::Join { target: crate::backend::Target::Code(c), .. })] if *c == code
        ),
        "{effects:?}"
    );
    until(&mut [&mut host, &mut bea], "the join", |p| {
        p.iter().all(|p| p.names().len() == 2) && online(p[1])
    })
    .await;
    let lobby = host.render();
    assert!(
        lobby.contains("Bea") && lobby.contains("via relay"),
        "{lobby}"
    );
    let theirs = bea.render();
    assert!(
        theirs.contains("Achal") && theirs.contains("via relay"),
        "{theirs}"
    );
    bea.press(KeyCode::Char('l'));
    host.press(KeyCode::Char('l'));
    relay.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_room_code_found_nowhere_returns_to_join_and_says_so() {
    let (relay, relay_addr) = start_relay().await;
    let mut bea = Player::behind_nat("Bea", &relay_addr);
    bea.press(KeyCode::Char('j'));
    bea.presses(KeyCode::Down, 3);
    bea.app.on_paste("ABCDE-12345");
    bea.press(KeyCode::Enter);
    until(&mut [&mut bea], "the lookup's end", |p| {
        matches!(p[0].app.screen, Screen::Join(_))
            && p[0]
                .app
                .status
                .as_deref()
                .is_some_and(|s| s.starts_with("No room ABCDE-12345"))
    })
    .await;
    relay.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leaving_a_room_code_lookup_aborts_it_at_once() {
    let (relay, relay_addr) = start_relay().await;
    let mut bea = Player::behind_nat("Bea", &relay_addr);
    bea.press(KeyCode::Char('j'));
    bea.presses(KeyCode::Down, 3);
    bea.app.on_paste("ABCDE-12345");
    bea.press(KeyCode::Enter);
    until(&mut [&mut bea], "the online lookup", |p| {
        p[0].app
            .status
            .as_deref()
            .is_some_and(|s| s.contains("looking on the internet"))
    })
    .await;

    // Leave mid-lookup (10 s online): back on Join at once, and the backend takes the next
    // request at once instead of after the lookup.
    bea.press(KeyCode::Esc);
    assert!(matches!(bea.app.screen, Screen::Join(_)));
    bea.press(KeyCode::Esc);
    bea.press(KeyCode::Char('c'));
    let effects = bea.press(KeyCode::Enter);
    assert!(
        matches!(effects.as_slice(), [Effect::Net(Request::Create { .. })]),
        "{effects:?}"
    );
    let created = tokio::time::timeout(
        Duration::from_secs(5),
        until(&mut [&mut bea], "the new room", |p| {
            matches!(&p[0].app.screen, Screen::Room(room) if room.snapshot.as_ref().is_some_and(|s| s.live))
        }),
    )
    .await;
    assert!(created.is_ok(), "the lookup held up the create");

    // The aborted lookup never reports: no failure, no join, the room stays Bea's alone.
    tokio::time::sleep(Duration::from_secs(11)).await;
    bea.drain();
    assert!(
        matches!(&bea.app.screen, Screen::Room(room) if room.snapshot.as_ref().is_some_and(|s| s.live)),
        "{:?}",
        bea.app.status
    );
    assert!(!bea
        .app
        .status
        .as_deref()
        .is_some_and(|s| s.starts_with("No room")));
    assert_eq!(bea.names().len(), 1);
    bea.press(KeyCode::Char('l'));
    relay.shutdown().await;
}
