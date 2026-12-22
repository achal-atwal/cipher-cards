//! Draws the [`App`] with Ratatui: a title line, the screen and a footer of keys and the
//! last status message.

use cipher_cards_core::{EndReason, GameMeta, Phase, Seat};
use cipher_cards_net::{Address, Invite, Removal, RemovalReason, RoomFound, Route, Snapshot};
use cipher_cards_registry::GameEntry;
use cipher_cards_session::EvidenceKind;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{
    code_hint, App, CreateScreen, JoinFocus, JoinScreen, Rearrange, RoomScreen, Screen, TextInput,
    HOME_MENU,
};
use crate::links::{Link, Rows};
use crate::settings::SettingsForm;
use crate::table::Table;

/// What a frame left for after drawing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Drawn {
    /// The links on screen, for [`crate::links::emit`].
    pub links: Vec<Link>,
    /// How far the open rules panel can scroll at this size (for [`App::limit_rules`]).
    pub rules_limit: Option<u16>,
}

/// Draws the whole app.
pub fn draw(frame: &mut Frame<'_>, app: &App) -> Drawn {
    let mut drawn = Drawn::default();
    let [title, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(5),
        Constraint::Length(2),
    ])
    .areas(frame.area());
    let mut heading = vec![Span::styled("CipherCards", Style::new().bold())];
    heading.push(Span::raw(format!("  {}", screen_name(app))));
    if let Some(profile) = &app.profile {
        heading.push(Span::raw(format!("  [profile {profile}]")).dim());
    }
    frame.render_widget(Line::from(heading), title);
    match &app.screen {
        Screen::Home(selected) => draw_home(frame, body, *selected),
        Screen::Create(create) => draw_create(frame, body, app, create, &mut drawn.links),
        Screen::Join(join) => draw_join(frame, body, app, join),
        Screen::Room(room) => draw_room(frame, body, app, room),
    }
    let rules = app.rules.zip(app.rules_game());
    if let Some((scroll, meta)) = &rules {
        let (links, limit) = draw_rules(frame, body, meta, *scroll);
        drawn.links = links;
        drawn.rules_limit = Some(limit);
    }
    let mut keys = match &app.screen {
        _ if rules.is_some() => "Up/Down, PgUp/PgDn: scroll   Esc or ?: close".to_owned(),
        Screen::Home(_) => "Up/Down, Enter: choose   c: create   j: join   q: quit".to_owned(),
        Screen::Create(create) => format!(
            "Up/Down: field   Left/Right: change   Enter: create   {}: rules   Esc: back",
            if create.on_name { "F1" } else { "?" }
        ),
        Screen::Join(_) => {
            "Up/Down: field   Space: watch only   Enter: join   Esc: back".to_owned()
        }
        Screen::Room(room) => {
            let mut keys = room_keys(room);
            if room.editing.is_none() && app.rules_game().is_some() {
                keys.push_str("   ?: rules");
            }
            keys
        }
    };
    let mutes = matches!(&app.screen, Screen::Home(_))
        || matches!(&app.screen, Screen::Room(room) if room.editing.is_none());
    if app.sound_available && mutes && rules.is_none() {
        keys.push_str(if app.muted {
            "   m: unmute"
        } else {
            "   m: mute"
        });
    }
    let status = app.status.clone().unwrap_or_default();
    frame.render_widget(
        Paragraph::new(vec![Line::from(keys).dim(), Line::from(status).italic()]),
        footer,
    );
    app.look.apply(frame.buffer_mut());
    drawn
}

/// Each source's title and URL, for the Create screen.
fn source_rows(meta: &GameMeta, width: u16) -> Rows {
    let mut rows = Rows::default();
    for source in meta.sources() {
        rows.text(Line::from(format!("- {}", source.title())));
        rows.url(source.url(), width, "  ");
    }
    rows
}

/// The game's rules panel: players, and each source with what was taken from it and its
/// link.
fn rules_rows(meta: &GameMeta, width: u16) -> Rows {
    let mut rows = Rows::default();
    let players = match (meta.min_players(), meta.max_players()) {
        (min, max) if min == max => format!("{min} players"),
        (min, max) => format!("{min} to {max} players"),
    };
    rows.text(Line::from(format!("{}: {players}", meta.name())).bold());
    rows.text(Line::from(""));
    rows.wrapped(
        "The rules follow these sources (links open in the browser where the terminal allows):",
        width,
        "",
        Style::new(),
    );
    for source in meta.sources() {
        rows.text(Line::from(""));
        rows.text(Line::from(format!("- {}", source.title())).bold());
        rows.url(source.url(), width, "  ");
        if !source.note().is_empty() {
            rows.wrapped(source.note(), width, "  ", Style::new().dim());
        }
    }
    rows
}

/// Draws the rules panel over `area`; returns its links and how far it can scroll.
fn draw_rules(frame: &mut Frame<'_>, area: Rect, meta: &GameMeta, scroll: u16) -> (Vec<Link>, u16) {
    let block = Block::bordered().title(format!(" Rules: {} ", meta.name()));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let rows = rules_rows(meta, inner.width);
    let limit =
        u16::try_from(rows.len().saturating_sub(usize::from(inner.height))).unwrap_or(u16::MAX);
    let (lines, links) = rows.place(inner, usize::from(scroll.min(limit)));
    frame.render_widget(Paragraph::new(lines), inner);
    (links, limit)
}

fn screen_name(app: &App) -> &'static str {
    match &app.screen {
        Screen::Home(_) => "Home",
        Screen::Create(_) => "Create a room",
        Screen::Join(_) => "Join a room",
        Screen::Room(room) => match room.snapshot.as_deref().and_then(|s| s.phase.as_ref()) {
            None => "Connecting",
            Some(Phase::Lobby) => "Lobby",
            Some(Phase::Ended { .. }) => "Results",
            Some(_) => "Table",
        },
    }
}

fn room_keys(room: &RoomScreen) -> String {
    if room.editing.is_some() {
        return "Up/Down: field   Left/Right: change   Enter: apply   Esc: cancel".into();
    }
    if room.rearrange.is_some() {
        return "Up/Down: seat   Enter: pick, then swap   Esc: done".into();
    }
    if room.at_table() {
        return match &room.table {
            _ if room.can_take_seat() => "j: take a seat   c: copy room code   l: leave".into(),
            Some(table) if !table.keys().is_empty() => table.keys().into(),
            _ => "c: copy room code   i: copy invite   l: leave".into(),
        };
    }
    if room.ended() {
        return "Enter or l: leave the room".into();
    }
    let mut keys = vec!["c: copy room code", "i: copy invite"];
    if room.can_take_seat() {
        keys.insert(0, "j: take a seat");
    }
    if room.is_host() && room.in_lobby() {
        keys.push("s: settings");
        if room.can_rearrange() {
            keys.push("r: seats");
        }
        keys.push("Enter: start");
    }
    keys.push("l: leave");
    keys.join("   ")
}

fn focused(text: String, on: bool) -> Line<'static> {
    let line = Line::from(text);
    if on {
        line.style(Style::new().add_modifier(Modifier::REVERSED))
    } else {
        line
    }
}

fn field(label: &str, input: &TextInput, on: bool) -> Line<'static> {
    let cursor = if on { "_" } else { "" };
    focused(format!("{label:<18}{}{cursor}", input.text()), on)
}

fn problem(text: Option<String>) -> Line<'static> {
    match text {
        Some(text) => Line::from(format!("{:<18}{text}", "")).red(),
        None => Line::from(""),
    }
}

fn draw_home(frame: &mut Frame<'_>, area: Rect, selected: usize) {
    let mut lines = vec![
        Line::from(
            "Card games with friends on the LAN or over the internet; every deal is checked by \
             every player.",
        ),
        Line::from(""),
    ];
    for (i, entry) in HOME_MENU.iter().enumerate() {
        let marker = if i == selected { "> " } else { "  " };
        lines.push(focused(format!("{marker}{entry}"), i == selected));
    }
    frame.render_widget(Paragraph::new(lines).block(Block::bordered()), area);
}

fn form_lines(form: &SettingsForm, players: u8, active: bool) -> Vec<Line<'static>> {
    form.lines(players)
        .into_iter()
        .enumerate()
        .map(|(i, (label, value, hint))| {
            let on = active && i == form.focus();
            let value = if on { format!("< {value} >") } else { value };
            let mut line = focused(format!("{label:<18}{value}"), on);
            if !hint.is_empty() {
                line.push_span(Span::raw(format!("   {hint}")).dim());
            }
            line
        })
        .collect()
}

fn draw_create(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    create: &CreateScreen,
    links: &mut Vec<Link>,
) {
    let mut lines = vec![
        field("Your name", &app.name, create.on_name),
        problem(app.name_problem().filter(|_| !app.name.text().is_empty())),
    ];
    let meta = create.form.meta();
    lines.extend(form_lines(
        &create.form,
        meta.max_players(),
        !create.on_name && !create.on_network,
    ));
    let network = match (create.internet, create.on_network) {
        (false, true) => "< This network only >",
        (true, true) => "< This network and the internet >",
        (false, false) => "This network only",
        (true, false) => "This network and the internet",
    };
    let mut line = focused(format!("{:<18}{network}", "Play over"), create.on_network);
    if create.internet {
        line.push_span(Span::raw("   uses public servers or --relay/--bootstrap").dim());
    }
    lines.push(line);
    lines.push(Line::from(""));
    lines.push(Line::from(
        "Shuffle security: more rounds make a cheating shuffle less likely to pass, but slower.",
    ));
    // The form keeps its rows; the sources get what is left (title and URL rows; the rules
    // panel has them all).
    let sources_block = Block::bordered().title(" Rules sources (? or F1: notes on each) ");
    let rows = source_rows(&meta, sources_block.inner(area).width);
    let form_height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let spare = area.height.saturating_sub(form_height);
    let wanted = u16::try_from(rows.len() + 2).unwrap_or(u16::MAX);
    let area = if spare >= 4 && !rows.is_empty() {
        let [form, sources] =
            Layout::vertical([Constraint::Min(form_height), Constraint::Max(wanted)]).areas(area);
        let inner = sources_block.inner(sources);
        frame.render_widget(sources_block, sources);
        let (shown, placed) = rows.place(inner, 0);
        frame.render_widget(Paragraph::new(shown), inner);
        links.extend(placed);
        form
    } else {
        area
    };
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(" Room settings ")),
        area,
    );
}

fn room_line(room: &RoomFound) -> String {
    let info = &room.info;
    let game = cipher_cards_registry::get(&info.game)
        .map(|e| e.meta().name().to_owned())
        .unwrap_or_else(|| info.game.to_string());
    let at = room
        .addrs
        .iter()
        .find_map(manual_form)
        .unwrap_or_else(|| "?".into());
    let players = match info.players {
        1 => "1 player".to_owned(),
        n => format!("{n} players"),
    };
    format!(
        "{game} - {players} - {} - {}/{} peers - {at}",
        info.phase, info.peers, info.connection_limit
    )
}

fn draw_join(frame: &mut Frame<'_>, area: Rect, app: &App, join: &JoinScreen) {
    let [form, rooms] = Layout::vertical([Constraint::Length(10), Constraint::Min(3)]).areas(area);
    let watch = if join.watch { "[x]" } else { "[ ]" };
    let address_hint = (!join.address.text().trim().is_empty())
        .then(|| crate::app::parse_address(join.address.text()).err())
        .flatten();
    let lines = vec![
        field("Your name", &app.name, join.focus == JoinFocus::Name),
        problem(
            app.name_problem()
                .filter(|_| !join.watch && !app.name.text().is_empty()),
        ),
        focused(
            format!("{:<18}{watch} watch without a seat", "Watch only"),
            join.focus == JoinFocus::Watch,
        ),
        field(
            "Address (IP:port)",
            &join.address,
            join.focus == JoinFocus::Address,
        ),
        problem(address_hint),
        field(
            "Room/invite code",
            &join.code,
            join.focus == JoinFocus::Code,
        ),
        problem(code_hint(join.code.text())),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(" Join ")),
        form,
    );
    let mut lines: Vec<Line<'static>> = app
        .rooms
        .iter()
        .enumerate()
        .map(|(i, room)| focused(room_line(room), join.focus == JoinFocus::Room(i)))
        .collect();
    if lines.is_empty() {
        lines.push(Line::from("Looking for rooms on this network...").dim());
    }
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(" Rooms on this network ")),
        rooms,
    );
}

/// `IP:port` for a TCP address (what a player types on the Join screen).
pub fn manual_form(addr: &Address) -> Option<String> {
    let text = addr.to_string();
    let parts: Vec<&str> = text.split('/').collect();
    match parts.as_slice() {
        ["", "ip4", ip, "tcp", port, ..] => Some(format!("{ip}:{port}")),
        ["", "ip6", ip, "tcp", port, ..] => Some(format!("[{ip}]:{port}")),
        _ => None,
    }
}

/// The room's seats with their tags (host, you, next hand, away).
pub(crate) fn seat_lines(snapshot: &Snapshot) -> Vec<Line<'static>> {
    snapshot
        .names
        .iter()
        .filter(|(seat, _)| !snapshot.removed.contains(**seat))
        .map(|(seat, name)| {
            let Seat(index) = *seat;
            Line::from(format!(
                "{index:>2}  {:<20} {}",
                name.to_string(),
                seat_tags(snapshot, *seat).join(", ")
            ))
        })
        .collect()
}

fn seat_tags(snapshot: &Snapshot, seat: Seat) -> Vec<String> {
    let mut tags = Vec::new();
    if snapshot.room_host == Some(seat) {
        tags.push("host".into());
    }
    if snapshot.seat == Some(seat) {
        tags.push("you".into());
    }
    if snapshot.pending.contains(seat) {
        tags.push("next hand".into());
    }
    if snapshot.disconnected.contains(seat) {
        tags.push("away".into());
    }
    tags
}

/// A seat's route tag: "direct" only in internet rooms (on the LAN every route is).
fn route_tag(route: Option<Route>, internet: bool) -> Option<&'static str> {
    match route? {
        Route::Direct => internet.then_some("direct"),
        Route::HolePunched => Some("hole-punched"),
        Route::Relayed => Some("via relay"),
    }
}

/// The lobby's seats in seat order (the order of play), with each player's team where the
/// game has partnerships, and the host's rearranging highlight.
fn lobby_seat_lines(
    snapshot: &Snapshot,
    game: Option<&GameEntry>,
    rearrange: Option<&Rearrange>,
    internet: bool,
) -> Vec<Line<'static>> {
    let seated: Vec<Seat> = snapshot.seats.iter().collect();
    let mut lines: Vec<Line<'static>> = seated
        .iter()
        .enumerate()
        .map(|(position, &seat)| {
            let mut tags = seat_tags(snapshot, seat);
            if let Some(team) = game.and_then(|g| g.team_of(position, seated.len())) {
                tags.insert(0, format!("team {}", team_letter(team)));
            }
            // How this node reaches the seat (a peer reaches only the host).
            if let Some(tag) = route_tag(snapshot.routes.get(&seat).copied(), internet) {
                tags.push(tag.into());
            }
            let picked = rearrange.is_some_and(|r| r.picked == Some(seat));
            let name = snapshot
                .names
                .get(&seat)
                .map(ToString::to_string)
                .unwrap_or_default();
            let Seat(index) = seat;
            let mark = if picked { '>' } else { ' ' };
            let line = focused(
                format!("{mark}{index:>2}  {name:<20} {}", tags.join(", ")),
                rearrange.is_some_and(|r| r.cursor == position),
            );
            if picked {
                line.bold()
            } else {
                line
            }
        })
        .collect();
    if game.is_some_and(|g| g.teams(4) == 2) && seated.len() < 4 {
        lines.push(Line::from(""));
        lines.push(Line::from("With 4 players, 1st and 3rd play 2nd and 4th.").dim());
    }
    lines
}

fn team_letter(team: usize) -> char {
    u8::try_from(team)
        .ok()
        .and_then(|t| b'A'.checked_add(t))
        .map_or('?', char::from)
}

/// The lobby's invite panel: the room code, how the room is reached, then the invite code
/// as the fallback.
fn room_code_lines(room: &RoomScreen, snapshot: &Snapshot, width: u16) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(code) = snapshot.room_code() {
        lines.push(Line::from(vec![
            Span::raw("Room code  "),
            Span::raw(code.to_string()).bold(),
        ]));
    }
    lines.push(
        match (room.reach.internet, room.reach.relayed) {
            (false, _) => Line::from("Friends on this network join with it (Join, then Enter)."),
            (true, true) => {
                Line::from("Online: friends anywhere join with it (reachable through a relay).")
            }
            (true, false) => Line::from(
                "Online, finding a relay: friends behind other routers may not reach you yet.",
            ),
        }
        .dim(),
    );
    lines.push(Line::from(""));
    lines.push(Line::from("Invite code (if the room code is not found):").dim());
    lines.extend(invite_lines(room.invite.as_deref(), width));
    lines
}

fn invite_lines(code: Option<&str>, width: u16) -> Vec<Line<'static>> {
    let Some(code) = code else {
        return vec![Line::from("Waiting for the room's addresses...").dim()];
    };
    let width = usize::from(width.max(8));
    let chars: Vec<char> = code.chars().collect();
    let mut lines: Vec<Line<'static>> = chars
        .chunks(width)
        .map(|chunk| Line::from(chunk.iter().collect::<String>()))
        .collect();
    if let Ok(invite) = Invite::decode(code) {
        // The loopback flag's 127.0.0.1 only helps a player on the host's own device.
        let lan: Vec<String> = std::iter::once(invite.first())
            .chain(invite.second())
            .map(|addr| addr.to_string())
            .collect();
        lines.push(Line::from(format!("LAN: {}", lan.join(", "))));
    }
    lines
}

fn draw_room(frame: &mut Frame<'_>, area: Rect, app: &App, room: &RoomScreen) {
    let Some(snapshot) = room.snapshot.as_deref() else {
        frame.render_widget(
            Paragraph::new("Connecting to the room...").block(Block::bordered()),
            area,
        );
        return;
    };
    let meta = snapshot
        .settings
        .as_ref()
        .and_then(|s| cipher_cards_registry::get(&s.game))
        .map(|e| e.meta());
    let players = snapshot.seats.len() + snapshot.pending.len();
    let title = match &meta {
        Some(meta) => format!(
            " {}: {} - {players} of {} players ",
            screen_name(app),
            meta.name(),
            meta.max_players()
        ),
        None => format!(" {} ", screen_name(app)),
    };
    let outer = Block::bordered().title(title);
    let inner = outer.inner(area);
    frame.render_widget(outer, area);
    if room.at_table() {
        draw_table(frame, inner, room, snapshot);
        return;
    }
    if let Some(Phase::Ended { reason }) = &snapshot.phase {
        draw_results(frame, inner, room, snapshot, reason);
        return;
    }
    let [top, bottom] = Layout::vertical([Constraint::Min(6), Constraint::Length(9)]).areas(inner);
    let [seats, invite] =
        Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(top);
    let game = snapshot
        .settings
        .as_ref()
        .and_then(|s| cipher_cards_registry::get(&s.game));
    let mut seat_text =
        lobby_seat_lines(snapshot, game, room.rearrange.as_ref(), room.reach.internet);
    if snapshot.spectator {
        seat_text.push(Line::from(""));
        seat_text.push(Line::from("You are watching without a seat.").dim());
        if room.can_take_seat() {
            seat_text.push(Line::from("Press j to take a seat.").dim());
        }
    }
    let seats_title = match room.rearrange {
        Some(_) => " Seats in order of play (rearranging) ",
        None => " Seats in order of play ",
    };
    frame.render_widget(
        Paragraph::new(seat_text).block(Block::bordered().title(seats_title)),
        seats,
    );
    let invite_block = Block::bordered().title(" Invite friends (c: room code, i: invite) ");
    let invite_width = invite_block.inner(invite).width;
    frame.render_widget(
        Paragraph::new(room_code_lines(room, snapshot, invite_width)).block(invite_block),
        invite,
    );
    let players = u8::try_from(players).unwrap_or(u8::MAX);
    let lower: Text<'static> = match (&room.editing, &snapshot.phase) {
        (Some(form), _) => Text::from(form_lines(form, players, true)),
        (None, Some(Phase::Lobby)) => {
            let form = snapshot
                .settings
                .as_ref()
                .and_then(|s| SettingsForm::from_settings(app.games(), s));
            let mut lines = match form {
                Some(form) => form_lines(&form, players, false),
                None => vec![Line::from("This room plays a game this app does not have.")],
            };
            if !room.is_host() {
                lines.push(Line::from("Waiting for the host to start.").dim());
            }
            Text::from(lines)
        }
        (None, _) => Text::from("Waiting for the room..."),
    };
    let title = match &room.editing {
        Some(_) => " Room settings (editing) ",
        None => " Room settings ",
    };
    frame.render_widget(
        Paragraph::new(lower).block(Block::bordered().title(title)),
        bottom,
    );
}

fn seat_name(snapshot: &Snapshot, seat: Seat) -> String {
    if snapshot.seat == Some(seat) {
        return "you".into();
    }
    match snapshot.names.get(&seat) {
        Some(name) => name.to_string(),
        None => {
            let Seat(i) = seat;
            format!("seat {i}")
        }
    }
}

/// The dealer message a cheating kick's evidence is, as a noun.
fn evidence_noun(kind: EvidenceKind) -> &'static str {
    match kind {
        EvidenceKind::KeyShare => "key share",
        EvidenceKind::Shuffle => "shuffle",
        EvidenceKind::DecryptionShares => "decryption shares",
        EvidenceKind::PickShare => "share of a random pick",
        EvidenceKind::Handover => "card hand-over",
        EvidenceKind::HeldShares => "shares for handed-over cards",
        EvidenceKind::Unreadable => "dealer message",
    }
}

/// Why a seat was removed, about the player `name`, or about the reader when `None`.
pub(crate) fn removal_text(removal: &Removal, name: Option<&str>) -> String {
    let (who, was, whose) = match name {
        Some(name) => (name, "was", "their"),
        None => ("You", "were", "your"),
    };
    match removal.reason {
        RemovalReason::Left => format!("{who} left the game."),
        RemovalReason::TimedOut { after } => {
            format!("{who} timed out after {} s away.", after.as_secs())
        }
        RemovalReason::Stalled { after } => format!(
            "{who} {was} removed for holding up the deal for {} s.",
            after.as_secs()
        ),
        RemovalReason::Cheated(kind) => format!(
            "{who} {was} removed: {whose} {} failed the dealers' checks.",
            evidence_noun(kind)
        ),
        RemovalReason::IllegalMove => match (removal.was_host, name) {
            (false, Some(_)) => format!("{who} was removed: they made an illegal move."),
            (false, None) => "You were removed: you made an illegal move.".into(),
            (true, Some(_)) => format!("{who} was removed: the host sent an invalid move."),
            (true, None) => "You were removed: as the host, you sent an invalid move.".into(),
        },
    }
}

/// Why `removal`'s seat was removed, as `snapshot`'s node shows it.
fn removal_line(snapshot: &Snapshot, removal: &Removal) -> String {
    let name = (snapshot.seat != Some(removal.seat)).then(|| seat_name(snapshot, removal.seat));
    removal_text(removal, name.as_deref())
}

/// What the room waits on, if anything: the shuffle and deal, a reveal, a rejoin.
fn phase_line(snapshot: &Snapshot) -> Option<Line<'static>> {
    let what = match snapshot.phase.as_ref()? {
        Phase::Dealing => "Shuffling and dealing",
        Phase::Playing if snapshot.awaiting_dealer => "Revealing cards",
        Phase::Paused { .. } => {
            let waits: Vec<String> = snapshot
                .rejoin_waits
                .iter()
                .map(|w| {
                    format!(
                        "{} to rejoin ({} of {} s)",
                        seat_name(snapshot, w.seat),
                        w.waited.as_secs(),
                        w.deadline.as_secs()
                    )
                })
                .collect();
            let text = match waits.is_empty() {
                true => "Paused: waiting for a player to rejoin".to_owned(),
                false => format!("Paused: waiting for {}", waits.join("; ")),
            };
            return Some(Line::from(text).yellow());
        }
        Phase::HandAborted => {
            // Every removal aborts the hand it happens in (or ends the game).
            let mut text: Vec<String> = snapshot
                .removals
                .iter()
                .filter(|r| r.hand == snapshot.hand_number)
                .map(|r| removal_line(snapshot, r))
                .collect();
            text.push("The hand was aborted; the next one starts shortly".into());
            return Some(Line::from(text.join(" ")).yellow());
        }
        _ => return None,
    };
    let text = match &snapshot.dealer_wait {
        Some(wait) => {
            let seats: Vec<String> = wait.seats.iter().map(|s| seat_name(snapshot, s)).collect();
            format!(
                "{what}: waiting on {} for {} s (stall limit {} s)",
                seats.join(", "),
                wait.waited.as_secs(),
                wait.deadline.as_secs()
            )
        }
        None => format!("{what}..."),
    };
    Some(Line::from(text).yellow())
}

fn draw_table(frame: &mut Frame<'_>, area: Rect, room: &RoomScreen, snapshot: &Snapshot) {
    let line = phase_line(snapshot);
    let rows = match &line {
        Some(line) if line.width() > usize::from(area.width) => 2,
        _ => 1,
    };
    let [banner, body] =
        Layout::vertical([Constraint::Length(rows), Constraint::Min(5)]).areas(area);
    if let Some(line) = line {
        frame.render_widget(Paragraph::new(line).wrap(Wrap { trim: true }), banner);
    }
    match &room.table {
        Some(table) => table.draw(frame, body, snapshot),
        None => Table::Unsupported.draw(frame, body, snapshot),
    }
}

fn end_reason(reason: &EndReason) -> String {
    match reason {
        EndReason::GameOver => "The game is over.".into(),
        EndReason::HostEnded => "The host ended the game.".into(),
        EndReason::TooFewPlayers => "Too few players were left to go on.".into(),
        EndReason::HandStartFailed(e) => format!("The next hand could not start: {e}"),
    }
}

fn draw_results(
    frame: &mut Frame<'_>,
    area: Rect,
    room: &RoomScreen,
    snapshot: &Snapshot,
    reason: &EndReason,
) {
    let mut lines = match &room.table {
        Some(table) => table.results(snapshot),
        None => Vec::new(),
    };
    lines.push(Line::from(""));
    for removal in &snapshot.removals {
        lines.push(Line::from(removal_line(snapshot, removal)).dim());
    }
    lines.push(Line::from(end_reason(reason)).dim());
    lines.push(Line::from("Press Enter or l to leave the room.").dim());
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(" Results ")),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use ratatui::crossterm::event::{KeyCode, KeyEvent};

    fn render(app: &App) -> String {
        render_at(app, 110, 30).0
    }

    /// The screen as text, and what the frame reported.
    fn render_at(app: &App, width: u16, height: u16) -> (String, Drawn) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut drawn = Drawn::default();
        terminal.draw(|f| drawn = draw(f, app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        (text, drawn)
    }

    /// Each link's text is exactly what the buffer holds at its cells, so printing it
    /// again inside OSC 8 changes nothing on screen.
    fn assert_links_match(screen: &str, links: &[Link]) {
        let rows: Vec<Vec<char>> = screen.lines().map(|l| l.chars().collect()).collect();
        for link in links {
            let (x, y) = (usize::from(link.x), usize::from(link.y));
            let drawn: String = rows[y][x..x + link.text.len()].iter().collect();
            assert_eq!(drawn, link.text, "{link:?}\n{screen}");
            assert!(link.url.contains(&link.text) && crate::links::is_safe(&link.url));
        }
    }

    fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::from(code));
    }

    #[test]
    fn create_lists_the_games_sources_as_links() {
        let mut app = App::new(cipher_cards_registry::all(), Some("alice".into()));
        press(&mut app, KeyCode::Char('c'));
        let (screen, drawn) = render_at(&app, 110, 30);
        assert!(screen.contains("Rules sources"), "{screen}");
        assert!(screen.contains("- pagat.com: I Doubt It"), "{screen}");
        let urls: Vec<&str> = drawn.links.iter().map(|l| l.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://www.pagat.com/beating/doubt.html",
                "https://www.pagat.com/beating/cheat.html",
                "https://en.wikipedia.org/wiki/Cheat_(game)"
            ]
        );
        assert_links_match(&screen, &drawn.links);
        // Seep's sources follow the chosen game; a narrow screen splits each URL over rows.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Right);
        let (screen, drawn) = render_at(&app, 30, 40);
        assert_links_match(&screen, &drawn.links);
        let seep: String = drawn
            .links
            .iter()
            .filter(|l| l.url == "https://www.pagat.com/fishing/seep.html")
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(seep, "https://www.pagat.com/fishing/seep.html");
        assert!(drawn.links.iter().all(|l| l.text.len() <= 26));
        // On a small terminal the form keeps every row and the sources take what is left.
        let (screen, drawn) = render_at(&app, 80, 24);
        assert!(screen.contains("Connection limit"), "{screen}");
        assert!(screen.contains("- pagat.com: Seep"), "{screen}");
        assert_links_match(&screen, &drawn.links);
        let (screen, drawn) = render_at(&app, 80, 20);
        assert!(screen.contains("Connection limit"), "{screen}");
        assert!(!screen.contains("Rules sources") && drawn.links.is_empty());
    }

    #[test]
    fn the_rules_panel_opens_scrolls_and_closes() {
        let mut app = App::new(cipher_cards_registry::all(), Some("alice".into()));
        press(&mut app, KeyCode::Char('c'));
        // On the name field `?` is typed; F1 still opens the panel.
        press(&mut app, KeyCode::Char('?'));
        assert_eq!(app.name.text(), "alice?");
        assert_eq!(app.rules, None);
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::F(1));
        assert_eq!(app.rules, Some(0));
        let (screen, drawn) = render_at(&app, 110, 30);
        for text in [
            "Rules: Bluff",
            "2 to 10 players",
            "West Bengal",
            "Esc or ?: close",
        ] {
            assert!(screen.contains(text), "{text:?} missing:\n{screen}");
        }
        assert_links_match(&screen, &drawn.links);
        assert_eq!(drawn.links.len(), 3);
        assert_eq!(drawn.rules_limit, Some(0));
        // Keys scroll the panel instead of changing the form.
        let (screen, drawn) = render_at(&app, 60, 16);
        let limit = drawn.rules_limit.unwrap();
        assert!(limit > 0, "{screen}");
        press(&mut app, KeyCode::PageDown);
        press(&mut app, KeyCode::PageDown);
        press(&mut app, KeyCode::PageDown);
        app.limit_rules(limit);
        assert_eq!(app.rules, Some(limit));
        let (screen, drawn) = render_at(&app, 60, 16);
        assert!(screen.contains("wikipedia"), "{screen}");
        assert!(!screen.contains("2 to 10 players"), "{screen}");
        assert_links_match(&screen, &drawn.links);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.rules, Some(limit - 1));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.rules, None);
        assert!(matches!(app.screen, Screen::Create(_)));
        // Off the name field, `?` opens it too, and `?` closes it.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('?'));
        assert_eq!(app.rules, Some(0));
        press(&mut app, KeyCode::Char('?'));
        assert_eq!(app.rules, None);
        // No game is chosen on Home, so there is nothing to show.
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::F(1));
        assert_eq!(app.rules, None);
    }

    #[test]
    fn home_and_create_render() {
        let mut app = App::new(cipher_cards_registry::all(), Some("alice".into()));
        let home = render(&app);
        assert!(home.contains("Create a room") && home.contains("[profile alice]"));
        app.on_key(ratatui::crossterm::event::KeyEvent::from(
            ratatui::crossterm::event::KeyCode::Char('c'),
        ));
        let create = render(&app);
        for text in [
            "Your name",
            "alice_",
            "Bluff",
            "1 (52 cards)",
            "Low (40 rounds), game default",
            "60 s",
            "17 peers",
        ] {
            assert!(create.contains(text), "{text:?} missing:\n{create}");
        }
    }

    #[test]
    fn removals_say_why_to_others_and_to_the_removed_player() {
        let removal = |reason| Removal {
            seat: Seat(2),
            hand: 3,
            was_host: false,
            reason,
        };
        let minute = std::time::Duration::from_secs(60);
        let cases = [
            (
                RemovalReason::Cheated(EvidenceKind::Shuffle),
                "Bea was removed: their shuffle failed the dealers' checks.",
                "You were removed: your shuffle failed the dealers' checks.",
            ),
            (
                RemovalReason::Cheated(EvidenceKind::DecryptionShares),
                "Bea was removed: their decryption shares failed the dealers' checks.",
                "You were removed: your decryption shares failed the dealers' checks.",
            ),
            (
                RemovalReason::Stalled { after: minute },
                "Bea was removed for holding up the deal for 60 s.",
                "You were removed for holding up the deal for 60 s.",
            ),
            (
                RemovalReason::TimedOut { after: minute },
                "Bea timed out after 60 s away.",
                "You timed out after 60 s away.",
            ),
            (
                RemovalReason::Left,
                "Bea left the game.",
                "You left the game.",
            ),
            (
                RemovalReason::IllegalMove,
                "Bea was removed: they made an illegal move.",
                "You were removed: you made an illegal move.",
            ),
        ];
        for (reason, theirs, yours) in cases {
            assert_eq!(removal_text(&removal(reason), Some("Bea")), theirs);
            assert_eq!(removal_text(&removal(reason), None), yours);
        }
        let host = Removal {
            was_host: true,
            ..removal(RemovalReason::IllegalMove)
        };
        assert_eq!(
            removal_text(&host, Some("Bea")),
            "Bea was removed: the host sent an invalid move."
        );
        assert_eq!(
            removal_text(&host, None),
            "You were removed: as the host, you sent an invalid move."
        );
        for kind in [
            EvidenceKind::KeyShare,
            EvidenceKind::PickShare,
            EvidenceKind::Handover,
            EvidenceKind::HeldShares,
            EvidenceKind::Unreadable,
        ] {
            let text = removal_text(&removal(RemovalReason::Cheated(kind)), Some("Bea"));
            assert!(text.contains(evidence_noun(kind)), "{text}");
        }
    }

    #[test]
    fn route_tags() {
        assert_eq!(route_tag(Some(Route::Direct), true), Some("direct"));
        assert_eq!(route_tag(Some(Route::Direct), false), None);
        assert_eq!(
            route_tag(Some(Route::HolePunched), true),
            Some("hole-punched")
        );
        assert_eq!(route_tag(Some(Route::Relayed), true), Some("via relay"));
        assert_eq!(route_tag(None, true), None);
    }

    #[test]
    fn manual_forms() {
        let addrs = cipher_cards_net::manual_addrs("192.168.1.20:4001".parse().unwrap());
        assert_eq!(manual_form(&addrs[0]), None);
        assert_eq!(manual_form(&addrs[1]).as_deref(), Some("192.168.1.20:4001"));
        let v6 = cipher_cards_net::manual_addrs("[::1]:4002".parse().unwrap());
        assert_eq!(manual_form(&v6[1]).as_deref(), Some("[::1]:4002"));
    }

    #[test]
    fn invites_wrap_to_the_panel() {
        let room = cipher_cards_protocol::RoomId([3; 32]);
        let code = Invite::new(room, "192.168.1.20:4001".parse().unwrap())
            .unwrap()
            .to_string();
        let lines = invite_lines(Some(&code), 40);
        let joined: String = lines
            .iter()
            .take_while(|l| !l.to_string().starts_with("LAN"))
            .map(|l| l.to_string())
            .collect();
        assert_eq!(joined, code);
        assert!(lines.iter().all(|l| l.width() <= 44));
        assert!(lines
            .iter()
            .any(|l| l.to_string() == "LAN: 192.168.1.20:4001"));
    }

    #[test]
    fn the_lan_line_leaves_out_the_loopback_flag() {
        let room = cipher_cards_protocol::RoomId([3; 32]);
        let invite = Invite::new(room, "192.168.1.20:4001".parse().unwrap())
            .unwrap()
            .with_second("10.0.0.5:4001".parse().unwrap())
            .unwrap()
            .with_loopback(true);
        assert!(invite.also_loopback());
        let lines = invite_lines(Some(&invite.to_string()), 200);
        let lan: Vec<String> = lines
            .iter()
            .map(|l| l.to_string())
            .filter(|l| l.starts_with("LAN"))
            .collect();
        assert_eq!(lan, ["LAN: 192.168.1.20:4001, 10.0.0.5:4001"]);
    }
}
