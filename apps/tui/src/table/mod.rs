//! The game table: one UI per game, picked by the room's game id. A game this app has no
//! table for still shows the room (seats, phase) with a note.
//!
//! A table takes the node's [`Snapshot`] (the seat's encoded view and legal actions, or a
//! watcher's public view), keys, and the time (for the brief challenge reveal); it hands
//! back encoded actions to submit.

pub mod bhabhi;
pub mod bluff;
pub mod cards;
pub mod ring;
pub mod seep;
pub mod three_two_five;

use std::time::Instant;

use std::collections::BTreeMap;

use cipher_cards_core::{Card, GameId, Seat, SeatSet, SlotId};
use cipher_cards_net::Snapshot;
use cipher_cards_registry::HandOrder;
use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Wrap};
use ratatui::Frame;

pub use bhabhi::BhabhiTable;
pub use bluff::BluffTable;
pub use seep::SeepTable;
pub use three_two_five::ThreeTwoFiveTable;

use crate::sound::Cue;

/// What a key did at the table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableInput {
    /// The table has no use for the key.
    Ignored,
    /// The table used it (moved the cursor, picked a card, ...).
    Handled,
    /// Submit this encoded game action.
    Act(Vec<u8>),
    /// Tell the user why nothing happened.
    Notice(String),
}

/// A game's table.
#[derive(Clone, Debug)]
pub enum Table {
    /// Bluff.
    Bluff(Box<BluffTable>),
    /// Seep.
    Seep(Box<SeepTable>),
    /// Bhabhi.
    Bhabhi(Box<BhabhiTable>),
    /// 3-2-5.
    ThreeTwoFive(Box<ThreeTwoFiveTable>),
    /// A game this app has no table for.
    Unsupported,
}

impl Table {
    /// The table for `game`.
    pub fn for_game(game: &GameId) -> Table {
        match game.as_str() {
            bluff::GAME_ID => Table::Bluff(Box::default()),
            seep::GAME_ID => Table::Seep(Box::default()),
            bhabhi::GAME_ID => Table::Bhabhi(Box::default()),
            three_two_five::GAME_ID => Table::ThreeTwoFive(Box::default()),
            _ => Table::Unsupported,
        }
    }

    /// Takes the room as the node now reports it; returns the sound for what changed.
    pub fn update(&mut self, snapshot: &Snapshot, now: Instant) -> Option<Cue> {
        match self {
            Table::Bluff(table) => table.update(snapshot, now),
            Table::Seep(table) => table.update(snapshot),
            Table::Bhabhi(table) => table.update(snapshot),
            Table::ThreeTwoFive(table) => table.update(snapshot),
            Table::Unsupported => None,
        }
    }

    /// Lets time pass (a challenge reveal hides after a moment).
    pub fn tick(&mut self, now: Instant) {
        if let Table::Bluff(table) = self {
            table.tick(now);
        }
    }

    /// Takes a key press during the game.
    pub fn key(&mut self, key: &KeyEvent) -> TableInput {
        match self {
            Table::Bluff(table) => table.key(key),
            Table::Seep(table) => table.key(key),
            Table::Bhabhi(table) => table.key(key),
            Table::ThreeTwoFive(table) => table.key(key),
            Table::Unsupported => TableInput::Ignored,
        }
    }

    /// The table's keys, for the footer.
    pub fn keys(&self) -> &'static str {
        match self {
            Table::Bluff(table) => table.keys(),
            Table::Seep(table) => table.keys(),
            Table::Bhabhi(table) => table.keys(),
            Table::ThreeTwoFive(table) => table.keys(),
            Table::Unsupported => "",
        }
    }

    /// Draws the game in `area`.
    pub fn draw(&self, frame: &mut Frame<'_>, area: Rect, snapshot: &Snapshot) {
        match self {
            Table::Bluff(table) => table.draw(frame, area, snapshot),
            Table::Seep(table) => table.draw(frame, area, snapshot),
            Table::Bhabhi(table) => table.draw(frame, area, snapshot),
            Table::ThreeTwoFive(table) => table.draw(frame, area, snapshot),
            Table::Unsupported => {
                let mut lines = crate::view::seat_lines(snapshot);
                lines.push(Line::from(""));
                lines.extend(unsupported());
                frame.render_widget(
                    Paragraph::new(lines)
                        .wrap(Wrap { trim: false })
                        .block(Block::bordered().title(" Table ")),
                    area,
                );
            }
        }
    }

    /// How the game ended, for the Results screen.
    pub fn results(&self, snapshot: &Snapshot) -> Vec<Line<'static>> {
        match self {
            Table::Bluff(table) => table.results(snapshot),
            Table::Seep(table) => table.results(snapshot),
            Table::Bhabhi(table) => table.results(snapshot),
            Table::ThreeTwoFive(table) => table.results(snapshot),
            Table::Unsupported => unsupported(),
        }
    }
}

/// Each seat's shown name.
pub(crate) type Names = BTreeMap<Seat, String>;

/// What a table shows of the room besides the game view: names, the host, who is away.
#[derive(Clone, Debug, Default)]
pub(crate) struct Seating {
    pub(crate) names: Names,
    pub(crate) host: Option<Seat>,
    pub(crate) away: SeatSet,
}

impl Seating {
    pub(crate) fn of(snapshot: &Snapshot) -> Seating {
        Seating {
            names: names_of(snapshot),
            host: snapshot.room_host,
            away: snapshot.disconnected.clone(),
        }
    }
}

/// The note a node without a hand of its own shows where its hand would be.
pub(crate) fn watching_note(seat: Option<Seat>) -> &'static str {
    match seat {
        None => "You are watching: every hand stays hidden",
        Some(_) => "Your seat joins at the next hand: every hand stays hidden",
    }
}

/// The bottom panel for a node without a hand of its own (a watcher): the player sitting
/// nearest, under its badge's name and lines, with its `held` cards face down.
pub(crate) fn draw_watched(
    frame: &mut Frame<'_>,
    area: Rect,
    badge: &ring::Badge,
    held: usize,
    rows: u16,
    note: &'static str,
) {
    let marks: Vec<String> = badge
        .lines
        .iter()
        .map(ToString::to_string)
        .filter(|l| !l.is_empty())
        .collect();
    let title = format!(" {} · {} ", badge.name, marks.join(" · "));
    let border = if badge.turn {
        Style::new().green().bold()
    } else {
        Style::new()
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(
            Line::from(if badge.turn {
                format!("▶{title}")
            } else {
                title
            })
            .style(border),
        );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [line, fan] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(cards::HEIGHT)]).areas(inner);
    frame.render_widget(Line::from(note).dim(), line);
    let faces = vec![cards::Face::back(); held];
    cards::draw_hand(frame.buffer_mut(), fan, &faces, rows);
}

/// The slots of `hand` in the hand order the registry gives `game` (by rank for a game it
/// does not know).
pub(crate) fn sorted_hand(game: &str, hand: &BTreeMap<SlotId, Card>) -> Vec<SlotId> {
    let order = GameId::new(game)
        .ok()
        .and_then(|id| cipher_cards_registry::get(&id))
        .map_or(HandOrder::Rank { ace_low: false }, |e| e.hand_order());
    let mut cards: Vec<(Card, SlotId)> = hand.iter().map(|(s, c)| (*c, *s)).collect();
    order.sort(&mut cards);
    cards.into_iter().map(|(_, slot)| slot).collect()
}

pub(crate) fn names_of(snapshot: &Snapshot) -> Names {
    snapshot
        .names
        .iter()
        .map(|(seat, name)| (*seat, name.to_string()))
        .collect()
}

/// A card face, red for hearts and diamonds.
pub(crate) fn card_span(card: Card, style: Style) -> Span<'static> {
    let style = if card.suit.is_red() {
        style.red()
    } else {
        style
    };
    Span::styled(card.to_string(), style)
}

/// `1 card`, `3 cards`.
pub(crate) fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

fn unsupported() -> Vec<Line<'static>> {
    vec![Line::from(
        "This app has no table for this game yet; the seats and phase stay current.",
    )]
}

/// The text of `draw` on a `width` by `height` screen, for tests.
#[cfg(test)]
pub(crate) fn render(width: u16, height: u16, draw: impl FnOnce(&mut Frame<'_>)) -> String {
    render_buffer(width, height, draw).0
}

/// [`render`], and the drawn buffer.
#[cfg(test)]
pub(crate) fn render_buffer(
    width: u16,
    height: u16,
    draw: impl FnOnce(&mut Frame<'_>),
) -> (String, ratatui::buffer::Buffer) {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal.draw(draw).unwrap();
    let buffer = terminal.backend().buffer().clone();
    let mut text = String::new();
    for y in 0..height {
        for x in 0..width {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }
    (text, buffer)
}
