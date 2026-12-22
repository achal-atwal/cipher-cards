//! The 3-2-5 table: the two other players along the top with their quota, tricks taken and
//! pulls due; the trick in the centre with the trump and the last trick; your hand grouped
//! by suit. The match score runs along the top line.
//!
//! The 5-seat names trump after its first five cards with a suit picker. A player that beat
//! its quota last deal then pulls: its hand area shows the backs of the short player's hand
//! to pick one, then its own hand to give a card back (the cards it may give are lit). Then
//! only legal cards are offered: the led suit when you hold it, else any card. Every move
//! comes from the seat's legal actions, so the table never sends one the rules refuse.

use std::fmt;

use cipher_cards_core::{Phase, Seat, SlotId, Suit};
use cipher_cards_net::Snapshot;
use cipher_cards_three_two_five::{
    DealResult, Played, Pull, Step, ThreeTwoFiveAction, ThreeTwoFiveView, TrickResult,
};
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

/// The 3-2-5 game id.
pub const GAME_ID: &str = "three-two-five";

/// The longest name shown over a trick card.
const LABEL: usize = 8;

/// The 3-2-5 table's state: the seat's last view, its legal moves and the cursors.
#[derive(Clone, Default)]
pub struct ThreeTwoFiveTable {
    view: Option<ThreeTwoFiveView>,
    legal: Vec<ThreeTwoFiveAction>,
    seat: Option<Seat>,
    /// The room takes moves: it is playing and not waiting on the dealer.
    ready: bool,
    /// The room game is over.
    ended: bool,
    /// The hand's slots in display order (the registry's: by suit, then rank).
    order: Vec<SlotId>,
    cursor: usize,
    /// The highlighted suit while naming trump.
    suit: usize,
    /// The highlighted card back while pulling.
    pick: usize,
}

// The view holds the seat's cards, which never go to logs.
impl fmt::Debug for ThreeTwoFiveTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreeTwoFiveTable")
            .field("seat", &self.seat)
            .field("ready", &self.ready)
            .field("cards", &self.order.len())
            .field("legal", &self.legal.len())
            .finish_non_exhaustive()
    }
}

/// The table before an update, to tell what changed.
struct Before {
    view: Option<ThreeTwoFiveView>,
    my_turn: bool,
    ended: bool,
}

impl ThreeTwoFiveTable {
    /// Takes the room as the node now reports it; a snapshot without a view (a watcher)
    /// keeps the last one. Returns the sound for what changed, if any.
    pub fn update(&mut self, snapshot: &Snapshot) -> Option<Cue> {
        let before = self.before();
        self.seat = snapshot.seat;
        self.ready = snapshot.phase == Some(Phase::Playing) && !snapshot.awaiting_dealer;
        self.ended = matches!(snapshot.phase, Some(Phase::Ended { .. }));
        self.legal = snapshot
            .legal_actions
            .iter()
            .filter_map(|bytes| postcard::from_bytes(bytes).ok())
            .collect();
        if let Some(view) = snapshot
            .view
            .as_deref()
            .or(snapshot.public_view.as_deref())
            .and_then(|bytes| postcard::from_bytes::<ThreeTwoFiveView>(bytes).ok())
        {
            self.set_view(view);
        }
        self.suit = self.suit.min(self.trumps().len().saturating_sub(1));
        self.pick = self.pick.min(self.pullable().len().saturating_sub(1));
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

    fn set_view(&mut self, view: ThreeTwoFiveView) {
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

    /// The most notable change since `before`: the match won or lost, your turn, the deal,
    /// then a card played.
    fn cue_since(&self, before: Before) -> Option<Cue> {
        let view = self.view.as_ref()?;
        let me = self.seat.filter(|s| view.hand_sizes.contains_key(s));
        if let (Some(me), true) = (me, self.ended && !before.ended) {
            let won = view
                .result
                .as_ref()
                .is_some_and(|r| r.after.leaders().contains(&me));
            return Some(if won { Cue::Win } else { Cue::Lose });
        }
        let old = before.view.as_ref();
        let finished =
            view.last_trick.is_some() && old.map(|b| &b.last_trick) != Some(&view.last_trick);
        let played = !view.trick.is_empty() && old.map(|b| &b.trick) != Some(&view.trick);
        let new_deal = old.is_none_or(|b| b.score != view.score || b.hand.is_empty());
        if self.my_turn() && !before.my_turn {
            Some(Cue::Turn)
        } else if new_deal && !view.hand.is_empty() && view.tricks == 0 && view.trick.is_empty() {
            Some(Cue::Deal)
        } else if finished || played {
            Some(Cue::Play)
        } else {
            None
        }
    }

    /// The seat's last view.
    pub fn view(&self) -> Option<&ThreeTwoFiveView> {
        self.view.as_ref()
    }

    /// The seat's legal moves now.
    pub fn legal(&self) -> &[ThreeTwoFiveAction] {
        &self.legal
    }

    /// The hand's slots in display order.
    pub fn order(&self) -> &[SlotId] {
        &self.order
    }

    /// The seat may act now: name trump, pull, give a card back or play one.
    pub fn my_turn(&self) -> bool {
        self.ready && self.seat.is_some() && !self.legal.is_empty()
    }

    /// Which hand cards (in display order) may be played or given back now.
    pub fn playable(&self) -> Vec<bool> {
        self.order
            .iter()
            .map(|slot| {
                self.legal.contains(&ThreeTwoFiveAction::Play(*slot))
                    || self.legal.contains(&ThreeTwoFiveAction::Give(*slot))
            })
            .collect()
    }

    /// The card slots the seat may pull, in the short player's hand order (empty unless it
    /// is pulling).
    pub fn pullable(&self) -> Vec<SlotId> {
        self.legal
            .iter()
            .filter_map(|a| match a {
                ThreeTwoFiveAction::Pull(slot) => Some(*slot),
                _ => None,
            })
            .collect()
    }

    /// The suits the seat may name trump (empty unless it is naming one).
    pub fn trumps(&self) -> Vec<Suit> {
        self.legal
            .iter()
            .filter_map(|a| match a {
                ThreeTwoFiveAction::Trump(suit) => Some(*suit),
                _ => None,
            })
            .collect()
    }

    /// Takes a key press.
    pub fn key(&mut self, key: &KeyEvent) -> TableInput {
        if self.view.is_none() {
            return TableInput::Ignored;
        }
        let naming = self.trumps().len();
        let pulling = self.pullable().len();
        match key.code {
            KeyCode::Left if naming > 0 => {
                self.suit = self.suit.saturating_sub(1);
                TableInput::Handled
            }
            KeyCode::Right if naming > 0 => {
                self.suit = (self.suit + 1).min(naming - 1);
                TableInput::Handled
            }
            KeyCode::Left if pulling > 0 => {
                self.pick = self.pick.saturating_sub(1);
                TableInput::Handled
            }
            KeyCode::Right if pulling > 0 => {
                self.pick = (self.pick + 1).min(pulling - 1);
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
                Some(_) if view.step == Step::Trump => "Wait for trump to be named".into(),
                Some(_) => "Wait for your turn".into(),
            });
        }
        if let Some(suit) = self.trumps().get(self.suit) {
            return submit(&ThreeTwoFiveAction::Trump(*suit));
        }
        if let Some(slot) = self.pullable().get(self.pick) {
            return submit(&ThreeTwoFiveAction::Pull(*slot));
        }
        let Some(slot) = self.order.get(self.cursor).copied() else {
            return TableInput::Ignored;
        };
        let action = if view.step == Step::Give {
            ThreeTwoFiveAction::Give(slot)
        } else {
            ThreeTwoFiveAction::Play(slot)
        };
        if self.legal.contains(&action) {
            return submit(&action);
        }
        TableInput::Notice(match (view.step, view.led) {
            (Step::Give, _) => {
                "Give back another card, from a suit you hold three or more of".into()
            }
            (_, Some(led)) => format!("Follow suit: you hold a {}", led.symbol()),
            _ => "That card cannot be played now".into(),
        })
    }

    /// The table's keys, for the footer.
    pub fn keys(&self) -> &'static str {
        let step = self.view.as_ref().map(|v| v.step);
        if self.my_turn() && !self.trumps().is_empty() {
            "Left/Right: suit   Enter: name it trump   l: leave"
        } else if self.my_turn() && !self.pullable().is_empty() {
            "Left/Right: card   Enter: pull it   l: leave"
        } else if self.my_turn() && step == Some(Step::Give) {
            "Left/Right: card   Enter: give it back   l: leave"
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

    /// The two other players along the top, the trick in the centre and your hand as
    /// cards; `false` (nothing drawn) when the area is too small.
    fn draw_round(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        seating: &Seating,
        view: &ThreeTwoFiveView,
    ) -> bool {
        let names = &seating.names;
        let inner_width = area.width.saturating_sub(2);
        let watched = self.watching(view).then(|| self.near(view)).flatten();
        let held = match watched {
            Some(seat) => self.held(view, seat),
            None => view.hand.len().max(self.pullable().len()),
        };
        let Some(rows) = cards::hand_rows(held.max(1), inner_width) else {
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
        let needed = notes + 1 + usize::from(cards::HEIGHT) + 2 + 2;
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

    /// This node holds no hand in the game: a watcher, or a seat that joined after the start.
    fn watching(&self, view: &ThreeTwoFiveView) -> bool {
        self.seat
            .is_none_or(|me| !view.hand_sizes.contains_key(&me))
    }

    /// The player at the bottom of the table: you, or for a watcher the lowest seat.
    fn near(&self, view: &ThreeTwoFiveView) -> Option<Seat> {
        match self.seat {
            Some(me) if view.hand_sizes.contains_key(&me) => Some(me),
            _ => view.hand_sizes.keys().next().copied(),
        }
    }

    /// The other players in seat order (the order of play), starting after the bottom one.
    fn others(&self, view: &ThreeTwoFiveView) -> Vec<Seat> {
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

    fn held(&self, view: &ThreeTwoFiveView, seat: Seat) -> usize {
        view.hand_sizes.get(&seat).map_or(0, |n| usize::from(*n))
    }

    /// "3 of 5 tricks" for `seat` this deal.
    fn tricks_text(view: &ThreeTwoFiveView, seat: Seat) -> String {
        let taken = view.taken.get(&seat).copied().unwrap_or(0);
        format!("{taken} of {} tricks", view.chairs.quota(seat))
    }

    fn badge(&self, view: &ThreeTwoFiveView, seating: &Seating, seat: Seat) -> Badge {
        Badge {
            name: self.who_cap(&seating.names, seat),
            turn: view.turn == Some(seat),
            lines: vec![
                Line::from(Self::tricks_text(view, seat)),
                Line::from(self.tags(view, seating, seat).join(", ")).dim(),
            ],
        }
    }

    /// Dealer, pulls due, the suits `seat` has shown it lacks, then host and away.
    fn tags(&self, view: &ThreeTwoFiveView, seating: &Seating, seat: Seat) -> Vec<String> {
        let names = &seating.names;
        let mut tags = Vec::new();
        if view.chairs.dealer == seat {
            tags.push("dealer".into());
        }
        for pull in view.pulls.iter().filter(|p| p.from == seat) {
            tags.push(format!(
                "loses {} to {}",
                pull.cards,
                self.who(names, pull.to)
            ));
        }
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

    /// The deal of the match, the trump and the points so far.
    fn status_line(&self, view: &ThreeTwoFiveView, names: &Names) -> Line<'static> {
        let deal = view.score.deals.saturating_add(1).min(view.deals);
        let mut parts = vec![format!("Deal {deal} of {}", view.deals)];
        parts.push(match view.trump {
            Some(trump) => format!("Trump: {}", trump.symbol()),
            None => "Trump: not named".into(),
        });
        let points: Vec<String> = view
            .score
            .points
            .iter()
            .map(|(seat, p)| format!("{} {p}", self.who_cap(names, *seat)))
            .collect();
        parts.push(format!("Points: {}", points.join(", ")));
        Line::from(parts.join("   "))
    }

    fn draw_felt(&self, frame: &mut Frame<'_>, area: Rect, view: &ThreeTwoFiveView, names: &Names) {
        let felt = Style::new().green();
        let title = match (view.step, view.trump) {
            (Step::Over, _) => " Match over ".to_owned(),
            (_, None) => " Naming trump ".to_owned(),
            (_, Some(trump)) => format!(" Trick {} · trump {} ", view.tricks + 1, trump.symbol()),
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

    /// The trick's cards under their players' names, the winning card marked; `false`
    /// (nothing drawn) when they do not fit.
    fn draw_band(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        view: &ThreeTwoFiveView,
        names: &Names,
    ) -> bool {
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
                (used <= area.width).then_some(slots)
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
                lit: is_winning(view, played),
                ..Face::up(played.card)
            };
            let row = Rect::new(x, area.y + 1, cards::WIDTH, cards::HEIGHT);
            cards::draw_row(frame.buffer_mut(), row, &[face]);
            x += width + 1;
        }
        if view.trick.is_empty() && view.step == Step::Play {
            frame.render_widget(
                Line::from("No cards played to this trick yet").dim(),
                Rect::new(area.x, area.y + 1, area.width, 1),
            );
        }
        true
    }

    /// The trick as one line of text, for a narrow centre or the lists.
    fn trick_text(&self, view: &ThreeTwoFiveView, names: &Names) -> Vec<Line<'static>> {
        let mut spans = vec![Span::raw("On the table: ")];
        if view.trick.is_empty() {
            spans.push(Span::raw("nothing").dim());
        }
        for played in &view.trick {
            spans.push(Span::raw(format!("{} ", self.who_cap(names, played.seat))));
            let style = if is_winning(view, played) {
                Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else {
                Style::new()
            };
            spans.push(card_span(played.card, style));
            spans.push(Span::raw("  "));
        }
        vec![Line::from(spans)]
    }

    /// What the game waits for, and how the trick stands.
    fn trick_notes(&self, view: &ThreeTwoFiveView, names: &Names) -> Vec<Line<'static>> {
        let turn = view.turn.map(|t| self.who_cap(names, t));
        let first = match (view.step, turn) {
            (Step::Trump, Some(who)) => format!("{who} must take 5 and names trump on five cards"),
            (Step::Pull, Some(who)) => match view.pulls.first() {
                Some(p) => format!(
                    "{who} to pull a card from {}'s hand",
                    self.who(names, p.from)
                ),
                None => format!("{who} to pull a card"),
            },
            (Step::Give, Some(who)) => match view.pulls.first() {
                Some(p) => format!("{who} to give a card back to {}", self.who(names, p.from)),
                None => format!("{who} to give a card back"),
            },
            (Step::Play, Some(who)) if view.trick.is_empty() => format!("{who} to lead any card"),
            (Step::Play, Some(who)) => {
                let led = view.led.map(|s| s.symbol().to_string()).unwrap_or_default();
                let mut text = format!("Led {led}: {who} to play");
                if let Some(win) = view.winning {
                    text.push_str(&format!(" · winning: {}", self.who(names, win)));
                }
                text
            }
            (Step::Dealing, _) => "The dealers are turning the card up...".to_owned(),
            (Step::Over, _) => match view.result.as_ref() {
                Some(DealResult {
                    revoke: Some(revoker),
                    ..
                }) => format!(
                    "{} played a suit they had shown they lack: the deal is over",
                    self.who_cap(names, *revoker)
                ),
                Some(r) if !r.bad_returns.is_empty() => {
                    let who: Vec<String> = r
                        .bad_returns
                        .iter()
                        .map(|s| self.who_cap(names, *s))
                        .collect();
                    format!(
                        "{} gave back a card from a suit held fewer than three of: penalized",
                        who.join(" and ")
                    )
                }
                _ => "The match is over".to_owned(),
            },
            _ => String::new(),
        };
        let mut lines = vec![Line::from(first).bold()];
        if !view.pulls.is_empty() {
            let pulls: Vec<String> = view
                .pulls
                .iter()
                .map(|p| self.pull_text(names, p))
                .collect();
            lines.push(Line::from(format!("Pulls this deal: {}", pulls.join("; "))).dim());
        }
        lines
    }

    fn pull_text(&self, names: &Names, pull: &Pull) -> String {
        format!(
            "{} from {} to {}",
            count(usize::from(pull.cards), "card", "cards"),
            self.who(names, pull.from),
            self.who(names, pull.to)
        )
    }

    /// The last trick, or at a deal's start how the last deal went.
    fn last_lines(&self, view: &ThreeTwoFiveView, names: &Names) -> Vec<Line<'static>> {
        if let Some(last) = &view.last_trick {
            return vec![self.trick_result_line(last, names)];
        }
        let Some(deal) = &view.last_deal else {
            return vec![Line::from("No trick finished yet").dim()];
        };
        let tricks: Vec<String> = deal
            .tricks
            .iter()
            .map(|(seat, t)| {
                format!(
                    "{} {t} of {}",
                    self.who_cap(names, *seat),
                    deal.chairs.quota(*seat)
                )
            })
            .collect();
        vec![Line::from(format!("Last deal: {}", tricks.join(", "))).dim()]
    }

    fn trick_result_line(&self, last: &TrickResult, names: &Names) -> Line<'static> {
        let won = last
            .cards
            .iter()
            .find(|p| p.seat == last.winner)
            .map(|p| p.card);
        let mut spans = vec![Span::raw(format!(
            "Last trick: {} won",
            self.who_cap(names, last.winner)
        ))];
        if let Some(card) = won {
            spans.push(Span::raw(" with "));
            spans.push(card_span(card, Style::new()));
        }
        spans.push(Span::raw(":  "));
        for p in &last.cards {
            spans.push(card_span(p.card, Style::new()));
            spans.push(Span::raw(" "));
        }
        Line::from(spans)
    }

    /// Your hand along the bottom, or while pulling the backs of the hand you pull from (the
    /// cards you gave back to it dimmed).
    fn bottom_faces(&self, view: &ThreeTwoFiveView) -> Vec<Face> {
        let pullable = self.pullable();
        if !pullable.is_empty() {
            let given: Vec<SlotId> = view
                .returns
                .iter()
                .filter(|r| Some(r.seat) == self.seat)
                .map(|r| r.slot)
                .collect();
            return pullable
                .iter()
                .enumerate()
                .map(|(i, slot)| Face {
                    cursor: i == self.pick,
                    raised: i == self.pick,
                    dim: given.contains(slot),
                    ..Face::back()
                })
                .collect();
        }
        let picking = self.my_turn() && self.trumps().is_empty();
        let playable = self.playable();
        self.order
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                view.hand.get(slot).map(|card| Face {
                    card: Some(*card),
                    cursor: picking && i == self.cursor,
                    raised: picking && i == self.cursor,
                    dim: picking && !playable.get(i).copied().unwrap_or(false),
                    lit: false,
                })
            })
            .collect()
    }

    fn hand_title(&self, view: &ThreeTwoFiveView, seating: &Seating) -> String {
        let me = self.seat;
        if !self.pullable().is_empty() {
            let from = view.pulls.first().map(|p| p.from);
            return match from {
                Some(from) => format!(" Pull from {}'s hand ", self.who(&seating.names, from)),
                None => " Pull a card ".to_owned(),
            };
        }
        let mut title = format!(" Your hand: {} ", count(view.hand.len(), "card", "cards"));
        if let Some(me) = me {
            title.push_str(&format!("· {} ", Self::tricks_text(view, me)));
            if view.chairs.dealer == me {
                title.push_str("· dealer ");
            }
        }
        if me.is_some() && seating.host == me {
            title.push_str("· host ");
        }
        title
    }

    fn draw_hand(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        view: &ThreeTwoFiveView,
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

    fn turn_line(&self, view: &ThreeTwoFiveView, names: &Names) -> Line<'static> {
        if view.step == Step::Over {
            return Line::from("The match is over.").bold();
        }
        if !self.ready {
            return Line::from("Waiting for the room...").dim();
        }
        if !self.my_turn() {
            return match (view.step, view.turn) {
                (Step::Dealing, _) => Line::from("The dealers are turning a card up...").dim(),
                (Step::Trump, Some(turn)) => Line::from(format!(
                    "Waiting for {} to name trump",
                    self.who(names, turn)
                )),
                (Step::Pull | Step::Give, Some(turn)) => Line::from(format!(
                    "Waiting for {} to pull and give a card back",
                    self.who(names, turn)
                )),
                (_, Some(turn)) => Line::from(format!("Waiting for {}", self.who(names, turn))),
                _ => Line::from(""),
            };
        }
        let trumps = self.trumps();
        if !trumps.is_empty() {
            let mut spans = vec![Span::raw("Name trump: ").bold().green()];
            for (i, suit) in trumps.iter().enumerate() {
                let style = if i == self.suit {
                    Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
                } else {
                    Style::new()
                };
                let style = if suit.is_red() { style.red() } else { style };
                spans.push(Span::styled(format!(" {} ", suit.symbol()), style));
                spans.push(Span::raw(" "));
            }
            spans.push(Span::raw(" Enter names it").dim());
            return Line::from(spans);
        }
        if !self.pullable().is_empty() {
            return Line::from("Pick a card to pull, Enter pulls it")
                .bold()
                .green();
        }
        if view.step == Step::Give {
            return Line::from("Give a card back from a suit you hold three or more of, Enter")
                .bold()
                .green();
        }
        let led = view.led.map(|s| s.symbol().to_string()).unwrap_or_default();
        let text = if view.trick.is_empty() {
            "Your lead: pick any card, Enter plays it".to_owned()
        } else if self.follows(view) {
            format!("Follow suit: play a {led}, Enter")
        } else {
            format!("No {led}: play any card, a trump or a discard")
        };
        Line::from(text).bold().green()
    }

    /// The seat can follow the led suit with some card it may play.
    fn follows(&self, view: &ThreeTwoFiveView) -> bool {
        self.legal.iter().any(|a| match a {
            ThreeTwoFiveAction::Play(slot) => {
                view.led.is_some() && view.hand.get(slot).map(|c| c.suit) == view.led
            }
            _ => false,
        })
    }

    /// The table as lists: status, players, trick and hand, for small terminals.
    fn draw_lists(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        seating: &Seating,
        view: &ThreeTwoFiveView,
    ) {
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
                .block(Block::bordered().title(" 3-2-5 ")),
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

    fn player_lines(&self, view: &ThreeTwoFiveView, seating: &Seating) -> Vec<Line<'static>> {
        let names = &seating.names;
        let width = view
            .hand_sizes
            .keys()
            .map(|s| self.who_cap(names, *s).chars().count())
            .max()
            .unwrap_or(0);
        let mut lines = Vec::new();
        for seat in view.chairs.order() {
            let turn = view.turn == Some(seat);
            let name = self.who_cap(names, seat);
            let line = Line::from(format!(
                "{} {name:<width$} {:>14}  {}",
                if turn { ">" } else { " " },
                Self::tricks_text(view, seat),
                self.tags(view, seating, seat).join(", ")
            ));
            lines.push(if turn { line.bold() } else { line });
        }
        lines
    }

    fn hand_lines(&self, view: &ThreeTwoFiveView, names: &Names) -> Vec<Line<'static>> {
        let mut cards = Vec::new();
        let picking = self.my_turn() && self.trumps().is_empty();
        for face in self.bottom_faces(view) {
            let mut style = Style::new();
            if face.cursor || (!picking && face.raised) {
                style = style.add_modifier(Modifier::REVERSED);
            }
            if face.dim {
                style = style.add_modifier(Modifier::DIM);
            }
            cards.push(Span::styled(" ", style));
            if let Some(card) = face.card {
                cards.push(card_span(card, style));
            }
            cards.push(Span::styled(" ", style));
            cards.push(Span::raw(" "));
        }
        vec![self.turn_line(view, names), Line::from(cards)]
    }

    /// How the match ended, for the Results screen.
    pub fn results(&self, snapshot: &Snapshot) -> Vec<Line<'static>> {
        let Some(view) = &self.view else {
            return vec![Line::from("The game is over.")];
        };
        self.results_lines_for(view, &names_of(snapshot))
    }

    fn results_lines_for(&self, view: &ThreeTwoFiveView, names: &Names) -> Vec<Line<'static>> {
        let Some(result) = &view.result else {
            return vec![Line::from("The game ended before the match was over.").bold()];
        };
        let score = &result.after;
        let leaders = score.leaders();
        let me = self.seat.filter(|s| view.hand_sizes.contains_key(s));
        let shown: Vec<String> = leaders.iter().map(|s| self.who_cap(names, *s)).collect();
        let headline = match (me, leaders.len()) {
            (Some(me), 1) if leaders.contains(&me) => {
                Line::from("You won the match!").bold().green()
            }
            (Some(me), _) if leaders.contains(&me) => {
                Line::from(format!("You share the match with {}", others_of(&shown)))
                    .bold()
                    .green()
            }
            (_, 1) => Line::from(format!("{} won the match.", shown.join(""))).bold(),
            _ => Line::from(format!("{} share the match.", shown.join(" and "))).bold(),
        };
        let mut lines = vec![headline, Line::from("")];
        lines.push(Line::from(format!(
            "Points after {}:",
            count(usize::from(score.deals), "deal", "deals")
        )));
        let mut ranked: Vec<(Seat, u16)> = score.points.iter().map(|(s, p)| (*s, *p)).collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for (seat, points) in ranked {
            lines.push(Line::from(format!(
                "  {:<12} {points:>3}",
                self.who_cap(names, seat)
            )));
        }
        lines.push(Line::from(""));
        let tricks: Vec<String> = result
            .tricks
            .iter()
            .map(|(seat, t)| {
                format!(
                    "{} {t} of {}",
                    self.who_cap(names, *seat),
                    result.chairs.quota(*seat)
                )
            })
            .collect();
        lines.push(Line::from(format!("Last deal: {}", tricks.join(", "))).dim());
        lines
    }
}

/// The names other than "You" joined for a sentence.
fn others_of(shown: &[String]) -> String {
    shown
        .iter()
        .filter(|n| n.as_str() != "You")
        .cloned()
        .collect::<Vec<_>>()
        .join(" and ")
}

/// The played card wins the trick so far.
fn is_winning(view: &ThreeTwoFiveView, played: &Played) -> bool {
    view.winning == Some(played.seat)
}

fn submit(action: &ThreeTwoFiveAction) -> TableInput {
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
    use cipher_cards_core::{Card, Rank};
    use cipher_cards_three_two_five::{Chairs, MatchScore, Return};

    const ME: Seat = Seat(0);
    const BEA: Seat = Seat(1);
    const CY: Seat = Seat(2);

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
            ]
            .into_iter()
            .collect(),
            host: Some(ME),
            away: SeatSet::new(),
        }
    }

    use cipher_cards_core::SeatSet;

    fn score(deals: u8, points: [u16; 3]) -> MatchScore {
        MatchScore {
            deals,
            dealer: CY,
            points: [(ME, points[0]), (BEA, points[1]), (CY, points[2])]
                .into_iter()
                .collect(),
            pulls: vec![Pull {
                from: BEA,
                to: ME,
                cards: 1,
            }],
        }
    }

    /// The second deal of six, spades trump: Bea led the 9♥ and Cy trumped with the 8♠;
    /// my turn to follow with `hand`.
    fn view(hand: &[(u16, Card)]) -> ThreeTwoFiveView {
        ThreeTwoFiveView {
            deals: 6,
            score: score(1, [6, 2, 2]),
            last_deal: None,
            chairs: Chairs {
                five: ME,
                three: BEA,
                dealer: CY,
            },
            hand: cards(hand),
            hand_sizes: [(ME, hand.len() as u16), (BEA, 6), (CY, 6)]
                .into_iter()
                .collect(),
            trump: Some(Suit::Spades),
            trick: vec![
                Played {
                    seat: BEA,
                    slot: SlotId(20),
                    card: card(Rank::Nine, Suit::Hearts),
                },
                Played {
                    seat: CY,
                    slot: SlotId(21),
                    card: card(Rank::Eight, Suit::Spades),
                },
            ],
            led: Some(Suit::Hearts),
            winning: Some(CY),
            taken: [(ME, 2), (BEA, 1), (CY, 0)].into_iter().collect(),
            pulls: vec![Pull {
                from: BEA,
                to: ME,
                cards: 1,
            }],
            returns: Vec::new(),
            voids: [(CY, [Suit::Hearts].into_iter().collect::<BTreeSet<_>>())]
                .into_iter()
                .collect(),
            turn: Some(ME),
            step: Step::Play,
            tricks: 3,
            last_trick: Some(TrickResult {
                cards: vec![
                    Played {
                        seat: ME,
                        slot: SlotId(1),
                        card: card(Rank::Ace, Suit::Clubs),
                    },
                    Played {
                        seat: BEA,
                        slot: SlotId(5),
                        card: card(Rank::King, Suit::Clubs),
                    },
                    Played {
                        seat: CY,
                        slot: SlotId(10),
                        card: card(Rank::Eight, Suit::Clubs),
                    },
                ],
                winner: ME,
            }),
            result: None,
        }
    }

    fn hand() -> Vec<(u16, Card)> {
        vec![
            (0, card(Rank::Ten, Suit::Clubs)),
            (2, card(Rank::King, Suit::Hearts)),
            (3, card(Rank::Ace, Suit::Spades)),
            (4, card(Rank::Eight, Suit::Hearts)),
        ]
    }

    fn table(view: ThreeTwoFiveView, legal: Vec<ThreeTwoFiveAction>) -> ThreeTwoFiveTable {
        let mut table = ThreeTwoFiveTable {
            seat: Some(ME),
            ready: true,
            legal,
            ..ThreeTwoFiveTable::default()
        };
        table.set_view(view);
        table
    }

    fn plays(slots: &[u16]) -> Vec<ThreeTwoFiveAction> {
        slots
            .iter()
            .map(|s| ThreeTwoFiveAction::Play(SlotId(*s)))
            .collect()
    }

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(table: &mut ThreeTwoFiveTable, code: KeyCode) -> TableInput {
        table.key(&KeyEvent::from(code))
    }

    fn action(input: TableInput) -> ThreeTwoFiveAction {
        match input {
            TableInput::Act(bytes) => postcard::from_bytes(&bytes).unwrap(),
            other => panic!("not an action: {other:?}"),
        }
    }

    #[test]
    fn the_hand_is_grouped_by_suit_and_only_followers_are_played() {
        let mut t = table(view(&hand()), plays(&[2, 4]));
        // Spades, hearts, clubs: A♠, 8♥, K♥, 10♣.
        assert_eq!(t.order(), [SlotId(3), SlotId(4), SlotId(2), SlotId(0)]);
        assert_eq!(t.playable(), [false, true, true, false]);
        assert!(matches!(
            press(&mut t, KeyCode::Enter),
            TableInput::Notice(n) if n == "Follow suit: you hold a ♥"
        ));
        t.cursor_to_playable();
        press(&mut t, KeyCode::Right);
        assert_eq!(
            action(press(&mut t, KeyCode::Enter)),
            ThreeTwoFiveAction::Play(SlotId(2))
        );
        let names = seating().names;
        assert_eq!(
            t.turn_line(&view(&hand()), &names).to_string(),
            "Follow suit: play a ♥, Enter"
        );
    }

    #[test]
    fn the_five_seat_names_trump_with_the_suit_picker() {
        let mut v = view(&hand());
        v.step = Step::Trump;
        v.trump = None;
        v.trick.clear();
        v.led = None;
        v.winning = None;
        v.tricks = 0;
        v.last_trick = None;
        let legal = Suit::ALL
            .into_iter()
            .map(ThreeTwoFiveAction::Trump)
            .collect();
        let mut t = table(v.clone(), legal);
        assert_eq!(t.trumps().len(), 4);
        assert!(t.keys().contains("name it trump"));
        let names = seating().names;
        let line = t.turn_line(&v, &names).to_string();
        assert!(line.starts_with("Name trump:  ♣   ♦   ♥   ♠"), "{line}");
        press(&mut t, KeyCode::Right);
        press(&mut t, KeyCode::Right);
        press(&mut t, KeyCode::Right);
        press(&mut t, KeyCode::Right);
        assert_eq!(
            action(press(&mut t, KeyCode::Enter)),
            ThreeTwoFiveAction::Trump(Suit::Spades)
        );
        // The others wait for it.
        let mut w = table(v.clone(), Vec::new());
        assert_eq!(
            w.turn_line(&v, &names).to_string(),
            "Waiting for you to name trump"
        );
        w.seat = Some(BEA);
        assert_eq!(
            w.turn_line(&v, &names).to_string(),
            "Waiting for Achal to name trump"
        );
        assert!(matches!(
            w.enter(),
            TableInput::Notice(n) if n == "Wait for trump to be named"
        ));
        assert!(text(&w.trick_notes(&v, &names)).contains("Achal must take 5 and names trump"));
    }

    #[test]
    fn the_trick_sits_between_the_two_players() {
        let t = table(view(&hand()), plays(&[2, 4]));
        let drawn = render(100, 26, |f| {
            assert!(t.draw_round(f, f.area(), &seating(), &view(&hand())));
        });
        for text in [
            "Deal 2 of 6   Trump: ♠   Points: You 6, Bea 2, Cy 2",
            "╭ Bea ",
            "1 of 3 tricks",
            "loses 1 to you",
            "╭ Cy ",
            "0 of 2 tricks",
            "dealer, no ♥",
            " Trick 4 · trump ♠ ",
            "Led ♥: You to play · winning: Cy",
            "Pulls this deal: 1 card from Bea to you",
            "│9♥ │",
            // The winning card is marked.
            "║8♠ ║",
            "Last trick: You won with A♣:",
            "▶ Your hand: 4 cards · 2 of 5 tricks · host ",
            "Follow suit: play a ♥, Enter",
        ] {
            assert!(drawn.contains(text), "{text:?} missing:\n{drawn}");
        }
        let lines: Vec<&str> = drawn.lines().collect();
        let row = |text: &str| lines.iter().position(|l| l.contains(text)).unwrap();
        assert!(row("╭ Cy ") < row("Your hand"));
        let left = |text: &str| lines[row(text)].find(text).unwrap();
        assert!(left("╭ Bea ") < left("╭ Cy "));
    }

    /// The first deal's pull: Bea fell a trick short, so I pull one of her cards blind and
    /// give one back.
    fn pulling() -> ThreeTwoFiveView {
        let mut v = view(&hand());
        v.step = Step::Pull;
        v.trick.clear();
        v.led = None;
        v.winning = None;
        v.tricks = 0;
        v.last_trick = None;
        v
    }

    #[test]
    fn the_puller_picks_a_card_back_blind_then_gives_one_back() {
        let v = pulling();
        let pulls = [10, 11, 12]
            .into_iter()
            .map(|s| ThreeTwoFiveAction::Pull(SlotId(s)))
            .collect();
        let mut t = table(v.clone(), pulls);
        let names = seating().names;
        assert!(t.keys().contains("pull it"));
        assert_eq!(t.hand_title(&v, &seating()), " Pull from Bea's hand ");
        assert!(text(&t.trick_notes(&v, &names)).starts_with("You to pull a card from Bea's hand"));
        let faces = t.bottom_faces(&v);
        assert_eq!(faces.len(), 3);
        assert!(faces.iter().all(|f| f.card.is_none()));
        press(&mut t, KeyCode::Right);
        press(&mut t, KeyCode::Right);
        press(&mut t, KeyCode::Right);
        assert_eq!(
            action(press(&mut t, KeyCode::Enter)),
            ThreeTwoFiveAction::Pull(SlotId(12))
        );
        // A card given back to her earlier is dimmed.
        let mut again = v.clone();
        again.returns.push(Return {
            seat: ME,
            to: BEA,
            pulled: SlotId(9),
            slot: SlotId(11),
            hand: Vec::new(),
        });
        let faces = t.bottom_faces(&again);
        assert_eq!(
            faces.iter().map(|f| f.dim).collect::<Vec<_>>(),
            [false, true, false]
        );

        // Then my hand, with only the cards I may give back lit.
        let mut give = v.clone();
        give.step = Step::Give;
        let mut t = table(
            give.clone(),
            vec![
                ThreeTwoFiveAction::Give(SlotId(2)),
                ThreeTwoFiveAction::Give(SlotId(4)),
            ],
        );
        assert!(t.keys().contains("give it back"));
        assert_eq!(t.playable(), [false, true, true, false]);
        assert!(t
            .turn_line(&give, &names)
            .to_string()
            .starts_with("Give a card back"));
        assert!(matches!(
            press(&mut t, KeyCode::Enter),
            TableInput::Notice(n) if n.starts_with("Give back another card")
        ));
        press(&mut t, KeyCode::Right);
        assert_eq!(
            action(press(&mut t, KeyCode::Enter)),
            ThreeTwoFiveAction::Give(SlotId(4))
        );
        // The others wait.
        let w = ThreeTwoFiveTable {
            seat: Some(BEA),
            ..table(give.clone(), Vec::new())
        };
        assert_eq!(
            w.turn_line(&give, &names).to_string(),
            "Waiting for Achal to pull and give a card back"
        );
    }

    #[test]
    fn a_bad_give_back_is_shown_at_the_end() {
        let mut v = view(&hand());
        v.step = Step::Over;
        v.result = Some(DealResult {
            chairs: v.chairs,
            tricks: BTreeMap::new(),
            revoke: None,
            bad_returns: vec![BEA],
            after: score(2, [6, 2, 2]),
        });
        let t = table(v.clone(), Vec::new());
        let names = seating().names;
        assert!(text(&t.trick_notes(&v, &names))
            .starts_with("Bea gave back a card from a suit held fewer than three of"));
    }

    #[test]
    fn the_last_trick_and_deal_are_shown() {
        let mut v = view(&hand());
        let t = table(v.clone(), Vec::new());
        let names = seating().names;
        assert!(text(&t.last_lines(&v, &names)).starts_with("Last trick: You won with A♣:"));
        v.last_trick = None;
        v.last_deal = Some(DealResult {
            chairs: Chairs {
                five: CY,
                three: ME,
                dealer: BEA,
            },
            tricks: [(ME, 6), (BEA, 2), (CY, 2)].into_iter().collect(),
            revoke: None,
            bad_returns: Vec::new(),
            after: score(1, [6, 2, 2]),
        });
        assert_eq!(
            text(&t.last_lines(&v, &names)),
            "Last deal: You 6 of 3, Bea 2 of 2, Cy 2 of 5"
        );
    }

    #[test]
    fn a_watcher_sees_the_trick_and_counts_but_no_hand() {
        let mut v = view(&[]);
        v.hand_sizes.insert(ME, 7);
        v.turn = Some(BEA);
        let mut t = ThreeTwoFiveTable {
            ready: true,
            ..ThreeTwoFiveTable::default()
        };
        t.set_view(v.clone());
        let drawn = render(100, 26, |f| {
            assert!(t.draw_round(f, f.area(), &seating(), &v));
        });
        for text in [
            "╭▶ Bea ",
            "│9♥ │",
            " Achal · 2 of 5 tricks · host ",
            "You are watching: every hand stays hidden",
            "│░░░│",
        ] {
            assert!(drawn.contains(text), "{text:?} missing:\n{drawn}");
        }
        for hidden in ["Your hand", "K♥", "10♣", "A♠"] {
            assert!(!drawn.contains(hidden), "{hidden:?} drawn:\n{drawn}");
        }
        assert!(matches!(
            t.clone().enter(),
            TableInput::Notice(n) if n.contains("watching")
        ));
    }

    #[test]
    fn a_small_terminal_gets_the_lists() {
        let t = table(view(&hand()), plays(&[2, 4]));
        render(70, 18, |f| {
            assert!(!t.draw_round(f, f.area(), &seating(), &view(&hand())));
        });
        let drawn = render(70, 18, |f| {
            t.draw_lists(f, f.area(), &seating(), &view(&hand()));
        });
        for text in [
            " Players ",
            "> You",
            "2 of 5 tricks",
            " Trick ",
            "On the table: Bea 9♥",
        ] {
            assert!(drawn.contains(text), "{text:?} missing:\n{drawn}");
        }
    }

    #[test]
    fn each_change_has_its_sound() {
        let mut t = ThreeTwoFiveTable {
            seat: Some(ME),
            ready: true,
            ..ThreeTwoFiveTable::default()
        };
        let step = |t: &mut ThreeTwoFiveTable,
                    v: &ThreeTwoFiveView,
                    legal: Vec<ThreeTwoFiveAction>,
                    ended: bool| {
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
        v.step = Step::Trump;
        v.turn = Some(BEA);
        assert_eq!(step(&mut t, &v, Vec::new(), false), Some(Cue::Deal));
        assert_eq!(step(&mut t, &v, Vec::new(), false), None);
        v.trick = view(&hand()).trick;
        assert_eq!(step(&mut t, &v, Vec::new(), false), Some(Cue::Play));
        assert_eq!(step(&mut t, &v, plays(&[2]), false), Some(Cue::Turn));
        v.last_trick = view(&hand()).last_trick;
        assert_eq!(step(&mut t, &v, Vec::new(), false), Some(Cue::Play));

        let mut over = view(&hand());
        over.step = Step::Over;
        over.result = Some(DealResult {
            chairs: over.chairs,
            tricks: BTreeMap::new(),
            revoke: None,
            bad_returns: Vec::new(),
            after: score(6, [30, 14, 16]),
        });
        let mut t = table(view(&hand()), Vec::new());
        assert_eq!(step(&mut t, &over, Vec::new(), true), Some(Cue::Win));
        let mut lost = over.clone();
        lost.result.as_mut().unwrap().after = score(6, [10, 30, 20]);
        let mut t = table(view(&hand()), Vec::new());
        assert_eq!(step(&mut t, &lost, Vec::new(), true), Some(Cue::Lose));
        // A watcher hears neither.
        let mut w = ThreeTwoFiveTable::default();
        w.set_view(view(&[]));
        let mut watched = lost.clone();
        watched.hand.clear();
        assert_eq!(step(&mut w, &watched, Vec::new(), true), None);
    }

    #[test]
    fn results_rank_the_players_by_points() {
        let mut v = view(&[]);
        v.step = Step::Over;
        v.result = Some(DealResult {
            chairs: v.chairs,
            tricks: [(ME, 5), (BEA, 3), (CY, 2)].into_iter().collect(),
            revoke: None,
            bad_returns: Vec::new(),
            after: score(6, [22, 22, 16]),
        });
        let names = seating().names;
        let t = table(v.clone(), Vec::new());
        let shown = text(&t.results_lines_for(&v, &names));
        for line in [
            "You share the match with Bea",
            "Points after 6 deals:",
            "  You           22",
            "  Bea           22",
            "  Cy            16",
            "Last deal: You 5 of 5, Bea 3 of 3, Cy 2 of 2",
        ] {
            assert!(shown.contains(line), "{line:?} missing:\n{shown}");
        }
        v.result.as_mut().unwrap().after = score(6, [10, 30, 20]);
        let shown = text(&t.results_lines_for(&v, &names));
        assert!(shown.starts_with("Bea won the match."), "{shown}");
        let w = ThreeTwoFiveTable::default();
        v.result.as_mut().unwrap().after = score(6, [30, 30, 0]);
        let shown = text(&w.results_lines_for(&v, &names));
        assert!(
            shown.starts_with("Achal and Bea share the match."),
            "{shown}"
        );
    }

    #[test]
    fn the_debug_form_shows_no_cards() {
        let t = table(view(&hand()), plays(&[2, 4]));
        let shown = format!("{t:?}");
        assert!(!shown.contains('♥') && !shown.contains("King"), "{shown}");
    }
}
