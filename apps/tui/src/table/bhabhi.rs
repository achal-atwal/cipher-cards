//! The Bhabhi table: the players around it with their card counts, the cards they have
//! shown (picked up from a trick), the suits they lack and who got away; the trick in the
//! centre beside the waste pile; your hand grouped by suit.
//!
//! Only legal cards are offered: to open, the A♠; on a follow, the led suit's cards when
//! you hold any, else any card (a thulla). With the lead and no cards, the hand shows the
//! next player's face-down cards to draw one from. With the host's take option, the leader
//! may press `t` before leading to take the next player's whole hand (it arrives face down,
//! privately), and the centre says who took whose cards. Every move comes from the seat's
//! legal actions, so the table never sends one the rules refuse.

use std::fmt;

use cipher_cards_bhabhi::{
    BhabhiAction, BhabhiOptions, BhabhiView, LastCard, Played, Step, TrickEnd, OPENER,
};
use cipher_cards_core::{Phase, Seat, SlotId};
use cipher_cards_net::Snapshot;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Wrap};
use ratatui::Frame;

use super::cards::{self, Face};
use super::ring::{self, Badge};
use super::{
    card_span, count, draw_watched, names_of, sorted_hand, watching_note, Names, Seating,
    TableInput,
};
use crate::sound::Cue;

/// The Bhabhi game id.
pub const GAME_ID: &str = "bhabhi";

/// The longest name shown over a trick card.
const LABEL: usize = 8;

/// The Bhabhi table's state: the seat's last view, its legal moves and the cursors.
#[derive(Clone, Default)]
pub struct BhabhiTable {
    view: Option<BhabhiView>,
    legal: Vec<BhabhiAction>,
    seat: Option<Seat>,
    /// The room takes moves: it is playing and not waiting on the dealer.
    ready: bool,
    /// The room game is over.
    ended: bool,
    /// The room's host options, for the last-card rule.
    options: Option<BhabhiOptions>,
    /// The hand's slots in display order (the registry's: by suit, then rank).
    order: Vec<SlotId>,
    cursor: usize,
    /// The highlighted card among those the seat may draw.
    pick: usize,
}

// The view holds the seat's cards, which never go to logs.
impl fmt::Debug for BhabhiTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BhabhiTable")
            .field("seat", &self.seat)
            .field("ready", &self.ready)
            .field("cards", &self.order.len())
            .field("legal", &self.legal.len())
            .finish_non_exhaustive()
    }
}

/// The table before an update, to tell what changed.
struct Before {
    view: Option<BhabhiView>,
    my_turn: bool,
    ended: bool,
}

impl BhabhiTable {
    /// Takes the room as the node now reports it; a snapshot without a view (a watcher)
    /// keeps the last one. Returns the sound for what changed, if any.
    pub fn update(&mut self, snapshot: &Snapshot) -> Option<Cue> {
        let before = self.before();
        self.seat = snapshot.seat;
        self.ready = snapshot.phase == Some(Phase::Playing) && !snapshot.awaiting_dealer;
        self.ended = matches!(snapshot.phase, Some(Phase::Ended { .. }));
        if let Some(settings) = &snapshot.settings {
            self.options = postcard::from_bytes(&settings.options).ok();
        }
        self.legal = snapshot
            .legal_actions
            .iter()
            .filter_map(|bytes| postcard::from_bytes(bytes).ok())
            .collect();
        if let Some(view) = snapshot
            .view
            .as_deref()
            .or(snapshot.public_view.as_deref())
            .and_then(|bytes| postcard::from_bytes::<BhabhiView>(bytes).ok())
        {
            self.set_view(view);
        }
        self.pick = self.pick.min(self.drawable().len().saturating_sub(1));
        if self.my_turn() && !before.my_turn {
            self.cursor_to_playable();
        }
        self.cue_since(before)
    }

    fn before(&self) -> Before {
        Before {
            view: self.view.clone(),
            my_turn: self.my_turn(),
            ended: self.ended,
        }
    }

    fn set_view(&mut self, view: BhabhiView) {
        let at = self.order.get(self.cursor).copied();
        self.order = sorted_hand(GAME_ID, &view.hand);
        let last = self.order.len().saturating_sub(1);
        self.cursor = match at {
            Some(at) => self
                .order
                .iter()
                .position(|s| *s == at)
                .unwrap_or(self.cursor),
            None => 0,
        }
        .min(last);
        self.view = Some(view);
    }

    /// Moves the cursor to the first playable card unless it is on one.
    fn cursor_to_playable(&mut self) {
        let playable = self.playable();
        if !playable.get(self.cursor).copied().unwrap_or(false) {
            if let Some(i) = playable.iter().position(|p| *p) {
                self.cursor = i;
            }
        }
    }

    /// The most notable change since `before`: getting away or losing, a trick picked up,
    /// your turn, the deal, then a card played.
    fn cue_since(&self, before: Before) -> Option<Cue> {
        let view = self.view.as_ref()?;
        let me = self.seat.filter(|s| view.hand_sizes.contains_key(s));
        if let Some(me) = me {
            let was_away = before.view.as_ref().is_some_and(|b| b.away.contains(&me));
            if view.away.contains(&me) && !was_away {
                return Some(Cue::Win);
            }
            if self.ended && !before.ended && view.loser == Some(me) {
                return Some(Cue::Lose);
            }
        }
        let old = before.view.as_ref();
        let finished =
            view.last_trick.is_some() && old.map(|b| &b.last_trick) != Some(&view.last_trick);
        let picked_up = view
            .last_trick
            .as_ref()
            .is_some_and(|t| matches!(t.end, TrickEnd::PickedUp { .. } | TrickEnd::Revoke { .. }));
        let had_cards = old.is_some_and(|v| !v.hand.is_empty());
        let played = !view.trick.is_empty() && old.map(|b| &b.trick) != Some(&view.trick);
        if finished && picked_up {
            Some(Cue::Thulla)
        } else if self.my_turn() && !before.my_turn {
            Some(Cue::Turn)
        } else if !had_cards && !view.hand.is_empty() && view.tricks == 0 {
            Some(Cue::Deal)
        } else if finished || played {
            Some(Cue::Play)
        } else {
            None
        }
    }

    /// The seat's last view.
    pub fn view(&self) -> Option<&BhabhiView> {
        self.view.as_ref()
    }

    /// The seat's legal moves now.
    pub fn legal(&self) -> &[BhabhiAction] {
        &self.legal
    }

    /// The hand's slots in display order.
    pub fn order(&self) -> &[SlotId] {
        &self.order
    }

    /// The seat may act now: open with the A♠, lead, follow, or draw a lead. The opener is
    /// named to nobody, so a turn is having legal moves.
    pub fn my_turn(&self) -> bool {
        self.ready && self.seat.is_some() && !self.legal.is_empty()
    }

    /// Which hand cards (in display order) may be played now.
    pub fn playable(&self) -> Vec<bool> {
        self.order
            .iter()
            .map(|slot| self.legal.contains(&BhabhiAction::Play(*slot)))
            .collect()
    }

    /// The next player's cards the seat may draw a lead from, in slot order (empty unless
    /// it has the lead and no cards).
    pub fn drawable(&self) -> Vec<SlotId> {
        self.legal
            .iter()
            .filter_map(|a| match a {
                BhabhiAction::Draw(slot) => Some(*slot),
                _ => None,
            })
            .collect()
    }

    /// The seat may take the next player's whole hand now (host option, before its lead).
    pub fn may_take(&self) -> bool {
        self.my_turn() && self.legal.contains(&BhabhiAction::Take)
    }

    /// Takes a key press.
    pub fn key(&mut self, key: &KeyEvent) -> TableInput {
        if self.view.is_none() {
            return TableInput::Ignored;
        }
        let drawing = self.drawable().len();
        match key.code {
            KeyCode::Left if drawing > 0 => {
                self.pick = self.pick.saturating_sub(1);
                TableInput::Handled
            }
            KeyCode::Right if drawing > 0 => {
                self.pick = (self.pick + 1).min(drawing - 1);
                TableInput::Handled
            }
            KeyCode::Left => {
                self.cursor = self.cursor.saturating_sub(1);
                TableInput::Handled
            }
            KeyCode::Right => {
                self.cursor = (self.cursor + 1).min(self.order.len().saturating_sub(1));
                TableInput::Handled
            }
            KeyCode::Enter => self.enter(),
            KeyCode::Char('t') if self.may_take() => submit(&BhabhiAction::Take),
            KeyCode::Char('t') if self.view.as_ref().is_some_and(|v| v.step == Step::Lead) => {
                TableInput::Notice(
                    "You may take the next hand only with the lead, the host option on and \
                     three or more players in"
                        .into(),
                )
            }
            _ => TableInput::Ignored,
        }
    }

    fn enter(&mut self) -> TableInput {
        let Some(view) = &self.view else {
            return TableInput::Ignored;
        };
        if !self.my_turn() {
            return TableInput::Notice(match self.seat {
                None => "You are watching without a seat".into(),
                Some(me) if view.away.contains(&me) => "You got away: nothing more to play".into(),
                Some(_) if view.step == Step::Open => format!("Wait for the {OPENER} to open"),
                Some(_) => "Wait for your turn".into(),
            });
        }
        if let Some(slot) = self.drawable().get(self.pick) {
            return submit(&BhabhiAction::Draw(*slot));
        }
        let Some(slot) = self.order.get(self.cursor).copied() else {
            return TableInput::Ignored;
        };
        let action = BhabhiAction::Play(slot);
        if self.legal.contains(&action) {
            return submit(&action);
        }
        TableInput::Notice(match (view.step, view.led) {
            (Step::Open, _) => format!("Open the game with the {OPENER}"),
            (_, Some(led)) => format!("Follow suit: you hold a {}", led.symbol()),
            _ => "That card cannot be played now".into(),
        })
    }

    /// The table's keys, for the footer.
    pub fn keys(&self) -> &'static str {
        if self.my_turn() && !self.drawable().is_empty() {
            "Left/Right: card to draw   Enter: draw it   l: leave"
        } else if self.may_take() {
            "Left/Right: card   Enter: play it   t: take the next hand   l: leave"
        } else if self.my_turn() {
            "Left/Right: card   Enter: play it   l: leave"
        } else if self.view.is_some() {
            "Left/Right: card   c: copy code   l: leave"
        } else {
            "c: copy code   l: leave"
        }
    }

    fn who(&self, names: &Names, seat: Seat) -> String {
        if self.seat == Some(seat) {
            return "you".into();
        }
        names.get(&seat).cloned().unwrap_or_else(|| {
            let Seat(i) = seat;
            format!("seat {i}")
        })
    }

    /// "your" or "Bea's".
    fn whose(&self, names: &Names, seat: Seat) -> String {
        if self.seat == Some(seat) {
            return "your".into();
        }
        format!("{}'s", self.who(names, seat))
    }

    /// [`who`](Self::who) to start a sentence.
    fn who_cap(&self, names: &Names, seat: Seat) -> String {
        if self.seat == Some(seat) {
            return "You".into();
        }
        self.who(names, seat)
    }

    /// Draws the table in `area`.
    pub fn draw(&self, frame: &mut Frame<'_>, area: Rect, snapshot: &Snapshot) {
        let Some(view) = &self.view else {
            let mut lines = crate::view::seat_lines(snapshot);
            lines.push(Line::from(""));
            lines.push(
                Line::from(if snapshot.spectator {
                    "You are watching: every hand stays hidden. Waiting for the table..."
                } else {
                    "Waiting for your cards..."
                })
                .dim(),
            );
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .block(Block::bordered().title(" Seats ")),
                area,
            );
            return;
        };
        let seating = Seating::of(snapshot);
        if !self.draw_round(frame, area, &seating, view) {
            self.draw_lists(frame, area, &seating, view);
        }
    }

    /// The players around the table, the trick and the waste pile in the centre and your
    /// hand as cards; `false` (nothing drawn) when the area is too small.
    fn draw_round(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        seating: &Seating,
        view: &BhabhiView,
    ) -> bool {
        let names = &seating.names;
        let inner_width = area.width.saturating_sub(2);
        let watched = self.watching(view).then(|| self.near(view)).flatten();
        let held = match watched {
            Some(seat) => self.held(view, seat),
            None => self.bottom_faces(view).len(),
        };
        let Some(rows) = cards::hand_rows(held, inner_width) else {
            return false;
        };
        let hand_height = 3 + cards::hand_height(rows);
        let Some(table_height) = area.height.checked_sub(hand_height + 1) else {
            return false;
        };
        let [strip, table, hand] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(table_height),
            Constraint::Length(hand_height),
        ])
        .areas(area);
        let others = self.others(view);
        let Some(ring) = ring::layout(table, others.len()) else {
            return false;
        };
        let notes = self.trick_notes(view, names).len();
        let needed = notes + 1 + usize::from(cards::HEIGHT) + 1 + 2;
        if usize::from(ring.center.height) < needed || ring.center.width < 40 {
            return false;
        }
        frame.render_widget(self.status_line(view, names), strip);
        for (seat, place) in others.iter().zip(&ring.seats) {
            self.badge(view, seating, *seat).draw(frame, *place);
        }
        self.draw_felt(frame, ring.center, view, names);
        match watched {
            Some(seat) => {
                let badge = self.badge(view, seating, seat);
                draw_watched(frame, hand, &badge, held, rows, watching_note(self.seat));
            }
            None => self.draw_hand(frame, hand, view, seating, rows),
        }
        true
    }

    /// This node holds no hand in the game: a watcher, or a seat that joined after the deal.
    fn watching(&self, view: &BhabhiView) -> bool {
        self.seat
            .is_none_or(|me| !view.hand_sizes.contains_key(&me))
    }

    /// The player at the bottom of the table: you, or for a watcher the lowest seat.
    fn near(&self, view: &BhabhiView) -> Option<Seat> {
        match self.seat {
            Some(me) if view.hand_sizes.contains_key(&me) => Some(me),
            _ => view.hand_sizes.keys().next().copied(),
        }
    }

    /// The other players in seat order (the order of play), starting after the bottom one
    /// (clockwise from its left).
    fn others(&self, view: &BhabhiView) -> Vec<Seat> {
        let seats: Vec<Seat> = view.hand_sizes.keys().copied().collect();
        let me = self
            .near(view)
            .and_then(|me| seats.iter().position(|s| *s == me))
            .unwrap_or(0);
        seats
            .iter()
            .cycle()
            .skip(me + 1)
            .take(seats.len().saturating_sub(1))
            .copied()
            .collect()
    }

    fn held(&self, view: &BhabhiView, seat: Seat) -> usize {
        view.hand_sizes.get(&seat).map_or(0, |n| usize::from(*n))
    }

    /// The player with no cards whose new lead the dealers are turning up, if that is
    /// what the game waits for.
    fn out_of_cards(&self, view: &BhabhiView) -> Option<Seat> {
        if view.step != Step::Dealing || !view.trick.is_empty() {
            return None;
        }
        view.hand_sizes
            .iter()
            .find(|(seat, n)| **n == 0 && !view.away.contains(seat))
            .map(|(seat, _)| *seat)
    }

    /// "1st", "2nd": the place `seat` got away in, if it did.
    fn got_away(view: &BhabhiView, seat: Seat) -> Option<String> {
        view.away
            .iter()
            .position(|s| *s == seat)
            .map(|i| ordinal(i + 1))
    }

    fn badge(&self, view: &BhabhiView, seating: &Seating, seat: Seat) -> Badge {
        let first = if let Some(place) = Self::got_away(view, seat) {
            Line::from(format!("got away {place}")).green()
        } else if view.loser == Some(seat) {
            Line::from("lost").bold()
        } else {
            let known = view.known_held.get(&seat).map_or(0, |k| k.len());
            let mut text = count(self.held(view, seat), "card", "cards");
            if known > 0 {
                text.push_str(&format!(", {known} seen"));
            }
            Line::from(text)
        };
        Badge {
            name: self.who_cap(&seating.names, seat),
            turn: view.turn == Some(seat),
            lines: vec![
                first,
                Line::from(self.tags(view, seating, seat).join(", ")).dim(),
            ],
        }
    }

    /// The suits `seat` has shown it lacks, then host and away.
    fn tags(&self, view: &BhabhiView, seating: &Seating, seat: Seat) -> Vec<String> {
        let mut tags = Vec::new();
        if let Some(voids) = view.voids.get(&seat) {
            let suits: String = voids.iter().map(|s| s.symbol()).collect();
            tags.push(format!("no {suits}"));
        }
        if seating.host == Some(seat) {
            tags.push("host".into());
        }
        if seating.away.contains(seat) {
            tags.push("away".into());
        }
        tags
    }

    /// Tricks played, the waste pile, the last-card rule and who got away.
    fn status_line(&self, view: &BhabhiView, names: &Names) -> Line<'static> {
        let mut parts = vec![
            format!("Tricks: {}", view.tricks),
            format!("Waste: {}", count(usize::from(view.waste), "card", "cards")),
        ];
        if let Some(options) = self.options {
            parts.push(format!("Last card: {}", last_card_text(options.last_card)));
        }
        if !view.away.is_empty() {
            let away: Vec<String> = view.away.iter().map(|s| self.who_cap(names, *s)).collect();
            parts.push(format!("Got away: {}", away.join(", ")));
        }
        Line::from(parts.join("   "))
    }

    fn draw_felt(&self, frame: &mut Frame<'_>, area: Rect, view: &BhabhiView, names: &Names) {
        let felt = Style::new().green();
        let title = match view.step {
            Step::Over => " Game over ".to_owned(),
            _ if view.opening => " First trick · to the waste pile ".to_owned(),
            _ => format!(" Trick {} ", view.tricks + 1),
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(felt)
            .title(title);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let notes = self.trick_notes(view, names);
        let note_rows = u16::try_from(notes.len()).unwrap_or(0);
        let [top, band, rest] = Layout::vertical([
            Constraint::Length(note_rows),
            Constraint::Length(1 + cards::HEIGHT),
            Constraint::Min(0),
        ])
        .areas(inner);
        frame.render_widget(Paragraph::new(notes).wrap(Wrap { trim: false }), top);
        if !self.draw_band(frame, band, view, names) {
            frame.render_widget(Paragraph::new(self.trick_text(view, names)), band);
        }
        frame.render_widget(
            Paragraph::new(self.last_lines(view, names)).wrap(Wrap { trim: false }),
            rest,
        );
    }

    /// The trick's cards under their players' names, the highest of the led suit marked,
    /// and the waste pile at the right; `false` (nothing drawn) when they do not fit.
    fn draw_band(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        view: &BhabhiView,
        names: &Names,
    ) -> bool {
        let waste_label = match view.waste {
            0 => "Waste: none".to_owned(),
            n => format!("Waste {n}"),
        };
        let waste_width = u16::try_from(waste_label.chars().count())
            .unwrap_or(u16::MAX)
            .max(cards::WIDTH + 2);
        let fit = [LABEL, usize::from(cards::WIDTH)]
            .into_iter()
            .find_map(|label| {
                let slots: Vec<(String, u16)> = view
                    .trick
                    .iter()
                    .map(|p| {
                        let name: String =
                            self.who_cap(names, p.seat).chars().take(label).collect();
                        let width = u16::try_from(name.chars().count())
                            .unwrap_or(u16::MAX)
                            .max(cards::WIDTH);
                        (name, width)
                    })
                    .collect();
                let used: u16 = slots.iter().map(|(_, w)| w + 1).sum();
                (used + 2 + waste_width <= area.width).then_some(slots)
            });
        let Some(slots) = fit else {
            return false;
        };
        let mut x = area.x;
        for (played, (name, width)) in view.trick.iter().zip(slots) {
            let style = if Some(played.seat) == self.seat {
                Style::new().bold()
            } else {
                Style::new()
            };
            frame.render_widget(
                Line::from(name).style(style),
                Rect::new(x, area.y, width, 1),
            );
            let face = Face {
                lit: is_highest(view, played),
                ..Face::up(played.card)
            };
            let row = Rect::new(x, area.y + 1, cards::WIDTH, cards::HEIGHT);
            cards::draw_row(frame.buffer_mut(), row, &[face]);
            x += width + 1;
        }
        if view.trick.is_empty() {
            let note = match view.step {
                Step::Over => "",
                _ => "No cards played to this trick yet",
            };
            frame.render_widget(
                Line::from(note).dim(),
                Rect::new(
                    area.x,
                    area.y + 1,
                    area.width.saturating_sub(waste_width + 2),
                    1,
                ),
            );
        }
        let wx = area.right() - waste_width;
        frame.render_widget(
            Line::from(waste_label).dim(),
            Rect::new(wx, area.y, waste_width, 1),
        );
        if view.waste > 0 {
            let pile = Rect::new(wx, area.y + 1, waste_width, cards::HEIGHT);
            cards::draw_stack(frame.buffer_mut(), pile, usize::from(view.waste));
        }
        true
    }

    /// The trick as one line of text, for a narrow centre or the lists.
    fn trick_text(&self, view: &BhabhiView, names: &Names) -> Vec<Line<'static>> {
        let mut spans = vec![Span::raw("On the table: ")];
        if view.trick.is_empty() {
            spans.push(Span::raw("nothing").dim());
        }
        for played in &view.trick {
            spans.push(Span::raw(format!("{} ", self.who_cap(names, played.seat))));
            let style = if is_highest(view, played) {
                Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else {
                Style::new()
            };
            spans.push(card_span(played.card, style));
            spans.push(Span::raw("  "));
        }
        vec![
            Line::from(spans),
            Line::from(format!(
                "Waste pile: {}",
                count(usize::from(view.waste), "card", "cards")
            ))
            .dim(),
        ]
    }

    /// What the game waits for, and how the trick stands.
    fn trick_notes(&self, view: &BhabhiView, names: &Names) -> Vec<Line<'static>> {
        let turn = view.turn.map(|t| self.who_cap(names, t));
        let first = match (view.step, turn) {
            (Step::Open, _) => format!("Whoever holds the {OPENER} opens the game with it"),
            (Step::Lead, Some(who)) => format!("{who} to lead any card"),
            (Step::Follow, Some(who)) => {
                let led = view.led.map(|s| s.symbol().to_string()).unwrap_or_default();
                let mut text = format!("Led {led}: {who} to play");
                if let Some(high) = view.highest {
                    text.push_str(&format!(" · highest so far: {}", self.who(names, high)));
                }
                text
            }
            (Step::Draw { from }, Some(who)) => format!(
                "{who} has no cards and draws a lead from {}'s hand",
                self.who(names, from)
            ),
            (Step::Dealing, _) => match self.out_of_cards(view) {
                Some(seat) => format!(
                    "{} has no cards: the dealers turn up a new lead",
                    self.who_cap(names, seat)
                ),
                None => "The dealers are turning the card up...".to_owned(),
            },
            (Step::Over, _) => match view.loser {
                Some(loser) if self.seat == Some(loser) => "You are left holding cards".into(),
                Some(loser) => format!("{} is left holding cards", self.who_cap(names, loser)),
                None => "The game is over".into(),
            },
            _ => String::new(),
        };
        let mut lines = vec![Line::from(first).bold()];
        if let Some(take) = view.last_take.filter(|t| t.trick == view.tricks) {
            lines.push(
                Line::from(format!(
                    "{} took {} {}; {} got away",
                    self.who_cap(names, take.by),
                    self.whose(names, take.from),
                    count(usize::from(take.cards), "card", "cards"),
                    self.who(names, take.from)
                ))
                .yellow(),
            );
        }
        if view.drawn_lead && !view.trick.is_empty() {
            lines.push(Line::from("The lead was drawn, not played from a hand").dim());
        }
        lines
    }

    /// How the last trick ended.
    fn last_lines(&self, view: &BhabhiView, names: &Names) -> Vec<Line<'static>> {
        let Some(last) = &view.last_trick else {
            return vec![Line::from("No trick finished yet").dim()];
        };
        let cards: Vec<Span<'static>> = last
            .cards
            .iter()
            .flat_map(|p| [card_span(p.card, Style::new()), Span::raw(" ")])
            .collect();
        let n = count(last.cards.len(), "card", "cards");
        let (text, style) = match last.end {
            TrickEnd::Opening => ("First trick: to the waste pile: ".to_owned(), Style::new()),
            TrickEnd::Discarded => (
                "Last trick: everyone followed, to the waste pile: ".to_owned(),
                Style::new(),
            ),
            TrickEnd::PickedUp { by, thulla } => (
                format!(
                    "Last trick: {} played a thulla; {} picked up {n}: ",
                    self.who_cap(names, thulla),
                    self.who(names, by)
                ),
                Style::new().yellow(),
            ),
            TrickEnd::Revoke { by } => (
                format!(
                    "Last trick: {} played a suit they had shown they lack and picked up {n}: ",
                    self.who_cap(names, by)
                ),
                Style::new().yellow(),
            ),
        };
        let mut spans = vec![Span::styled(text, style)];
        spans.extend(cards);
        vec![Line::from(spans)]
    }

    /// The cards along the bottom: the next player's to draw from, or your hand.
    fn bottom_faces(&self, view: &BhabhiView) -> Vec<Face> {
        let drawable = self.drawable();
        if !drawable.is_empty() {
            let known = match view.step {
                Step::Draw { from } => view.known_held.get(&from),
                _ => None,
            };
            return drawable
                .iter()
                .enumerate()
                .map(|(i, slot)| Face {
                    card: known.and_then(|k| k.get(slot)).copied(),
                    cursor: i == self.pick,
                    raised: i == self.pick,
                    ..Face::default()
                })
                .collect();
        }
        let picking = self.my_turn();
        let playable = self.playable();
        self.order
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                view.hand.get(slot).map(|card| Face {
                    card: Some(*card),
                    cursor: i == self.cursor,
                    raised: picking && i == self.cursor,
                    dim: picking && !playable.get(i).copied().unwrap_or(false),
                    lit: false,
                })
            })
            .collect()
    }

    fn hand_title(&self, view: &BhabhiView, seating: &Seating) -> String {
        let me = self.seat;
        let mut title = match me.and_then(|me| Self::got_away(view, me)) {
            Some(place) => format!(" You got away ({place}) "),
            None if !self.drawable().is_empty() => match view.step {
                Step::Draw { from } => {
                    format!(" Draw from {}'s hand ", self.who(&seating.names, from))
                }
                _ => " Draw a card ".to_owned(),
            },
            None => format!(" Your hand: {} ", count(view.hand.len(), "card", "cards")),
        };
        if me.is_some() && seating.host == me {
            title.push_str("· host ");
        }
        title
    }

    fn draw_hand(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        view: &BhabhiView,
        seating: &Seating,
        rows: u16,
    ) {
        let title = self.hand_title(view, seating);
        let mine = self.my_turn();
        let border = if mine {
            Style::new().green().bold()
        } else {
            Style::new()
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(border)
            .title(Line::from(if mine { format!("▶{title}") } else { title }).style(border));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [turn, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
        frame.render_widget(self.turn_line(view, &seating.names), turn);
        cards::draw_hand(frame.buffer_mut(), body, &self.bottom_faces(view), rows);
    }

    fn turn_line(&self, view: &BhabhiView, names: &Names) -> Line<'static> {
        if let Some(me) = self.seat {
            if view.loser == Some(me) {
                return Line::from("You are left holding cards: you lose.").bold();
            }
            if let Some(place) = Self::got_away(view, me) {
                let text = match view.step {
                    Step::Over => format!("You got away {place}!"),
                    _ => format!("You got away {place}! The others play on."),
                };
                return Line::from(text).bold().green();
            }
        }
        if view.step == Step::Over {
            return Line::from("The game is over.").bold();
        }
        if !self.ready {
            return Line::from("Waiting for the room...").dim();
        }
        if !self.my_turn() {
            return match (view.step, view.turn) {
                (Step::Open, _) => Line::from(format!("Waiting for the {OPENER} to open")),
                (Step::Dealing, _) => Line::from("The dealers are turning a card up...").dim(),
                (_, Some(turn)) => Line::from(format!("Waiting for {}", self.who(names, turn))),
                _ => Line::from(""),
            };
        }
        let led = view.led.map(|s| s.symbol().to_string()).unwrap_or_default();
        let text = match view.step {
            Step::Open => format!("You hold the {OPENER}: Enter opens the game with it"),
            Step::Lead if self.may_take() => {
                "Your lead: pick any card, Enter plays it; or t takes the next hand".into()
            }
            Step::Lead => "Your lead: pick any card, Enter plays it".into(),
            Step::Follow if self.follows(view) => format!("Follow suit: play a {led}, Enter"),
            Step::Follow if view.opening => {
                format!("No {led}: play any card (the first trick goes to the waste pile)")
            }
            Step::Follow => format!("No {led}: any card is a thulla and stops the trick"),
            Step::Draw { from } => format!(
                "You have no cards: pick one of {}'s face-down cards to lead",
                self.who(names, from)
            ),
            _ => String::new(),
        };
        Line::from(text).bold().green()
    }

    /// The seat can follow the led suit with some card it may play.
    fn follows(&self, view: &BhabhiView) -> bool {
        self.legal.iter().any(|a| match a {
            BhabhiAction::Play(slot) => {
                view.hand.get(slot).map(|c| c.suit) == view.led && view.led.is_some()
            }
            _ => false,
        })
    }

    /// The table as lists: status, players, trick and hand, for small terminals.
    fn draw_lists(&self, frame: &mut Frame<'_>, area: Rect, seating: &Seating, view: &BhabhiView) {
        let names = &seating.names;
        let [top, middle, hand] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(7),
            Constraint::Length(4),
        ])
        .areas(area);
        let [players, trick] =
            Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)])
                .areas(middle);
        frame.render_widget(
            Paragraph::new(self.status_line(view, names))
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Bhabhi ")),
            top,
        );
        frame.render_widget(
            Paragraph::new(self.player_lines(view, seating))
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Players ")),
            players,
        );
        let mut lines = self.trick_notes(view, names);
        lines.extend(self.trick_text(view, names));
        lines.extend(self.last_lines(view, names));
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Trick ")),
            trick,
        );
        let (title, lines) = if self.watching(view) {
            (
                " Watching ".to_owned(),
                vec![Line::from(watching_note(self.seat)).dim()],
            )
        } else {
            (self.hand_title(view, seating), self.hand_lines(view, names))
        };
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(title)),
            hand,
        );
    }

    fn player_lines(&self, view: &BhabhiView, seating: &Seating) -> Vec<Line<'static>> {
        let names = &seating.names;
        let width = view
            .hand_sizes
            .keys()
            .map(|s| self.who_cap(names, *s).chars().count())
            .max()
            .unwrap_or(0);
        let mut lines = Vec::new();
        for seat in view.hand_sizes.keys() {
            let mut tags = self.tags(view, seating, *seat);
            if let Some(place) = Self::got_away(view, *seat) {
                tags.insert(0, format!("got away {place}"));
            } else if view.loser == Some(*seat) {
                tags.insert(0, "lost".into());
            }
            let cards = count(self.held(view, *seat), "card", "cards");
            let turn = view.turn == Some(*seat);
            let name = self.who_cap(names, *seat);
            let mut spans = vec![Span::raw(format!(
                "{} {name:<width$} {cards:>8}  {}",
                if turn { ">" } else { " " },
                tags.join(", ")
            ))];
            if let Some(known) = view.known_held.get(seat).filter(|k| !k.is_empty()) {
                spans.push(Span::raw("  seen: ").dim());
                for card in known.values() {
                    spans.push(card_span(*card, Style::new()));
                    spans.push(Span::raw(" "));
                }
            }
            let line = Line::from(spans);
            lines.push(if turn { line.bold() } else { line });
        }
        lines
    }

    fn hand_lines(&self, view: &BhabhiView, names: &Names) -> Vec<Line<'static>> {
        let mut cards = Vec::new();
        for face in self.bottom_faces(view) {
            let mut style = Style::new();
            if face.cursor {
                style = style.add_modifier(Modifier::REVERSED);
            }
            if face.dim {
                style = style.add_modifier(Modifier::DIM);
            }
            cards.push(Span::styled(" ", style));
            cards.push(match face.card {
                Some(card) => card_span(card, style),
                None => Span::styled("??", style),
            });
            cards.push(Span::styled(" ", style));
            cards.push(Span::raw(" "));
        }
        vec![self.turn_line(view, names), Line::from(cards)]
    }

    /// How the game ended, for the Results screen.
    pub fn results(&self, snapshot: &Snapshot) -> Vec<Line<'static>> {
        let Some(view) = &self.view else {
            return vec![Line::from("The game is over.")];
        };
        self.results_lines_for(view, &names_of(snapshot))
    }

    fn results_lines_for(&self, view: &BhabhiView, names: &Names) -> Vec<Line<'static>> {
        let away = |seat: Seat| view.away.contains(&seat);
        let mut lines = vec![match (view.loser, self.seat) {
            (Some(loser), Some(me)) if loser == me => {
                Line::from("You lost: the last one holding cards.").bold()
            }
            (Some(loser), Some(me)) if away(me) => Line::from(format!(
                "You got away! {} lost.",
                self.who_cap(names, loser)
            ))
            .bold()
            .green(),
            (Some(loser), _) => Line::from(format!(
                "{} lost: the last one holding cards.",
                self.who_cap(names, loser)
            ))
            .bold(),
            (None, _) => Line::from("No loser: the game ended early.").bold(),
        }];
        if !view.away.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from("Got away, in order:"));
            for (i, seat) in view.away.iter().enumerate() {
                lines.push(Line::from(format!(
                    "  {:<4} {}",
                    ordinal(i + 1),
                    self.who_cap(names, *seat)
                )));
            }
        }
        lines.push(Line::from(""));
        lines.push(Line::from(format!("Tricks played: {}", view.tricks)).dim());
        lines
    }
}

/// The played card is the highest of the led suit so far.
fn is_highest(view: &BhabhiView, played: &Played) -> bool {
    view.highest == Some(played.seat) && view.led == Some(played.card.suit)
}

/// The last-card rule, short.
fn last_card_text(rule: LastCard) -> &'static str {
    match rule {
        LastCard::Waste => "draws from the waste pile",
        LastCard::DrawNext => "draws from the next player",
        LastCard::GetAway => "gets away",
    }
}

/// "1st", "2nd", "3rd", "4th", ... (up to ten players).
fn ordinal(n: usize) -> String {
    let suffix = match n {
        1 => "st",
        2 => "nd",
        3 => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

fn submit(action: &BhabhiAction) -> TableInput {
    match action.to_bytes() {
        Ok(bytes) => TableInput::Act(bytes),
        Err(e) => TableInput::Notice(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::table::render;
    use cipher_cards_bhabhi::{Take, TrickResult};
    use cipher_cards_core::{Card, Rank, Suit};

    const ME: Seat = Seat(0);
    const BEA: Seat = Seat(1);
    const CY: Seat = Seat(2);
    const DEV: Seat = Seat(3);

    fn card(rank: Rank, suit: Suit) -> Card {
        Card::new(rank, suit)
    }

    fn cards(list: &[(u16, Card)]) -> BTreeMap<SlotId, Card> {
        list.iter().map(|(s, c)| (SlotId(*s), *c)).collect()
    }

    fn seating() -> Seating {
        Seating {
            names: [
                (ME, "Achal".to_owned()),
                (BEA, "Bea".to_owned()),
                (CY, "Cy".to_owned()),
                (DEV, "Dev".to_owned()),
            ]
            .into_iter()
            .collect(),
            host: Some(ME),
            away: [DEV].into_iter().collect(),
        }
    }

    /// Four players after a few tricks: Bea led the 9♥ and Cy followed with the Q♥; my turn
    /// to follow with `hand`.
    fn view(hand: &[(u16, Card)]) -> BhabhiView {
        BhabhiView {
            hand: cards(hand),
            hand_sizes: [(ME, hand.len() as u16), (BEA, 9), (CY, 11), (DEV, 12)]
                .into_iter()
                .collect(),
            known_held: [(CY, cards(&[(30, card(Rank::Two, Suit::Clubs))]))]
                .into_iter()
                .collect(),
            trick: vec![
                Played {
                    seat: BEA,
                    slot: SlotId(20),
                    card: card(Rank::Nine, Suit::Hearts),
                },
                Played {
                    seat: CY,
                    slot: SlotId(21),
                    card: card(Rank::Queen, Suit::Hearts),
                },
            ],
            led: Some(Suit::Hearts),
            highest: Some(CY),
            drawn_lead: false,
            opening: false,
            voids: [(DEV, [Suit::Clubs].into_iter().collect::<BTreeSet<_>>())]
                .into_iter()
                .collect(),
            turn: Some(ME),
            step: Step::Follow,
            waste: 8,
            away: Vec::new(),
            tricks: 3,
            last_trick: Some(TrickResult {
                cards: vec![
                    Played {
                        seat: DEV,
                        slot: SlotId(10),
                        card: card(Rank::Five, Suit::Diamonds),
                    },
                    Played {
                        seat: ME,
                        slot: SlotId(11),
                        card: card(Rank::Ace, Suit::Clubs),
                    },
                ],
                end: TrickEnd::PickedUp {
                    by: DEV,
                    thulla: ME,
                },
            }),
            last_take: None,
            loser: None,
        }
    }

    fn hand() -> Vec<(u16, Card)> {
        vec![
            (0, card(Rank::Two, Suit::Clubs)),
            (1, card(Rank::King, Suit::Hearts)),
            (2, card(Rank::Ace, Suit::Spades)),
            (3, card(Rank::Three, Suit::Hearts)),
        ]
    }

    fn table(view: BhabhiView, legal: Vec<BhabhiAction>) -> BhabhiTable {
        let mut table = BhabhiTable {
            seat: Some(ME),
            ready: true,
            legal,
            ..BhabhiTable::default()
        };
        table.set_view(view);
        table
    }

    fn plays(slots: &[u16]) -> Vec<BhabhiAction> {
        slots
            .iter()
            .map(|s| BhabhiAction::Play(SlotId(*s)))
            .collect()
    }

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(table: &mut BhabhiTable, code: KeyCode) -> TableInput {
        table.key(&KeyEvent::from(code))
    }

    fn action(input: TableInput) -> BhabhiAction {
        match input {
            TableInput::Act(bytes) => postcard::from_bytes(&bytes).unwrap(),
            other => panic!("not an action: {other:?}"),
        }
    }

    #[test]
    fn the_hand_is_grouped_by_suit_and_only_followers_are_played() {
        let mut t = table(view(&hand()), plays(&[1, 3]));
        // Spades, hearts, clubs: A♠, 3♥, K♥, 2♣.
        assert_eq!(t.order(), [SlotId(2), SlotId(3), SlotId(1), SlotId(0)]);
        assert_eq!(t.playable(), [false, true, true, false]);
        assert!(matches!(
            press(&mut t, KeyCode::Enter),
            TableInput::Notice(n) if n == "Follow suit: you hold a ♥"
        ));
        t.cursor_to_playable();
        press(&mut t, KeyCode::Right);
        assert_eq!(
            action(press(&mut t, KeyCode::Enter)),
            BhabhiAction::Play(SlotId(1))
        );
        let names = seating().names;
        assert_eq!(
            t.turn_line(&view(&hand()), &names).to_string(),
            "Follow suit: play a ♥, Enter"
        );
        assert!(t.keys().starts_with("Left/Right: card   Enter: play it"));
    }

    #[test]
    fn without_the_led_suit_any_card_is_a_thulla() {
        let hand = [
            (0, card(Rank::Two, Suit::Clubs)),
            (2, card(Rank::Ace, Suit::Spades)),
        ];
        let t = table(view(&hand), plays(&[0, 2]));
        let names = seating().names;
        let line = t.turn_line(&view(&hand), &names).to_string();
        assert_eq!(line, "No ♥: any card is a thulla and stops the trick");
        let mut v = view(&hand);
        v.opening = true;
        assert!(t
            .turn_line(&v, &names)
            .to_string()
            .contains("first trick goes to the waste"));
    }

    #[test]
    fn the_holder_of_the_ace_of_spades_opens() {
        let mut v = view(&hand());
        v.trick.clear();
        v.led = None;
        v.highest = None;
        v.turn = None;
        v.step = Step::Open;
        v.tricks = 0;
        v.opening = true;
        v.last_trick = None;
        let mut t = table(v.clone(), plays(&[2]));
        let names = seating().names;
        assert_eq!(
            t.turn_line(&v, &names).to_string(),
            "You hold the A♠: Enter opens the game with it"
        );
        t.cursor_to_playable();
        assert_eq!(
            action(press(&mut t, KeyCode::Enter)),
            BhabhiAction::Play(SlotId(2))
        );
        // Everyone else waits, knowing only that someone holds it.
        let mut t = table(v.clone(), Vec::new());
        assert!(!t.my_turn());
        assert_eq!(
            t.turn_line(&v, &names).to_string(),
            "Waiting for the A♠ to open"
        );
        assert!(matches!(
            press(&mut t, KeyCode::Enter),
            TableInput::Notice(n) if n == "Wait for the A♠ to open"
        ));
        assert!(text(&t.trick_notes(&v, &names)).contains("Whoever holds the A♠ opens"));
    }

    #[test]
    fn with_the_lead_and_no_cards_you_draw_from_the_next_player() {
        let mut v = view(&[]);
        v.trick.clear();
        v.led = None;
        v.step = Step::Draw { from: BEA };
        v.known_held
            .insert(BEA, cards(&[(41, card(Rank::King, Suit::Diamonds))]));
        let draws = vec![
            BhabhiAction::Draw(SlotId(40)),
            BhabhiAction::Draw(SlotId(41)),
        ];
        let mut t = table(v.clone(), draws);
        let faces = t.bottom_faces(&v);
        assert_eq!(faces.len(), 2);
        assert_eq!(faces[0].card, None);
        assert_eq!(faces[1].card, Some(card(Rank::King, Suit::Diamonds)));
        assert!(t.keys().contains("card to draw"));
        press(&mut t, KeyCode::Right);
        assert_eq!(
            action(press(&mut t, KeyCode::Enter)),
            BhabhiAction::Draw(SlotId(41))
        );
        let names = seating().names;
        assert!(t
            .turn_line(&v, &names)
            .to_string()
            .contains("pick one of Bea's face-down cards"));
        assert_eq!(
            t.hand_title(&v, &seating()),
            " Draw from Bea's hand · host "
        );
    }

    #[test]
    fn the_trick_sits_in_the_middle_of_the_players() {
        let t = table(view(&hand()), plays(&[1, 3]));
        let drawn = render(110, 26, |f| {
            assert!(t.draw_round(f, f.area(), &seating(), &view(&hand())));
        });
        for text in [
            "Tricks: 3   Waste: 8 cards",
            "╭ Bea ",
            "9 cards",
            "╭ Cy ",
            "11 cards, 1 seen",
            "╭ Dev ",
            "no ♣, away",
            " Trick 4 ",
            "Led ♥: You to play · highest so far: Cy",
            "Bea",
            "│9♥ │",
            // The highest card of the led suit is marked.
            "║Q♥ ║",
            "Waste 8",
            "░",
            "Last trick: You played a thulla; Dev picked up 2 cards: 5♦ A♣",
            "▶ Your hand: 4 cards · host ",
            "Follow suit: play a ♥, Enter",
            // In suit order, the cursor's card (unplayable) first.
            "┃A♠ ┃ ┌───┐ ┌───┐ ┌───┐",
            "┃ A♠┃ │3♥ │ │K♥ │ │2♣ │",
        ] {
            assert!(drawn.contains(text), "{text:?} missing:\n{drawn}");
        }
        let lines: Vec<&str> = drawn.lines().collect();
        let row = |text: &str| lines.iter().position(|l| l.contains(text)).unwrap();
        assert!(row("╭ Cy ") < row("Your hand"));
        let left = |text: &str| lines[row(text)].find(text).unwrap();
        assert!(left("╭ Bea ") < left("╭ Cy ") && left("╭ Cy ") < left("╭ Dev "));
    }

    #[test]
    fn a_watcher_sees_the_trick_and_counts_but_no_hand() {
        let mut v = view(&[]);
        v.hand_sizes.insert(ME, 13);
        v.turn = Some(BEA);
        let mut t = BhabhiTable {
            ready: true,
            ..BhabhiTable::default()
        };
        t.set_view(v.clone());
        let drawn = render(110, 26, |f| {
            assert!(t.draw_round(f, f.area(), &seating(), &v));
        });
        for text in [
            "╭▶ Bea ",
            "│9♥ │",
            " Achal · 13 cards · host ",
            "You are watching: every hand stays hidden",
            "│░░░│",
        ] {
            assert!(drawn.contains(text), "{text:?} missing:\n{drawn}");
        }
        for hidden in ["Your hand", "K♥", "3♥", "A♠"] {
            assert!(!drawn.contains(hidden), "{hidden:?} drawn:\n{drawn}");
        }
        assert!(matches!(
            t.clone().enter(),
            TableInput::Notice(n) if n.contains("watching")
        ));
    }

    #[test]
    fn a_small_terminal_gets_the_lists() {
        let t = table(view(&hand()), plays(&[1, 3]));
        render(70, 18, |f| {
            assert!(!t.draw_round(f, f.area(), &seating(), &view(&hand())));
        });
        let drawn = render(70, 18, |f| {
            t.draw_lists(f, f.area(), &seating(), &view(&hand()));
        });
        for text in [
            " Players ",
            "> You",
            "Cy",
            "seen: 2♣",
            " Trick ",
            "On the table: Bea 9♥",
        ] {
            assert!(drawn.contains(text), "{text:?} missing:\n{drawn}");
        }
    }

    #[test]
    fn each_change_has_its_sound() {
        let mut t = BhabhiTable {
            seat: Some(ME),
            ready: true,
            ..BhabhiTable::default()
        };
        let step = |t: &mut BhabhiTable, v: &BhabhiView, legal: Vec<BhabhiAction>, ended: bool| {
            let before = t.before();
            t.legal = legal;
            t.ended = ended;
            t.set_view(v.clone());
            t.cue_since(before)
        };
        let mut v = view(&hand());
        v.tricks = 0;
        v.trick.clear();
        v.last_trick = None;
        v.step = Step::Open;
        assert_eq!(step(&mut t, &v, Vec::new(), false), Some(Cue::Deal));
        assert_eq!(step(&mut t, &v, Vec::new(), false), None);
        assert_eq!(step(&mut t, &v, plays(&[2]), false), Some(Cue::Turn));
        v.trick = view(&hand()).trick;
        assert_eq!(step(&mut t, &v, Vec::new(), false), Some(Cue::Play));
        v.last_trick = view(&hand()).last_trick;
        assert_eq!(step(&mut t, &v, Vec::new(), false), Some(Cue::Thulla));
        v.away = vec![BEA, ME];
        assert_eq!(step(&mut t, &v, Vec::new(), false), Some(Cue::Win));
        // Getting away is heard once, not again at the end.
        v.away.push(CY);
        v.loser = Some(DEV);
        assert_eq!(step(&mut t, &v, Vec::new(), true), None);

        let mut lost = view(&hand());
        lost.loser = Some(ME);
        let mut t = table(view(&hand()), Vec::new());
        assert_eq!(step(&mut t, &lost, Vec::new(), true), Some(Cue::Lose));
        // A watcher hears neither.
        let mut w = BhabhiTable::default();
        w.set_view(view(&[]));
        assert_eq!(step(&mut w, &lost, Vec::new(), true), None);
    }

    #[test]
    fn results_name_the_loser_and_the_order_of_getting_away() {
        let mut v = view(&[]);
        v.step = Step::Over;
        v.turn = None;
        v.away = vec![BEA, ME, CY];
        v.loser = Some(DEV);
        let names = seating().names;
        let t = table(v.clone(), Vec::new());
        let shown = text(&t.results_lines_for(&v, &names));
        for line in [
            "You got away! Dev lost.",
            "Got away, in order:",
            "  1st  Bea",
            "  2nd  You",
            "  3rd  Cy",
            "Tricks played: 3",
        ] {
            assert!(shown.contains(line), "{line:?} missing:\n{shown}");
        }
        v.away = vec![BEA, CY, DEV];
        v.loser = Some(ME);
        let shown = text(&t.results_lines_for(&v, &names));
        assert!(
            shown.starts_with("You lost: the last one holding cards."),
            "{shown}"
        );
        let w = BhabhiTable::default();
        let shown = text(&w.results_lines_for(&v, &names));
        assert!(shown.starts_with("Achal lost"), "{shown}");
    }

    #[test]
    fn the_leader_may_take_the_next_hand() {
        let mut v = view(&hand());
        v.step = Step::Lead;
        v.trick.clear();
        v.led = None;
        v.highest = None;
        let mut legal = plays(&[0, 1, 2, 3]);
        legal.push(BhabhiAction::Take);
        let mut t = table(v.clone(), legal);
        let names = seating().names;
        assert!(t.keys().contains("t: take the next hand"));
        assert!(t
            .turn_line(&v, &names)
            .to_string()
            .ends_with("or t takes the next hand"));
        assert_eq!(
            action(press(&mut t, KeyCode::Char('t'))),
            BhabhiAction::Take
        );
        // Without the option the key says why.
        let mut off = table(v.clone(), plays(&[0, 1, 2, 3]));
        assert!(!off.keys().contains("take"));
        assert!(matches!(
            press(&mut off, KeyCode::Char('t')),
            TableInput::Notice(n) if n.starts_with("You may take the next hand only")
        ));

        // After the take every seat sees who took whose cards, until the trick ends.
        v.last_take = Some(Take {
            by: ME,
            from: BEA,
            cards: 9,
            trick: v.tricks,
        });
        assert!(text(&t.trick_notes(&v, &names)).contains("You took Bea's 9 cards; Bea got away"));
        let w = BhabhiTable {
            seat: Some(BEA),
            ..table(v.clone(), Vec::new())
        };
        assert!(!text(&w.trick_notes(&v, &names)).contains("You took your"));
        assert!(text(&w.trick_notes(&v, &names)).contains("Achal took your 9 cards; you got away"));
        v.tricks += 1;
        assert!(!text(&t.trick_notes(&v, &names)).contains("took"));
    }

    #[test]
    fn the_debug_form_shows_no_cards() {
        let t = table(view(&hand()), plays(&[1, 3]));
        let shown = format!("{t:?}");
        assert!(!shown.contains('♥') && !shown.contains("King"), "{shown}");
    }
}
