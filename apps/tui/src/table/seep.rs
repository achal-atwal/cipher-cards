//! The Seep table: your hand, the floor (loose cards and houses), the last move, the
//! captured piles and the running match, with the last deal's score while the next one
//! starts.
//!
//! A turn takes two steps, as in the rules: Enter plays the card under the cursor face up
//! (only cards with a legal move are offered), then the table lists what that card can do
//! (each maximal capture, each build, or a throw) and highlights the floor cards the chosen
//! move takes or uses. Every choice comes from the seat's legal actions, so the table never
//! sends a move the rules refuse.

use std::collections::BTreeSet;
use std::fmt;

use cipher_cards_core::{Card, Phase, Seat, SlotId};
use cipher_cards_net::Snapshot;
use cipher_cards_seep::{
    capture_value, Base, DealResult, LastMove, SeepAction, SeepOptions, SeepView, Step, Team,
    MINIMUM_POINTS, PLAYS,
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

/// The Seep game id.
pub const GAME_ID: &str = "seep";

/// Move choices shown at once; the list scrolls with the selection.
const SHOWN_CHOICES: usize = 6;

/// The Seep table's state: the seat's last view, its legal moves and the selections.
#[derive(Clone, Default)]
pub struct SeepTable {
    view: Option<SeepView>,
    legal: Vec<SeepAction>,
    seat: Option<Seat>,
    /// The room takes moves: it is playing and not waiting on the dealer.
    ready: bool,
    /// The room game is over.
    ended: bool,
    /// The room's host options, for the target and the baazis to win.
    options: Option<SeepOptions>,
    /// The hand's slots in display order (the registry's: by value, ace low).
    order: Vec<SlotId>,
    cursor: usize,
    /// The highlighted bid, or the highlighted move of the played card.
    choice: usize,
    /// The deal score put away with Esc (until another deal is scored).
    dismissed: Option<DealResult>,
}

// The view holds the seat's cards, which never go to logs.
impl fmt::Debug for SeepTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SeepTable")
            .field("seat", &self.seat)
            .field("ready", &self.ready)
            .field("cards", &self.order.len())
            .field("choice", &self.choice)
            .finish_non_exhaustive()
    }
}

/// The table before an update, to tell what changed.
struct Before {
    view: Option<SeepView>,
    turn_starts: bool,
    ended: bool,
}

/// Floor cards the selected move takes or uses.
#[derive(Default)]
struct Highlight {
    loose: BTreeSet<SlotId>,
    houses: BTreeSet<u8>,
}

impl SeepTable {
    /// Takes the room as the node now reports it; a snapshot without a view (a watcher)
    /// keeps the last one. Returns the sound for what changed, if any.
    pub fn update(&mut self, snapshot: &Snapshot) -> Option<Cue> {
        let before = Before {
            view: self.view.clone(),
            turn_starts: self.turn_starts(),
            ended: self.ended,
        };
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
            .and_then(|bytes| postcard::from_bytes::<SeepView>(bytes).ok())
        {
            self.set_view(view);
        }
        self.choice = self.choice.min(self.choices().len().saturating_sub(1));
        self.cue_since(before)
    }

    fn set_view(&mut self, view: SeepView) {
        let moved = self
            .view
            .as_ref()
            .is_none_or(|old| old.step != view.step || old.plays != view.plays);
        if moved {
            self.choice = 0;
        }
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

    /// The most notable change since `before`: the end of the game, a sweep, your turn,
    /// the deal, then a play.
    fn cue_since(&self, before: Before) -> Option<Cue> {
        let view = self.view.as_ref()?;
        if self.ended && !before.ended {
            if let (Some(result), Some(team)) = (&view.result, view.team) {
                return Some(if winner(result) == Some(team) {
                    Cue::Win
                } else {
                    Cue::Lose
                });
            }
        }
        let new_play = view.last_move.is_some()
            && before.view.as_ref().map(|b| &b.last_move) != Some(&view.last_move);
        let had_cards = before.view.as_ref().is_some_and(|v| !v.hand.is_empty());
        if new_play && view.last_move.as_ref().is_some_and(|m| m.sweep.is_some()) {
            Some(Cue::Sweep)
        } else if self.turn_starts() && !before.turn_starts {
            Some(Cue::Turn)
        } else if !had_cards && !view.hand.is_empty() {
            Some(Cue::Deal)
        } else if new_play {
            Some(Cue::Play)
        } else {
            None
        }
    }

    /// The seat's last view.
    pub fn view(&self) -> Option<&SeepView> {
        self.view.as_ref()
    }

    /// The seat may act now (bid, play a card, or say what it does).
    pub fn my_turn(&self) -> bool {
        self.ready && self.seat.is_some() && self.view.as_ref().and_then(|v| v.turn) == self.seat
    }

    /// A turn of the seat's own begins: a bid or a card to play (not the second step).
    fn turn_starts(&self) -> bool {
        self.my_turn()
            && self
                .view
                .as_ref()
                .is_some_and(|v| matches!(v.step, Step::Bid | Step::Play))
    }

    /// Which hand cards (in display order) may be played now.
    pub fn playable(&self) -> Vec<bool> {
        self.order
            .iter()
            .map(|slot| self.legal.contains(&SeepAction::Play(*slot)))
            .collect()
    }

    /// The bids, or the played card's moves, the seat chooses from now.
    pub fn choices(&self) -> Vec<&SeepAction> {
        match self.view.as_ref().map(|v| v.step) {
            Some(Step::Bid | Step::Resolve { .. }) if self.my_turn() => self.legal.iter().collect(),
            _ => Vec::new(),
        }
    }

    /// The last deal's score, while it is shown: from the deal's start until the bid,
    /// unless put away.
    fn showing_score(&self) -> Option<&DealResult> {
        let view = self.view.as_ref()?;
        let last = view.last_deal.as_ref()?;
        let fresh = view.bid.is_none() && view.plays == 0;
        (fresh && self.dismissed.as_ref() != Some(last)).then_some(last)
    }

    /// Takes a key press.
    pub fn key(&mut self, key: &KeyEvent) -> TableInput {
        if self.view.is_none() {
            return TableInput::Ignored;
        }
        match key.code {
            KeyCode::Left => {
                self.cursor = self.cursor.saturating_sub(1);
                TableInput::Handled
            }
            KeyCode::Right => {
                self.cursor = (self.cursor + 1).min(self.order.len().saturating_sub(1));
                TableInput::Handled
            }
            KeyCode::Up => {
                self.choice = self.choice.saturating_sub(1);
                TableInput::Handled
            }
            KeyCode::Down => {
                self.choice = (self.choice + 1).min(self.choices().len().saturating_sub(1));
                TableInput::Handled
            }
            KeyCode::Esc => {
                self.dismissed = self.showing_score().cloned().or(self.dismissed.take());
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
                Some(_) => "Wait for your turn".into(),
            });
        }
        match view.step {
            Step::Play => {
                let Some(slot) = self.order.get(self.cursor).copied() else {
                    return TableInput::Ignored;
                };
                let action = SeepAction::Play(slot);
                if self.legal.contains(&action) {
                    submit(&action)
                } else {
                    TableInput::Notice(
                        "That card cannot be played now: keep a card of each house you own".into(),
                    )
                }
            }
            Step::Bid | Step::Resolve { .. } => match self.choices().get(self.choice) {
                Some(action) => submit(action),
                None => TableInput::Ignored,
            },
            _ => TableInput::Ignored,
        }
    }

    /// The table's keys, for the footer.
    pub fn keys(&self) -> &'static str {
        let step = self.view.as_ref().map(|v| v.step);
        match step {
            Some(Step::Bid) if self.my_turn() => {
                "Up/Down: bid   Enter: bid   Esc: hide the score   l: leave"
            }
            Some(Step::Play) if self.my_turn() => {
                "Left/Right: card   Enter: play it face up   l: leave"
            }
            Some(Step::Resolve { .. }) if self.my_turn() => {
                "Up/Down: what the card does   Enter: do it   l: leave"
            }
            Some(Step::Bid) => "Esc: hide the score   c: copy code   l: leave",
            Some(_) => "Left/Right: card   c: copy code   l: leave",
            None => "c: copy code   l: leave",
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

    /// A side by its players: "You & Cy", "Bea".
    fn side(&self, view: &SeepView, names: &Names, team: Team) -> String {
        let seats = view
            .teams
            .get(team.index())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut players: Vec<String> = seats.iter().map(|s| self.who_cap(names, *s)).collect();
        // "You" first reads better: "You & Cy".
        players.sort_by_key(|p| p != "You");
        players.join(" & ")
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
        if !self.draw_round(frame, area, &Seating::of(snapshot), view) {
            self.draw_lists(frame, area, snapshot, view);
        }
    }

    /// The players around the table, the floor's cards in the centre and your hand as
    /// cards; `false` (nothing drawn) when the area is too small.
    fn draw_round(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        seating: &Seating,
        view: &SeepView,
    ) -> bool {
        let names = &seating.names;
        let inner_width = area.width.saturating_sub(2);
        let held = match self.near(view) {
            Some(seat) if self.watching(view) => {
                view.hand_sizes.get(&seat).map_or(0, |n| usize::from(*n))
            }
            _ => self.order.len(),
        };
        let Some(step) = cards::step(held, inner_width) else {
            return false;
        };
        let fan_width = cards::row_width(held, step);
        let choices = self.choices().len();
        let listed = choices.min(SHOWN_CHOICES - 1) + usize::from(choices >= SHOWN_CHOICES);
        let listed = u16::try_from(listed).unwrap_or(0);
        // The choices go beside the cards when there is room, else under them.
        let beside = inner_width.saturating_sub(fan_width + 2) >= 30;
        let below = if beside { 0 } else { listed };
        let hand_height = 3 + cards::hand_height(1) + below;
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
        let (notes, dealt) = self.floor_notes(view, names);
        let needed = notes.len()
            + if dealt {
                2 + usize::from(cards::HEIGHT)
            } else {
                0
            }
            + 2;
        if usize::from(ring.center.height.saturating_sub(2)) < needed || ring.center.width < 40 {
            return false;
        }
        if let Some(line) = self.match_lines(view, names).into_iter().next() {
            frame.render_widget(line, strip);
        }
        for (seat, place) in others.iter().zip(&ring.seats) {
            self.badge(view, seating, *seat).draw(frame, *place);
        }
        self.draw_floor(frame, ring.center, view, names);
        match self.near(view) {
            Some(seat) if self.watching(view) => {
                let badge = self.badge(view, seating, seat);
                draw_watched(frame, hand, &badge, held, 1, watching_note(self.seat));
            }
            _ => self.draw_hand(frame, hand, view, seating, beside),
        }
        true
    }

    /// This node holds no hand in the game: a watcher, or a seat joining at the next hand.
    fn watching(&self, view: &SeepView) -> bool {
        self.seat.is_none_or(|me| !view.order.contains(&me))
    }

    /// The player at the bottom of the table: you, or for a watcher the lowest seat (the
    /// same player every deal, though the bidder moves).
    fn near(&self, view: &SeepView) -> Option<Seat> {
        match self.seat {
            Some(me) if view.order.contains(&me) => Some(me),
            _ => view.order.iter().min().copied(),
        }
    }

    /// The other players in play order, starting after the bottom one (clockwise from its
    /// left).
    fn others(&self, view: &SeepView) -> Vec<Seat> {
        let me = self
            .near(view)
            .and_then(|me| view.order.iter().position(|s| *s == me))
            .unwrap_or(0);
        view.order
            .iter()
            .cycle()
            .skip(me + 1)
            .take(view.order.len().saturating_sub(1))
            .copied()
            .collect()
    }

    /// Your partner, in a four-player game.
    fn partner(&self, view: &SeepView, seat: Seat) -> bool {
        self.seat != Some(seat)
            && view
                .team
                .and_then(|t| view.teams.get(t.index()))
                .is_some_and(|side| side.contains(&seat))
    }

    fn badge(&self, view: &SeepView, seating: &Seating, seat: Seat) -> Badge {
        let cards = view
            .hand_sizes
            .get(&seat)
            .map(|n| count(usize::from(*n), "card", "cards"))
            .unwrap_or_default();
        let mut tags = Vec::new();
        if self.partner(view, seat) {
            tags.push("partner");
        }
        if view.dealer == seat {
            tags.push("dealer");
        }
        if view.bidder == seat {
            tags.push("bidder");
        }
        if seating.host == Some(seat) {
            tags.push("host");
        }
        if seating.away.contains(seat) {
            tags.push("away");
        }
        Badge {
            name: self.who_cap(&seating.names, seat),
            turn: view.turn == Some(seat),
            lines: vec![Line::from(cards), Line::from(tags.join(", ")).dim()],
        }
    }

    fn draw_floor(&self, frame: &mut Frame<'_>, area: Rect, view: &SeepView, names: &Names) {
        let felt = Style::new().green();
        if let Some(result) = self.showing_score() {
            let mut lines = self.deal_lines(view, names, result);
            lines.push(Line::from(""));
            lines.push(Line::from("Esc hides this; the floor comes after the bid.").dim());
            let block = Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(felt)
                .title(" Last deal ");
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .block(block),
                area,
            );
            return;
        }
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(felt)
            .title(format!(" Floor · play {} of {PLAYS} ", view.plays));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let (notes, dealt) = self.floor_notes(view, names);
        let note_rows = u16::try_from(notes.len()).unwrap_or(0);
        let band_rows = if dealt { 1 + cards::HEIGHT } else { 0 };
        let [top, band, rest] = Layout::vertical([
            Constraint::Length(note_rows),
            Constraint::Length(band_rows),
            Constraint::Min(0),
        ])
        .areas(inner);
        frame.render_widget(Paragraph::new(notes).wrap(Wrap { trim: false }), top);
        let mut lines = Vec::new();
        if dealt {
            match self.draw_band(frame, band, view) {
                true => lines.extend(self.owner_line(view, names)),
                // Too many cards for one band: the floor as text.
                false => {
                    let floor: Vec<Line<'static>> = self
                        .floor_lines(view, names)
                        .into_iter()
                        .skip(note_rows.into())
                        .collect();
                    frame.render_widget(Paragraph::new(floor), band);
                }
            }
        }
        lines.extend(self.last_lines(view, names));
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), rest);
    }

    /// The loose cards, then each house, side by side as cards under their labels; `false`
    /// (nothing drawn) when they do not fit.
    fn draw_band(&self, frame: &mut Frame<'_>, area: Rect, view: &SeepView) -> bool {
        let lit = self.highlight(view);
        let mut groups: Vec<(String, Style, Vec<Face>)> = Vec::new();
        if let Step::Resolve { card, .. } = view.step {
            let played = Face {
                cursor: true,
                ..Face::up(card)
            };
            groups.push(("Played".into(), Style::new().bold(), vec![played]));
        }
        let loose: Vec<Face> = view
            .floor
            .loose
            .iter()
            .map(|(slot, card)| Face {
                lit: lit.loose.contains(slot),
                ..Face::up(*card)
            })
            .collect();
        let label = if loose.is_empty() {
            "Loose: none"
        } else {
            "Loose"
        };
        groups.push((label.into(), Style::new(), loose));
        for house in view.floor.houses.values() {
            let on = lit.houses.contains(&house.value);
            let label = match house.cemented {
                true => format!("{} pukka", house.value),
                false => format!("{}-house", house.value),
            };
            let style = match on {
                true => Style::new().yellow().bold(),
                false => Style::new().bold(),
            };
            let faces = house
                .cards
                .values()
                .map(|card| Face {
                    lit: on,
                    ..Face::up(*card)
                })
                .collect();
            groups.push((label, style, faces));
        }
        let width_at = |step: u16| -> Vec<u16> {
            groups
                .iter()
                .map(|(label, _, faces)| {
                    let label = u16::try_from(label.chars().count()).unwrap_or(u16::MAX);
                    cards::row_width(faces.len(), step).max(label)
                })
                .collect()
        };
        let gaps = u16::try_from(groups.len().saturating_sub(1) * 3).unwrap_or(u16::MAX);
        let Some(step) = (cards::MIN_STEP..=cards::WIDTH + 1)
            .rev()
            .find(|s| width_at(*s).iter().sum::<u16>().saturating_add(gaps) <= area.width)
        else {
            return false;
        };
        let mut x = area.x;
        for ((label, style, faces), width) in groups.iter().zip(width_at(step)) {
            frame.render_widget(
                Line::from(label.clone()).style(*style),
                Rect::new(x, area.y, width, 1),
            );
            let row = Rect::new(x, area.y + 1, width, cards::HEIGHT);
            cards::draw_row(frame.buffer_mut(), row, faces);
            x += width + 3;
        }
        true
    }

    /// Who owns each house: "Houses: 9 Achal and Bea · 11 Bea".
    fn owner_line(&self, view: &SeepView, names: &Names) -> Option<Line<'static>> {
        if view.floor.houses.is_empty() {
            return None;
        }
        let owned: Vec<String> = view
            .floor
            .houses
            .values()
            .map(|house| {
                let owners: Vec<String> = house.owners.iter().map(|s| self.who(names, s)).collect();
                format!("{} {}", house.value, owners.join(" and "))
            })
            .collect();
        Some(Line::from(format!("Owners: {}", owned.join(" · "))).dim())
    }

    fn draw_hand(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        view: &SeepView,
        seating: &Seating,
        beside: bool,
    ) {
        let mut title = format!(" Your hand: {} ", count(view.hand.len(), "card", "cards"));
        for (tag, on) in [
            ("dealer", self.seat == Some(view.dealer)),
            ("bidder", self.seat == Some(view.bidder)),
            ("host", self.seat.is_some() && seating.host == self.seat),
        ] {
            if on {
                title.push_str(&format!("· {tag} "));
            }
        }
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
        let picking = mine && view.step == Step::Play;
        let playable = self.playable();
        let faces: Vec<Face> = self
            .order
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
            .collect();
        let fan_height = cards::hand_height(1);
        let (fan, list) = if beside {
            let width = cards::step(faces.len(), body.width.saturating_sub(32))
                .map_or(0, |s| cards::row_width(faces.len(), s));
            let [fan, _, list] = Layout::horizontal([
                Constraint::Length(width),
                Constraint::Length(2),
                Constraint::Min(0),
            ])
            .areas(body);
            (fan, list)
        } else {
            let [fan, list] =
                Layout::vertical([Constraint::Length(fan_height), Constraint::Min(0)]).areas(body);
            (fan, list)
        };
        cards::draw_hand(frame.buffer_mut(), fan, &faces, 1);
        let limit = usize::from(list.height).min(SHOWN_CHOICES);
        frame.render_widget(Paragraph::new(self.choice_lines(view, limit)), list);
    }

    /// The bids, or the played card's moves, up to `limit` rows (the last says how many
    /// there are when they do not all fit); the list scrolls with the selection.
    fn choice_lines(&self, view: &SeepView, limit: usize) -> Vec<Line<'static>> {
        let choices = self.choices();
        let card = match view.step {
            Step::Resolve { card, .. } => Some(card),
            _ => None,
        };
        let shown = if choices.len() > limit {
            limit.saturating_sub(1)
        } else {
            limit
        };
        let start = (self.choice + 1).saturating_sub(shown);
        let mut lines: Vec<Line<'static>> = choices
            .iter()
            .enumerate()
            .skip(start)
            .take(shown)
            .map(|(i, action)| {
                let text = describe(view, card, action);
                if i == self.choice {
                    Line::from(format!("> {text}")).bold()
                } else {
                    Line::from(format!("  {text}"))
                }
            })
            .collect();
        if choices.len() > shown && limit > 0 {
            lines.push(Line::from(format!("  ({} choices)", choices.len())).dim());
        }
        lines
    }

    /// The table as lists: match, players, floor, last move and hand, for small terminals.
    fn draw_lists(&self, frame: &mut Frame<'_>, area: Rect, snapshot: &Snapshot, view: &SeepView) {
        let names = names_of(snapshot);
        let shown = self.choices().len().min(SHOWN_CHOICES);
        let hand_height = u16::try_from(4 + shown).unwrap_or(10);
        let [top, middle, last, hand] = Layout::vertical([
            Constraint::Length(4),
            Constraint::Min(7),
            Constraint::Length(5),
            Constraint::Length(hand_height),
        ])
        .areas(area);
        let [players, floor] =
            Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)])
                .areas(middle);
        frame.render_widget(
            Paragraph::new(self.match_lines(view, &names))
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Match ")),
            top,
        );
        frame.render_widget(
            Paragraph::new(self.player_lines(view, snapshot))
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Players ")),
            players,
        );
        let (title, lines) = match self.showing_score() {
            Some(result) => {
                let mut lines = self.deal_lines(view, &names, result);
                lines.push(Line::from(""));
                lines.push(Line::from("Esc hides this; the floor comes after the bid.").dim());
                (" Last deal ", lines)
            }
            None => (" Floor ", self.floor_lines(view, &names)),
        };
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(title)),
            floor,
        );
        frame.render_widget(
            Paragraph::new(self.last_lines(view, &names))
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Last move ")),
            last,
        );
        let (title, lines) = if self.watching(view) {
            (
                " Watching ".to_owned(),
                vec![Line::from(watching_note(self.seat)).dim()],
            )
        } else {
            (
                format!(" Your hand: {} ", count(view.hand.len(), "card", "cards")),
                self.hand_lines(view, &names),
            )
        };
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(title)),
            hand,
        );
    }

    fn match_lines(&self, view: &SeepView, names: &Names) -> Vec<Line<'static>> {
        let target = self
            .options
            .map(|o| format!(" (a baazi at {})", o.target_lead))
            .unwrap_or_default();
        let to_win = self
            .options
            .map(|o| format!(" (first to {})", o.baazis))
            .unwrap_or_default();
        let score = &view.score;
        vec![
            Line::from(format!(
                "Lead: {}{target}   Baazis: {}{to_win}",
                self.lead_text(view, names, score.lead),
                self.baazis_text(view, names, score.baazis),
            )),
            Line::from(format!(
                "Dealer: {}   Bidder: {}   Play {} of {PLAYS}",
                self.who_cap(names, view.dealer),
                self.who_cap(names, view.bidder),
                view.plays,
            ))
            .dim(),
        ]
    }

    fn lead_text(&self, view: &SeepView, names: &Names, lead: i32) -> String {
        match lead {
            0 => "level".into(),
            l if l > 0 => format!("{} by {l}", self.side(view, names, Team::A)),
            l => format!(
                "{} by {}",
                self.side(view, names, Team::B),
                l.unsigned_abs()
            ),
        }
    }

    fn baazis_text(&self, view: &SeepView, names: &Names, baazis: [u16; 2]) -> String {
        format!(
            "{} {}, {} {}",
            self.side(view, names, Team::A),
            baazis[0],
            self.side(view, names, Team::B),
            baazis[1]
        )
    }

    fn player_lines(&self, view: &SeepView, snapshot: &Snapshot) -> Vec<Line<'static>> {
        let partner = |seat: Seat| {
            self.seat != Some(seat)
                && view
                    .team
                    .and_then(|t| view.teams.get(t.index()))
                    .is_some_and(|side| side.contains(&seat))
        };
        let width = view
            .order
            .iter()
            .filter_map(|s| snapshot.names.get(s))
            .map(|n| n.to_string().chars().count())
            .max()
            .unwrap_or(0);
        let mut lines = Vec::new();
        for seat in &view.order {
            let mut tags = Vec::new();
            if view.dealer == *seat {
                tags.push("dealer");
            }
            if view.bidder == *seat {
                tags.push("bidder");
            }
            if snapshot.room_host == Some(*seat) {
                tags.push("host");
            }
            if self.seat == Some(*seat) {
                tags.push("you");
            }
            if partner(*seat) {
                tags.push("partner");
            }
            if snapshot.disconnected.contains(*seat) {
                tags.push("away");
            }
            let name = snapshot
                .names
                .get(seat)
                .map(|n| n.to_string())
                .unwrap_or_default();
            let cards = view
                .hand_sizes
                .get(seat)
                .map(|n| count(usize::from(*n), "card", "cards"))
                .unwrap_or_default();
            let turn = view.turn == Some(*seat);
            let line = Line::from(format!(
                "{} {name:<width$} {cards:>8}  {}",
                if turn { ">" } else { " " },
                tags.join(", ")
            ));
            lines.push(if turn { line.bold() } else { line });
        }
        lines
    }

    fn highlight(&self, view: &SeepView) -> Highlight {
        let mut h = Highlight::default();
        let Step::Resolve { card, .. } = view.step else {
            return h;
        };
        match self.choices().get(self.choice) {
            Some(SeepAction::Capture { loose }) => {
                h.loose.clone_from(loose);
                let value = capture_value(card);
                if view.floor.houses.contains_key(&value) {
                    h.houses.insert(value);
                }
            }
            Some(SeepAction::Build { value, base, extra }) => {
                h.loose.extend(extra.iter().copied());
                match base {
                    Base::Loose(slots) => h.loose.extend(slots.iter().copied()),
                    Base::Break(house) => {
                        h.houses.insert(*house);
                    }
                }
                if view.floor.houses.contains_key(value) {
                    h.houses.insert(*value);
                }
            }
            _ => {}
        }
        h
    }

    fn floor_lines(&self, view: &SeepView, names: &Names) -> Vec<Line<'static>> {
        let (mut lines, dealt) = self.floor_notes(view, names);
        if !dealt {
            return lines;
        }
        let lit = self.highlight(view);
        let mut loose = vec![Span::raw("Loose: ")];
        if view.floor.loose.is_empty() {
            loose.push(Span::raw("none").dim());
        }
        for (slot, card) in &view.floor.loose {
            loose.push(card_span(*card, mark(lit.loose.contains(slot))));
            loose.push(Span::raw(" "));
        }
        lines.push(Line::from(loose));
        for house in view.floor.houses.values() {
            let owners: Vec<String> = house.owners.iter().map(|s| self.who(names, s)).collect();
            let style = mark(lit.houses.contains(&house.value));
            let mut spans = vec![Span::styled(
                format!(
                    "{}-house{}",
                    house.value,
                    if house.cemented { " (pukka)" } else { "" }
                ),
                style.bold(),
            )];
            spans.push(Span::raw(format!(", owned by {}: ", owners.join(" and "))));
            for card in house.cards.values() {
                spans.push(card_span(*card, style));
                spans.push(Span::raw(" "));
            }
            lines.push(Line::from(spans));
        }
        lines
    }

    /// The floor's notes (a redeal, the bidder's shown cards, the bid), and whether the
    /// floor is dealt (not while the bid is awaited).
    fn floor_notes(&self, view: &SeepView, names: &Names) -> (Vec<Line<'static>>, bool) {
        let mut lines = Vec::new();
        let bidder = self.who_cap(names, view.bidder);
        if view.step == Step::Redeal {
            lines.push(
                Line::from(format!(
                    "{bidder} threw in with no card above 8; the cards are shuffled again."
                ))
                .yellow(),
            );
        }
        if !view.shown.is_empty() {
            let mut shown = vec![Span::raw(format!("{bidder} showed: "))];
            for card in view.shown.values() {
                shown.push(card_span(*card, Style::new()));
                shown.push(Span::raw(" "));
            }
            lines.push(Line::from(shown));
            if view.step == Step::Bid {
                lines.push(Line::from(format!(
                    "{bidder} holds a card above 8, so must bid."
                )));
            }
        }
        match view.bid {
            None if view.step == Step::Bid => {
                lines.push(Line::from(format!(
                    "Waiting for the bid: {} bids 9 to 13; the floor is dealt after it.",
                    self.who(names, view.bidder)
                )));
                return (lines, false);
            }
            Some(bid) if view.plays == 0 => {
                lines.push(
                    Line::from(format!(
                        "Bid: {bid}. The first play must use it (build, capture or throw a \
                         {bid})."
                    ))
                    .bold(),
                );
            }
            _ => {}
        }
        (lines, true)
    }

    fn last_lines(&self, view: &SeepView, names: &Names) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        if let (Step::Resolve { card, .. }, Some(turn)) = (view.step, view.turn) {
            let mut spans = vec![Span::raw(format!("{} played ", self.who_cap(names, turn)))];
            spans.push(card_span(card, Style::new().bold()));
            spans.push(Span::raw(if self.seat == Some(turn) {
                " face up: choose what it does."
            } else {
                " face up and is choosing what it does."
            }));
            lines.push(Line::from(spans));
        } else if let Some(last) = &view.last_move {
            lines.push(self.move_line(names, last));
        } else if let Some(bid) = view.bid {
            lines.push(Line::from(format!(
                "{} bid {bid}.",
                self.who_cap(names, view.bidder)
            )));
        } else {
            lines.push(Line::from("No play yet this deal.").dim());
        }
        let mut piles = Vec::new();
        for team in [Team::A, Team::B] {
            let i = team.index();
            let cards = view.captured.get(i).copied().unwrap_or(0);
            let sweeps = view.sweeps.get(i).map(Vec::as_slice).unwrap_or(&[]);
            let bonus: u16 = sweeps.iter().map(|s| s.points).sum();
            let swept = match sweeps.len() {
                0 => String::new(),
                n => format!(", {} (+{bonus})", count(n, "sweep", "sweeps")),
            };
            piles.push(format!(
                "{} {}{swept}",
                self.side(view, names, team),
                count(usize::from(cards), "card", "cards")
            ));
        }
        lines.push(Line::from(format!("Piles: {}", piles.join("   "))));
        if let Some(seat) = view.last_capture {
            lines.push(
                Line::from(format!(
                    "Last to capture: {} (takes what is left at the end)",
                    self.who(names, seat)
                ))
                .dim(),
            );
        }
        lines
    }

    fn move_line(&self, names: &Names, last: &LastMove) -> Line<'static> {
        let who = self.who_cap(names, last.seat);
        let mut spans = vec![Span::raw(format!("{who} "))];
        let played = card_span(last.card, Style::new().bold());
        match &last.action {
            SeepAction::Capture { .. } => {
                spans.push(Span::raw("took "));
                for card in last.captured.values() {
                    if *card != last.card {
                        spans.push(card_span(*card, Style::new()));
                        spans.push(Span::raw(" "));
                    }
                }
                spans.push(Span::raw("with "));
                spans.push(played);
            }
            SeepAction::Build { value, base, .. } => {
                let text = match base {
                    Base::Break(house) => {
                        format!("broke the {house}-house into {}", a_house(*value))
                    }
                    _ => format!("built {}", a_house(*value)),
                };
                spans.push(Span::raw(format!("{text} with ")));
                spans.push(played);
            }
            _ => {
                spans.push(Span::raw("threw "));
                spans.push(played);
                spans.push(Span::raw(" on the floor"));
            }
        }
        match last.sweep {
            Some(0) => spans.push(Span::raw(": a sweep on the last play, no bonus")),
            Some(points) => spans.push(Span::raw(format!(": a sweep! +{points}")).bold().green()),
            None => spans.push(Span::raw(".")),
        }
        Line::from(spans)
    }

    fn turn_line(&self, view: &SeepView, names: &Names) -> Line<'static> {
        let Some(turn) = view.turn else {
            return match view.step {
                Step::Redeal => Line::from("Redealing...").yellow(),
                Step::Over => Line::from("The deal is over.").bold(),
                _ => Line::from("Dealing...").dim(),
            };
        };
        if !self.ready {
            return Line::from("Waiting for the room...").dim();
        }
        if !self.my_turn() {
            let who = self.who(names, turn);
            return Line::from(match view.step {
                Step::Bid => format!("Waiting for {who} to bid"),
                Step::Resolve { .. } => format!("Waiting for {who} to say what the card does"),
                _ => format!("Waiting for {who} to play"),
            });
        }
        let text = match view.step {
            Step::Bid if self.legal == [SeepAction::ThrowIn] => {
                "No card above 8: Enter throws in, and the cards are dealt again".to_owned()
            }
            Step::Bid => "Your bid: choose a value you hold (Up/Down), then Enter".to_owned(),
            Step::Play => match view.bid {
                Some(bid) if view.plays == 0 => {
                    format!("Your first play must use your bid of {bid}: pick a card, Enter")
                }
                _ => "Your turn: pick a card, Enter plays it face up".to_owned(),
            },
            Step::Resolve { .. } => "Choose what your card does (Up/Down), then Enter".to_owned(),
            _ => String::new(),
        };
        Line::from(text).bold().green()
    }

    fn hand_lines(&self, view: &SeepView, names: &Names) -> Vec<Line<'static>> {
        let picking = self.my_turn() && view.step == Step::Play;
        let playable = self.playable();
        let mut cards = Vec::new();
        for (i, slot) in self.order.iter().enumerate() {
            let Some(card) = view.hand.get(slot) else {
                continue;
            };
            let mut style = Style::new();
            if i == self.cursor {
                style = style.add_modifier(Modifier::REVERSED);
            }
            if picking && !playable.get(i).copied().unwrap_or(false) {
                style = style.add_modifier(Modifier::DIM);
            }
            cards.push(Span::styled(" ", style));
            cards.push(card_span(*card, style));
            cards.push(Span::styled(" ", style));
            cards.push(Span::raw(" "));
        }
        let mut lines = vec![self.turn_line(view, names), Line::from(cards)];
        let choices = self.choices();
        let card = match view.step {
            Step::Resolve { card, .. } => Some(card),
            _ => None,
        };
        let start = (self.choice + 1).saturating_sub(SHOWN_CHOICES);
        for (i, action) in choices.iter().enumerate().skip(start).take(SHOWN_CHOICES) {
            let text = describe(view, card, action);
            lines.push(if i == self.choice {
                Line::from(format!("> {text}")).bold()
            } else {
                Line::from(format!("  {text}"))
            });
        }
        if choices.len() > SHOWN_CHOICES {
            lines.push(Line::from(format!("  ({} choices)", choices.len())).dim());
        }
        lines
    }

    /// A deal's score: both sides' cards, card points, sweeps and totals, the baazi, the
    /// lead after it and the next dealer.
    fn deal_lines(
        &self,
        view: &SeepView,
        names: &Names,
        result: &DealResult,
    ) -> Vec<Line<'static>> {
        let sides = [
            self.side(view, names, Team::A),
            self.side(view, names, Team::B),
        ];
        let width = sides
            .iter()
            .map(|s| s.chars().count())
            .max()
            .unwrap_or(0)
            .max(6);
        let row = |label: &str, a: String, b: String| {
            Line::from(format!("{label:<12} {a:>width$}  {b:>width$}"))
        };
        let pair = |values: [u16; 2]| (values[0].to_string(), values[1].to_string());
        let cards = [
            u16::try_from(result.captured[0].len()).unwrap_or(0),
            u16::try_from(result.captured[1].len()).unwrap_or(0),
        ];
        let mut lines = vec![row("", sides[0].clone(), sides[1].clone()).bold()];
        for (label, values) in [
            ("Cards", cards),
            ("Card points", result.card_points),
            ("Sweeps", result.sweep_points),
        ] {
            let (a, b) = pair(values);
            lines.push(row(label, a, b));
        }
        let (a, b) = pair(result.totals);
        lines.push(row("Total", a, b).bold());
        lines.push(Line::from(""));
        lines.push(match result.baazi {
            Some(team) => {
                let other = team.other();
                let under = result.totals[other.index()] < MINIMUM_POINTS;
                let why = if under {
                    format!(" ({} scored under {MINIMUM_POINTS})", sides[other.index()])
                } else {
                    String::new()
                };
                Line::from(format!("Baazi to {}{why}", sides[team.index()]))
                    .bold()
                    .green()
            }
            None => Line::from("No baazi this deal"),
        });
        lines.push(Line::from(format!(
            "Lead now: {}   Baazis: {}",
            self.lead_text(view, names, result.after.lead),
            self.baazis_text(view, names, result.after.baazis)
        )));
        lines.push(Line::from(format!(
            "Next dealer: {}",
            self.who_cap(names, result.next_dealer)
        )));
        if !result.unclaimed.is_empty() {
            lines.push(
                Line::from(format!(
                    "Unclaimed: {}",
                    count(result.unclaimed.len(), "card", "cards")
                ))
                .dim(),
            );
        }
        if !result.forfeited_houses.is_empty() {
            let values: Vec<String> = result.forfeited_houses.iter().map(u8::to_string).collect();
            lines.push(
                Line::from(format!(
                    "Forfeited houses (an owner did not keep its card): {}",
                    values.join(", ")
                ))
                .yellow(),
            );
        }
        lines
    }

    /// How the game ended, for the Results screen.
    pub fn results(&self, snapshot: &Snapshot) -> Vec<Line<'static>> {
        let Some(view) = &self.view else {
            return vec![Line::from("The game is over.")];
        };
        self.results_lines_for(view, &names_of(snapshot))
    }

    fn results_lines_for(&self, view: &SeepView, names: &Names) -> Vec<Line<'static>> {
        let Some(result) = &view.result else {
            return vec![
                Line::from("No winner: the game ended early.").bold(),
                Line::from(format!(
                    "Baazis: {}",
                    self.baazis_text(view, names, view.score.baazis)
                )),
            ];
        };
        let mut lines = vec![match winner(result) {
            Some(team) if view.team == Some(team) => Line::from("You win the game!").bold().green(),
            Some(team) => Line::from(format!("Winner: {}", self.side(view, names, team))).bold(),
            None => Line::from("No winner.").bold(),
        }];
        lines.push(Line::from(""));
        lines.push(Line::from("The last deal:"));
        lines.extend(self.deal_lines(view, names, result));
        lines
    }
}

/// The side with more baazis after `result`.
fn winner(result: &DealResult) -> Option<Team> {
    let [a, b] = result.after.baazis;
    match a.cmp(&b) {
        std::cmp::Ordering::Greater => Some(Team::A),
        std::cmp::Ordering::Less => Some(Team::B),
        std::cmp::Ordering::Equal => None,
    }
}

fn mark(lit: bool) -> Style {
    if lit {
        Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        Style::new()
    }
}

/// "a 9-house", "an 11-house".
fn a_house(value: u8) -> String {
    let article = if value == 11 { "an" } else { "a" };
    format!("{article} {value}-house")
}

fn cards_text(view: &SeepView, slots: &BTreeSet<SlotId>) -> String {
    let cards: Vec<String> = slots
        .iter()
        .filter_map(|slot| view.floor.loose.get(slot))
        .map(Card::to_string)
        .collect();
    cards.join(" ")
}

/// A bid or a move of the played `card`, for the choice list.
fn describe(view: &SeepView, card: Option<Card>, action: &SeepAction) -> String {
    match action {
        SeepAction::Bid(value) => format!("Bid {value}"),
        SeepAction::ThrowIn => "Throw in (show the cards and deal again)".into(),
        SeepAction::Play(_) => "Play".into(),
        SeepAction::Capture { loose } => {
            let house = card
                .map(capture_value)
                .filter(|v| view.floor.houses.contains_key(v));
            let mut text = match (loose.is_empty(), house) {
                (true, Some(v)) => format!("Take the {v}-house"),
                (false, Some(v)) => format!("Take {} and the {v}-house", cards_text(view, loose)),
                _ => format!("Take {}", cards_text(view, loose)),
            };
            let houses_left = view.floor.houses.len() - usize::from(house.is_some());
            if loose.len() == view.floor.loose.len() && houses_left == 0 {
                text.push_str(": a sweep!");
            }
            text
        }
        SeepAction::Build { value, base, extra } => {
            let existing = view.floor.houses.contains_key(value);
            let mut text = match base {
                Base::Break(house) => format!("Break the {house}-house into {}", a_house(*value)),
                Base::Loose(slots) if existing && slots.is_empty() => {
                    format!("Add it to the {value}-house")
                }
                Base::Loose(slots) if existing => {
                    format!(
                        "Add it with {} to the {value}-house",
                        cards_text(view, slots)
                    )
                }
                Base::Loose(slots) if slots.is_empty() => format!("Build {}", a_house(*value)),
                Base::Loose(slots) => {
                    format!("Build {} with {}", a_house(*value), cards_text(view, slots))
                }
            };
            if !extra.is_empty() {
                text.push_str(&format!(", joined by {}", cards_text(view, extra)));
            }
            // As the rules decide it: adding to a house or joining loose sets cements it.
            if existing || !extra.is_empty() {
                text.push_str(" (pukka)");
            }
            text
        }
        SeepAction::Throw => "Throw it on the floor".into(),
    }
}

fn submit(action: &SeepAction) -> TableInput {
    match action.to_bytes() {
        Ok(bytes) => TableInput::Act(bytes),
        Err(e) => TableInput::Notice(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::table::render;
    use cipher_cards_core::{Rank, SeatSet, Suit};
    use cipher_cards_seep::{Floor, House, SeepMatch, Sweep};

    const ME: Seat = Seat(0);
    const BEA: Seat = Seat(1);

    fn card(rank: Rank, suit: Suit) -> Card {
        Card::new(rank, suit)
    }

    fn names() -> Names {
        [(ME, "Achal".to_owned()), (BEA, "Bea".to_owned())]
            .into_iter()
            .collect()
    }

    fn cards(list: &[(u16, Card)]) -> BTreeMap<SlotId, Card> {
        list.iter().map(|(s, c)| (SlotId(*s), *c)).collect()
    }

    /// A two-player deal at my turn to play, with `hand` and `loose` on the floor.
    fn view(hand: &[(u16, Card)], loose: &[(u16, Card)]) -> SeepView {
        SeepView {
            order: vec![ME, BEA],
            score: SeepMatch::new(BEA),
            last_deal: None,
            teams: [vec![ME], vec![BEA]],
            team: Some(Team::A),
            dealer: BEA,
            bidder: ME,
            bid: Some(11),
            hand: cards(hand),
            hand_sizes: [(ME, 11), (BEA, 12)].into_iter().collect(),
            shown: BTreeMap::new(),
            floor: Floor {
                loose: cards(loose),
                houses: BTreeMap::new(),
            },
            captured: [0, 0],
            sweeps: [Vec::new(), Vec::new()],
            last_capture: None,
            last_move: None,
            turn: Some(ME),
            step: Step::Play,
            plays: 5,
            result: None,
        }
    }

    fn table(view: SeepView, legal: Vec<SeepAction>) -> SeepTable {
        let mut table = SeepTable {
            seat: Some(ME),
            ready: true,
            legal,
            ..SeepTable::default()
        };
        table.set_view(view);
        table
    }

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(table: &mut SeepTable, code: KeyCode) -> TableInput {
        table.key(&KeyEvent::from(code))
    }

    fn action(input: TableInput) -> SeepAction {
        match input {
            TableInput::Act(bytes) => postcard::from_bytes(&bytes).unwrap(),
            other => panic!("not an action: {other:?}"),
        }
    }

    fn slots(list: &[u16]) -> BTreeSet<SlotId> {
        list.iter().map(|s| SlotId(*s)).collect()
    }

    fn result(totals: [u16; 2], baazi: Option<Team>, baazis: [u16; 2]) -> DealResult {
        DealResult {
            captured: [BTreeMap::new(), BTreeMap::new()],
            unclaimed: BTreeMap::new(),
            forfeited_houses: Vec::new(),
            card_points: totals,
            sweep_points: [0, 0],
            totals,
            after: SeepMatch {
                lead: 0,
                baazis,
                dealer: ME,
            },
            baazi,
            next_dealer: ME,
        }
    }

    #[test]
    fn the_bidder_bids_a_value_it_holds_or_throws_in() {
        let mut v = view(
            &[
                (0, card(Rank::Nine, Suit::Clubs)),
                (1, card(Rank::Jack, Suit::Hearts)),
            ],
            &[],
        );
        v.step = Step::Bid;
        v.bid = None;
        v.plays = 0;
        let mut t = table(v.clone(), vec![SeepAction::Bid(9), SeepAction::Bid(11)]);
        let shown = text(&t.hand_lines(&v, &names()));
        assert!(
            shown.contains("Your bid: choose a value you hold"),
            "{shown}"
        );
        assert!(shown.contains("> Bid 9\n  Bid 11"), "{shown}");
        assert!(text(&t.floor_lines(&v, &names())).contains("Waiting for the bid: you bid"));
        press(&mut t, KeyCode::Down);
        assert_eq!(action(press(&mut t, KeyCode::Enter)), SeepAction::Bid(11));
        assert!(t.keys().starts_with("Up/Down: bid"));

        let mut t = table(v.clone(), vec![SeepAction::ThrowIn]);
        assert!(text(&t.hand_lines(&v, &names())).contains("No card above 8: Enter throws in"));
        assert_eq!(action(press(&mut t, KeyCode::Enter)), SeepAction::ThrowIn);

        // Someone else bids: nothing to choose, and Enter says to wait.
        v.turn = Some(BEA);
        v.bidder = BEA;
        let mut t = table(v.clone(), Vec::new());
        assert!(t.choices().is_empty());
        assert!(text(&t.hand_lines(&v, &names())).contains("Waiting for Bea to bid"));
        assert!(
            matches!(press(&mut t, KeyCode::Enter), TableInput::Notice(n) if n.contains("Wait"))
        );
    }

    #[test]
    fn only_playable_cards_are_played() {
        let hand = [
            (0, card(Rank::Jack, Suit::Spades)),
            (1, card(Rank::Two, Suit::Hearts)),
        ];
        let v = view(&hand, &[]);
        let mut t = table(v, vec![SeepAction::Play(SlotId(0))]);
        // Sorted by rank: 2♥ (slot 1), then J♠ (slot 0); only the jack is playable.
        assert_eq!(t.playable(), [false, true]);
        assert!(matches!(
            press(&mut t, KeyCode::Enter),
            TableInput::Notice(n) if n.contains("keep a card of each house")
        ));
        press(&mut t, KeyCode::Right);
        assert_eq!(
            action(press(&mut t, KeyCode::Enter)),
            SeepAction::Play(SlotId(0))
        );
    }

    #[test]
    fn overlapping_captures_are_offered_and_highlighted() {
        // 2, 3, 5 and 6 loose: a jack takes 2+3+6 or 5+6 (pagat's example).
        let loose = [
            (10, card(Rank::Two, Suit::Clubs)),
            (11, card(Rank::Three, Suit::Clubs)),
            (12, card(Rank::Five, Suit::Clubs)),
            (13, card(Rank::Six, Suit::Clubs)),
        ];
        let jack = card(Rank::Jack, Suit::Spades);
        let mut v = view(&[(0, card(Rank::Four, Suit::Hearts))], &loose);
        v.step = Step::Resolve {
            slot: SlotId(1),
            card: jack,
        };
        let legal = vec![
            SeepAction::Capture {
                loose: slots(&[10, 11, 13]),
            },
            SeepAction::Capture {
                loose: slots(&[12, 13]),
            },
        ];
        let mut t = table(v.clone(), legal);
        let shown = text(&t.hand_lines(&v, &names()));
        assert!(shown.contains("> Take 2♣ 3♣ 6♣\n  Take 5♣ 6♣"), "{shown}");
        assert_eq!(t.highlight(&v).loose, slots(&[10, 11, 13]));
        press(&mut t, KeyCode::Down);
        assert_eq!(t.highlight(&v).loose, slots(&[12, 13]));
        assert!(text(&t.last_lines(&v, &names())).contains("You played J♠ face up"));
        assert_eq!(
            action(press(&mut t, KeyCode::Enter)),
            SeepAction::Capture {
                loose: slots(&[12, 13])
            }
        );
    }

    #[test]
    fn houses_show_their_value_owners_cards_and_pukka() {
        let mut v = view(
            &[(0, card(Rank::Jack, Suit::Hearts))],
            &[(20, card(Rank::Nine, Suit::Clubs))],
        );
        v.floor.houses.insert(
            11,
            House {
                value: 11,
                cards: cards(&[
                    (21, card(Rank::Six, Suit::Clubs)),
                    (22, card(Rank::Five, Suit::Diamonds)),
                ]),
                cemented: false,
                owners: [BEA].into_iter().collect::<SeatSet>(),
            },
        );
        v.floor.houses.insert(
            9,
            House {
                value: 9,
                cards: cards(&[
                    (23, card(Rank::Nine, Suit::Hearts)),
                    (24, card(Rank::Nine, Suit::Spades)),
                ]),
                cemented: true,
                owners: [ME, BEA].into_iter().collect::<SeatSet>(),
            },
        );
        let floor = text(&SeepTable::default().floor_lines(&v, &names()));
        for line in [
            "Loose: 9♣",
            "9-house (pukka), owned by Achal and Bea: 9♥ 9♠",
            "11-house, owned by Bea: 6♣ 5♦",
        ] {
            assert!(floor.contains(line), "{line:?} missing:\n{floor}");
        }
        let jack = Some(card(Rank::Jack, Suit::Hearts));
        let two = Some(card(Rank::Two, Suit::Hearts));
        let add = SeepAction::Build {
            value: 11,
            base: Base::Loose(BTreeSet::new()),
            extra: BTreeSet::new(),
        };
        assert_eq!(describe(&v, jack, &add), "Add it to the 11-house (pukka)");
        let break_up = SeepAction::Build {
            value: 13,
            base: Base::Break(11),
            extra: BTreeSet::new(),
        };
        assert_eq!(
            describe(&v, two, &break_up),
            "Break the 11-house into a 13-house"
        );
        let new = SeepAction::Build {
            value: 12,
            base: Base::Loose(slots(&[20])),
            extra: BTreeSet::new(),
        };
        assert_eq!(
            describe(&v, Some(card(Rank::Three, Suit::Hearts)), &new),
            "Build a 12-house with 9♣"
        );
        let take = SeepAction::Capture {
            loose: BTreeSet::new(),
        };
        assert_eq!(describe(&v, jack, &take), "Take the 11-house");
        assert_eq!(
            describe(&v, jack, &SeepAction::Throw),
            "Throw it on the floor"
        );
    }

    /// Four players, my turn to say what my J♠ does: a 2, 3, 5 and 6 loose and Bea's
    /// 9-house on the floor; Cy is my partner and Dev is away.
    fn four_at_the_table() -> (SeepTable, SeepView, Seating) {
        let (cy, dev) = (Seat(2), Seat(3));
        let loose = [
            (10, card(Rank::Two, Suit::Clubs)),
            (11, card(Rank::Three, Suit::Hearts)),
            (12, card(Rank::Five, Suit::Clubs)),
            (13, card(Rank::Six, Suit::Diamonds)),
        ];
        let hand = [
            (0, card(Rank::Four, Suit::Hearts)),
            (2, card(Rank::Nine, Suit::Spades)),
            (3, card(Rank::Ten, Suit::Diamonds)),
            (4, card(Rank::King, Suit::Clubs)),
        ];
        let mut v = view(&hand, &loose);
        v.order = vec![ME, BEA, cy, dev];
        v.teams = [vec![ME, cy], vec![BEA, dev]];
        v.hand_sizes = [(ME, 4), (BEA, 5), (cy, 5), (dev, 5)].into_iter().collect();
        v.dealer = dev;
        v.floor.houses.insert(
            9,
            House {
                value: 9,
                cards: cards(&[
                    (21, card(Rank::Four, Suit::Spades)),
                    (22, card(Rank::Five, Suit::Diamonds)),
                ]),
                cemented: false,
                owners: [BEA].into_iter().collect::<SeatSet>(),
            },
        );
        v.step = Step::Resolve {
            slot: SlotId(1),
            card: card(Rank::Jack, Suit::Spades),
        };
        let legal = vec![
            SeepAction::Capture {
                loose: slots(&[10, 11, 13]),
            },
            SeepAction::Capture {
                loose: slots(&[12, 13]),
            },
            SeepAction::Throw,
        ];
        let seating = Seating {
            names: [
                (ME, "Achal".to_owned()),
                (BEA, "Bea".to_owned()),
                (cy, "Cy".to_owned()),
                (dev, "Dev".to_owned()),
            ]
            .into_iter()
            .collect(),
            host: Some(ME),
            away: [dev].into_iter().collect(),
        };
        (table(v.clone(), legal), v, seating)
    }

    #[test]
    fn the_floor_is_cards_in_the_middle_of_the_players() {
        let (t, v, seating) = four_at_the_table();
        let drawn = render(110, 26, |f| {
            assert!(t.draw_round(f, f.area(), &seating, &v));
        });
        for text in [
            "Lead: level",
            // Your partner Cy sits opposite you; Bea on your left, Dev on your right.
            "╭ Bea ",
            "╭ Cy ",
            "partner",
            "╭ Dev ",
            "dealer, away",
            " Floor · play 5 of 48 ",
            "Played",
            "┃J♠ ┃",
            // The highlighted capture takes the 2, 3 and 6.
            "║2♣ ║",
            "│5♣ │",
            "Loose",
            "9-house",
            "Owners: 9 Bea",
            "You played J♠ face up",
            "▶ Your hand: 4 cards · bidder · host ",
            "Choose what your card does",
            "> Take 2♣ 3♥ 6♦",
            "  Take 5♣ 6♦",
            "  Throw it on the floor",
            "│10♦",
        ] {
            assert!(drawn.contains(text), "{text:?} missing:\n{drawn}");
        }
        let lines: Vec<&str> = drawn.lines().collect();
        let row = |text: &str| lines.iter().position(|l| l.contains(text)).unwrap();
        assert!(row("╭ Cy ") < row("╭ Bea ") && row("╭ Bea ") < row("Your hand"));
        let left = |text: &str| lines[row(text)].find(text).unwrap();
        assert!(left("╭ Bea ") < left("╭ Cy ") && left("╭ Cy ") < left("╭ Dev "));
    }

    #[test]
    fn a_watcher_sees_every_player_and_the_floor_but_no_hand() {
        let (_, mut v, seating) = four_at_the_table();
        v.hand.clear();
        v.team = None;
        v.step = Step::Play;
        v.turn = Some(BEA);
        v.bidder = BEA;
        let mut t = SeepTable {
            ready: true,
            ..SeepTable::default()
        };
        t.set_view(v.clone());
        let drawn = render(110, 26, |f| {
            assert!(t.draw_round(f, f.area(), &seating, &v));
        });
        for text in [
            // Achal (the lowest seat) sits at the bottom, whoever bids.
            "╭▶ Bea ",
            "bidder",
            "╭ Cy ",
            "╭ Dev ",
            "dealer, away",
            " Floor · play 5 of 48 ",
            "│2♣ │",
            "9-house",
            " Achal · 4 cards · host ",
            "You are watching: every hand stays hidden",
            "│░░░│",
        ] {
            assert!(drawn.contains(text), "{text:?} missing:\n{drawn}");
        }
        for hidden in ["4♥", "9♠", "10♦", "K♣", "Your hand", "partner"] {
            assert!(!drawn.contains(hidden), "{hidden:?} drawn:\n{drawn}");
        }
    }

    #[test]
    fn a_watcher_hears_no_win_or_loss() {
        let mut v = view(&[], &[]);
        v.team = None;
        let t = SeepTable {
            ready: true,
            ..SeepTable::default()
        };
        let before = Before {
            view: Some(v.clone()),
            turn_starts: t.turn_starts(),
            ended: false,
        };
        let mut t = t.clone();
        v.step = Step::Over;
        v.turn = None;
        v.result = Some(result([60, 40], Some(Team::A), [1, 0]));
        t.ended = true;
        t.set_view(v);
        assert_eq!(t.cue_since(before), None);
    }

    #[test]
    fn a_small_terminal_gets_the_lists() {
        let (t, v, seating) = four_at_the_table();
        render(80, 18, |f| {
            assert!(!t.draw_round(f, f.area(), &seating, &v));
        });
    }

    #[test]
    fn a_sweep_is_marked_and_heard() {
        let before = view(&[(0, card(Rank::Two, Suit::Hearts))], &[]);
        let mut t = table(before.clone(), Vec::new());
        let mut after = before.clone();
        after.turn = Some(BEA);
        after.plays = 6;
        after.captured = [2, 0];
        after.sweeps = [
            vec![Sweep {
                seat: ME,
                play: 5,
                points: 50,
            }],
            Vec::new(),
        ];
        after.last_move = Some(LastMove {
            seat: ME,
            card: card(Rank::Seven, Suit::Spades),
            action: SeepAction::Capture {
                loose: slots(&[30]),
            },
            captured: cards(&[
                (1, card(Rank::Seven, Suit::Spades)),
                (30, card(Rank::Seven, Suit::Clubs)),
            ]),
            sweep: Some(50),
        });
        let was = Before {
            view: t.view.clone(),
            turn_starts: t.turn_starts(),
            ended: false,
        };
        t.set_view(after.clone());
        assert_eq!(t.cue_since(was), Some(Cue::Sweep));
        let last = text(&t.last_lines(&after, &names()));
        for line in [
            "You took 7♣ with 7♠: a sweep! +50",
            "Piles: You 2 cards, 1 sweep (+50)   Bea 0 cards",
        ] {
            assert!(last.contains(line), "{line:?} missing:\n{last}");
        }
    }

    #[test]
    fn each_change_has_its_sound() {
        let mut t = SeepTable {
            seat: Some(ME),
            ready: true,
            ..SeepTable::default()
        };
        let step = |t: &mut SeepTable, v: &SeepView| {
            let before = Before {
                view: t.view.clone(),
                turn_starts: t.turn_starts(),
                ended: t.ended,
            };
            t.set_view(v.clone());
            t.cue_since(before)
        };
        let mut v = view(&[(0, card(Rank::Two, Suit::Hearts))], &[]);
        v.turn = Some(BEA);
        assert_eq!(step(&mut t, &v), Some(Cue::Deal));
        assert_eq!(step(&mut t, &v), None);
        v.turn = Some(ME);
        assert_eq!(step(&mut t, &v), Some(Cue::Turn));
        v.last_move = Some(LastMove {
            seat: ME,
            card: card(Rank::Two, Suit::Hearts),
            action: SeepAction::Throw,
            captured: BTreeMap::new(),
            sweep: None,
        });
        v.turn = Some(BEA);
        v.plays += 1;
        assert_eq!(step(&mut t, &v), Some(Cue::Play));
        v.step = Step::Over;
        v.turn = None;
        v.result = Some(result([60, 40], Some(Team::A), [1, 0]));
        let mut lost = v.clone();
        lost.result = Some(result([40, 60], Some(Team::B), [0, 1]));
        let end = |t: &SeepTable, v: &SeepView| {
            let mut t = t.clone();
            let before = Before {
                view: t.view.clone(),
                turn_starts: t.turn_starts(),
                ended: false,
            };
            t.ended = true;
            t.set_view(v.clone());
            t.cue_since(before)
        };
        assert_eq!(end(&t, &v), Some(Cue::Win));
        assert_eq!(end(&t, &lost), Some(Cue::Lose));
    }

    #[test]
    fn the_last_deal_shows_until_the_bid_or_esc() {
        let mut v = view(&[(0, card(Rank::Nine, Suit::Hearts))], &[]);
        v.step = Step::Bid;
        v.bid = None;
        v.plays = 0;
        v.score = SeepMatch {
            lead: -30,
            baazis: [0, 1],
            dealer: BEA,
        };
        let mut last = result([5, 95], Some(Team::B), [0, 1]);
        last.sweep_points = [0, 50];
        last.card_points = [5, 45];
        last.after.lead = 0;
        last.next_dealer = BEA;
        v.last_deal = Some(last.clone());
        let mut t = table(v.clone(), vec![SeepAction::Bid(9)]);
        let score = text(&t.deal_lines(&v, &names(), t.showing_score().unwrap()));
        for line in [
            "                You     Bea",
            "Card points       5      45",
            "Sweeps            0      50",
            "Total             5      95",
            "Baazi to Bea (You scored under 9)",
            "Lead now: level   Baazis: You 0, Bea 1",
            "Next dealer: Bea",
        ] {
            assert!(score.contains(line), "{line:?} missing:\n{score}");
        }
        let lead = text(&t.match_lines(&v, &names()));
        assert!(lead.contains("Lead: Bea by 30"), "{lead}");
        press(&mut t, KeyCode::Esc);
        assert!(t.showing_score().is_none());
        // A bid puts it away too.
        let mut t = table(v.clone(), Vec::new());
        v.bid = Some(9);
        t.set_view(v);
        assert!(t.showing_score().is_none());
    }

    #[test]
    fn results_name_the_winning_side() {
        let mut v = view(&[], &[]);
        v.teams = [vec![ME, Seat(2)], vec![BEA, Seat(3)]];
        v.result = Some(result([70, 30], Some(Team::A), [2, 1]));
        let mut names = names();
        names.insert(Seat(2), "Cy".into());
        names.insert(Seat(3), "Dan".into());
        let t = table(v.clone(), Vec::new());
        let won = text(&t.results_lines_for(&v, &names));
        assert!(won.starts_with("You win the game!"), "{won}");
        assert!(won.contains("You & Cy"), "{won}");
        v.team = Some(Team::B);
        let t = SeepTable {
            seat: Some(BEA),
            ..table(v.clone(), Vec::new())
        };
        let lost = text(&t.results_lines_for(&v, &names));
        assert!(lost.starts_with("Winner: Achal & Cy"), "{lost}");
    }

    #[test]
    fn the_debug_form_shows_no_cards() {
        let t = table(
            view(&[(0, card(Rank::Queen, Suit::Hearts))], &[]),
            Vec::new(),
        );
        assert!(!format!("{t:?}").contains('♥'));
    }
}
