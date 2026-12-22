//! The Bluff table: your hand, the players, the pile and the last challenge.
//!
//! The view only shows what the seat may see: its own cards (dealt or picked up, drawn
//! alike), every hand's size and the pile's counts. A challenge turns up only the challenged
//! play: its cards show face up for [`REVEAL`] and then hide, and the loser takes the rest of
//! the pile face down. The challenged cards everyone saw picked up
//! ([`BluffView::known_held`]) are never drawn as known.

use std::collections::BTreeSet;
use std::fmt;
use std::time::{Duration, Instant};

use cipher_cards_bluff::{BluffAction, BluffView, ChallengeOutcome};
use cipher_cards_core::{Phase, Rank, Seat, SlotId};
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

/// The Bluff game id.
pub const GAME_ID: &str = "bluff";

/// How long a challenge's cards stay face up.
pub const REVEAL: Duration = Duration::from_secs(4);

/// The Bluff table's state: the seat's last view, its legal moves and the hand selection.
#[derive(Clone)]
pub struct BluffTable {
    view: Option<BluffView>,
    legal: Vec<BluffAction>,
    seat: Option<Seat>,
    /// The room takes moves: it is playing and not waiting on the dealer.
    ready: bool,
    /// The hand's slots in display order (the registry's: by rank, then suit).
    order: Vec<SlotId>,
    cursor: usize,
    selected: BTreeSet<SlotId>,
    /// The rank claimed when leading.
    claim: Rank,
    /// The last challenge seen, so a new one is revealed once.
    seen: Option<ChallengeOutcome>,
    reveal_until: Option<Instant>,
}

impl Default for BluffTable {
    fn default() -> Self {
        BluffTable {
            view: None,
            legal: Vec::new(),
            seat: None,
            ready: false,
            order: Vec::new(),
            cursor: 0,
            selected: BTreeSet::new(),
            claim: Rank::Ace,
            seen: None,
            reveal_until: None,
        }
    }
}

// The view holds the seat's cards, which never go to logs.
impl fmt::Debug for BluffTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BluffTable")
            .field("seat", &self.seat)
            .field("ready", &self.ready)
            .field("cards", &self.order.len())
            .field("selected", &self.selected.len())
            .field("revealing", &self.reveal_until.is_some())
            .finish_non_exhaustive()
    }
}

impl BluffTable {
    /// Takes the room as the node now reports it; a snapshot without a view (the game
    /// over, or a watcher) keeps the last one. Returns the sound for what changed, if any.
    pub fn update(&mut self, snapshot: &Snapshot, now: Instant) -> Option<Cue> {
        let before = self.before();
        self.apply(snapshot, now);
        self.cue_since(before)
    }

    fn before(&self) -> Before {
        Before {
            view: self.view.clone(),
            my_turn: self.my_turn(),
            reveal_until: self.reveal_until,
        }
    }

    /// The most notable change since `before`: the end, a challenge, your turn, the deal,
    /// then a play.
    fn cue_since(&self, before: Before) -> Option<Cue> {
        let Before {
            view: before,
            my_turn: turn_before,
            reveal_until: revealed_before,
        } = before;
        let view = self.view.as_ref()?;
        let piled = |v: &BluffView| v.pile.iter().map(|(_, n)| usize::from(*n)).sum::<usize>();
        let had_cards = before.as_ref().is_some_and(|v| !v.hand.is_empty());
        if let (Some(winner), None) = (view.winner, before.as_ref().and_then(|v| v.winner)) {
            // A watcher neither wins nor loses.
            return self
                .seat
                .filter(|me| view.hand_sizes.contains_key(me))
                .map(|me| if me == winner { Cue::Win } else { Cue::Lose });
        }
        if self.reveal_until.is_some() && self.reveal_until != revealed_before {
            Some(Cue::Challenge)
        } else if self.my_turn() && !turn_before {
            Some(Cue::Turn)
        } else if !had_cards && !view.hand.is_empty() {
            Some(Cue::Deal)
        } else if before.is_some_and(|b| piled(view) > piled(&b)) {
            Some(Cue::Play)
        } else {
            None
        }
    }

    fn apply(&mut self, snapshot: &Snapshot, now: Instant) {
        self.seat = snapshot.seat;
        self.ready = snapshot.phase == Some(Phase::Playing) && !snapshot.awaiting_dealer;
        self.legal = snapshot
            .legal_actions
            .iter()
            .filter_map(|bytes| postcard::from_bytes(bytes).ok())
            .collect();
        if let Some(view) = snapshot
            .view
            .as_deref()
            .or(snapshot.public_view.as_deref())
            .and_then(|bytes| postcard::from_bytes::<BluffView>(bytes).ok())
        {
            self.set_view(view, now);
        }
    }

    fn set_view(&mut self, view: BluffView, now: Instant) {
        if view.last_challenge != self.seen {
            // The first view sets the baseline: a challenge from before this app saw the
            // table is not shown again.
            if self.view.is_some() && view.last_challenge.is_some() {
                self.reveal_until = Some(now + REVEAL);
            }
            self.seen = view.last_challenge.clone();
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
        self.selected.retain(|slot| view.hand.contains_key(slot));
        self.view = Some(view);
    }

    /// Hides the challenge reveal once its moment is over.
    pub fn tick(&mut self, now: Instant) {
        if self.reveal_until.is_some_and(|until| now >= until) {
            self.reveal_until = None;
        }
    }

    /// A challenge's cards are face up now.
    pub fn revealing(&self) -> bool {
        self.reveal_until.is_some()
    }

    /// The slots picked for the next play.
    pub fn selected(&self) -> &BTreeSet<SlotId> {
        &self.selected
    }

    /// The seat's last view.
    pub fn view(&self) -> Option<&BluffView> {
        self.view.as_ref()
    }

    /// The seat may move now.
    pub fn my_turn(&self) -> bool {
        self.ready && self.seat.is_some() && self.view.as_ref().and_then(|v| v.turn) == self.seat
    }

    /// Most cards in one play: as many as the deck has of each rank.
    fn max_play(view: &BluffView) -> usize {
        let held: usize = view.hand_sizes.values().map(|n| usize::from(*n)).sum();
        let piled: usize = view.pile.iter().map(|(_, n)| usize::from(*n)).sum();
        let total = held + piled + usize::from(view.discarded);
        (total / Rank::ALL.len()).max(1)
    }

    /// Takes a key press.
    pub fn key(&mut self, key: &KeyEvent) -> TableInput {
        let Some(view) = &self.view else {
            return TableInput::Ignored;
        };
        match key.code {
            KeyCode::Left => {
                self.cursor = self.cursor.saturating_sub(1);
                TableInput::Handled
            }
            KeyCode::Right => {
                self.cursor = (self.cursor + 1).min(self.order.len().saturating_sub(1));
                TableInput::Handled
            }
            KeyCode::Char(' ') => {
                let Some(slot) = self.order.get(self.cursor).copied() else {
                    return TableInput::Handled;
                };
                let max = Self::max_play(view);
                if self.selected.remove(&slot) {
                    TableInput::Handled
                } else if self.selected.len() >= max {
                    TableInput::Notice(format!("Play at most {max} cards at once"))
                } else {
                    self.selected.insert(slot);
                    TableInput::Handled
                }
            }
            KeyCode::Esc => {
                self.selected.clear();
                TableInput::Handled
            }
            KeyCode::Up => {
                self.claim = step(self.claim, 1);
                TableInput::Handled
            }
            KeyCode::Down => {
                self.claim = step(self.claim, -1);
                TableInput::Handled
            }
            KeyCode::Enter => self.play(),
            KeyCode::Char('p') => self.answer(BluffAction::Pass, "pass"),
            KeyCode::Char('b') => self.answer(BluffAction::Challenge, "call bluff"),
            _ => TableInput::Ignored,
        }
    }

    fn not_your_turn(&self) -> TableInput {
        let leading = self.view.as_ref().is_some_and(|v| v.leading);
        TableInput::Notice(match (self.seat, leading) {
            (None, _) => "You are watching without a seat".into(),
            (_, true) => "Wait for your turn: someone else leads".into(),
            (_, false) => "Wait for your turn".into(),
        })
    }

    fn answer(&mut self, action: BluffAction, what: &str) -> TableInput {
        if !self.my_turn() {
            return self.not_your_turn();
        }
        if !self.legal.contains(&action) {
            return TableInput::Notice(format!("You cannot {what} now: lead a new round"));
        }
        submit(&action)
    }

    fn play(&mut self) -> TableInput {
        let Some(view) = &self.view else {
            return TableInput::Ignored;
        };
        if !self.my_turn() {
            return self.not_your_turn();
        }
        if view.final_play {
            return TableInput::Notice(
                "The last play emptied a hand: call bluff (b) or pass (p)".into(),
            );
        }
        if self.selected.is_empty() {
            return TableInput::Notice("Pick cards with Space first".into());
        }
        let slots: Vec<SlotId> = self.selected.iter().copied().collect();
        let max = Self::max_play(view);
        if slots.len() > max {
            return TableInput::Notice(format!("Play at most {max} cards at once"));
        }
        let (leading, rank) = (view.leading, self.claim);
        let action = |slots: Vec<SlotId>| {
            if leading {
                BluffAction::Lead { rank, slots }
            } else {
                BluffAction::Play { slots }
            }
        };
        // The rules list single-card moves; a multi-card play is legal when each card is.
        if !slots
            .iter()
            .all(|slot| self.legal.contains(&action(vec![*slot])))
        {
            return TableInput::Notice("Those cards cannot be played now".into());
        }
        let input = submit(&action(slots));
        if matches!(input, TableInput::Act(_)) {
            self.selected.clear();
        }
        input
    }

    /// The table's keys, for the footer.
    pub fn keys(&self) -> &'static str {
        match &self.view {
            Some(view) if self.my_turn() && view.leading => {
                "Left/Right: card   Space: pick   Up/Down: claimed rank   Enter: lead   l: leave"
            }
            Some(_) if self.my_turn() => {
                "Left/Right: card   Space: pick   Enter: play   p: pass   b: call bluff   l: leave"
            }
            Some(_) => "Left/Right: card   Space: pick   c: copy code   l: leave",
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

    /// [`who`](Self::who) to start a sentence (names keep their own case).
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
        if !self.draw_round(frame, area, &Seating::of(snapshot), view) {
            self.draw_lists(frame, area, snapshot, view);
        }
    }

    /// The players around the table, the pile in the centre and your hand as cards; `false`
    /// (nothing drawn) when the area is too small.
    fn draw_round(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        seating: &Seating,
        view: &BluffView,
    ) -> bool {
        let names = &seating.names;
        let inner_width = area.width.saturating_sub(2);
        let held = match self.near(view) {
            Some(seat) if self.watching(view) => {
                view.hand_sizes.get(&seat).map_or(0, |n| usize::from(*n))
            }
            _ => self.order.len(),
        };
        let Some(rows) = cards::hand_rows(held.max(1), inner_width) else {
            return false;
        };
        let hand_height = 3 + cards::hand_height(rows);
        let Some(table_height) = area.height.checked_sub(hand_height) else {
            return false;
        };
        let [table, hand] = Layout::vertical([
            Constraint::Length(table_height),
            Constraint::Length(hand_height),
        ])
        .areas(area);
        let others = self.others(view);
        let Some(ring) = ring::layout(table, others.len()) else {
            return false;
        };
        // The pile and the turn need four rows, beside a stack of four cards.
        if ring.center.height < 2 + cards::HEIGHT || ring.center.width < 40 {
            return false;
        }
        for (seat, place) in others.iter().zip(&ring.seats) {
            self.badge(view, seating, *seat).draw(frame, *place);
        }
        self.draw_pile(frame, ring.center, view, names);
        match self.near(view) {
            Some(seat) if self.watching(view) => {
                let badge = self.badge(view, seating, seat);
                draw_watched(frame, hand, &badge, held, rows, watching_note(self.seat));
            }
            _ => self.draw_hand(frame, hand, view, seating, rows),
        }
        true
    }

    /// This node holds no hand in the game: a watcher, or a seat joining at the next hand.
    fn watching(&self, view: &BluffView) -> bool {
        self.seat
            .is_none_or(|me| !view.hand_sizes.contains_key(&me))
    }

    /// The player at the bottom of the table: you, or for a watcher the first seat.
    fn near(&self, view: &BluffView) -> Option<Seat> {
        match self.seat {
            Some(me) if view.hand_sizes.contains_key(&me) => Some(me),
            _ => view.hand_sizes.keys().next().copied(),
        }
    }

    /// The other players in seat order, starting after the bottom one (clockwise from
    /// its left).
    fn others(&self, view: &BluffView) -> Vec<Seat> {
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

    fn badge(&self, view: &BluffView, seating: &Seating, seat: Seat) -> Badge {
        let cards = view
            .hand_sizes
            .get(&seat)
            .map(|n| count(usize::from(*n), "card", "cards"))
            .unwrap_or_default();
        let mut tags = Vec::new();
        if view.passed.contains(seat) {
            tags.push("passed");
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

    fn draw_pile(&self, frame: &mut Frame<'_>, area: Rect, view: &BluffView, names: &Names) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" Pile ")
            .border_style(Style::new().green());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let revealed: Vec<Face> = match (&view.last_challenge, self.revealing()) {
            (Some(outcome), true) => outcome.shown.values().map(|c| Face::up(*c)).collect(),
            _ => Vec::new(),
        };
        let piled: usize = view.pile.iter().map(|(_, n)| usize::from(*n)).sum();
        let art_width = if revealed.is_empty() {
            if piled > 0 {
                cards::WIDTH + 2 + 2
            } else {
                0
            }
        } else {
            cards::row_width(revealed.len(), cards::WIDTH + 1) + 2
        };
        let [art, text] = Layout::horizontal([
            Constraint::Length(art_width.min(inner.width / 2)),
            Constraint::Min(10),
        ])
        .areas(inner);
        let art = Rect::new(art.x, art.y, art.width, art.height.min(cards::HEIGHT));
        if revealed.is_empty() {
            cards::draw_stack(frame.buffer_mut(), art, piled);
        } else {
            cards::draw_row(frame.buffer_mut(), art, &revealed);
        }
        let mut lines = vec![self.turn_line(view, names)];
        lines.push(match view.claim {
            Some(rank) => Line::from(format!(
                "Claim: {}   {} face down",
                plural(rank),
                count(piled, "card", "cards")
            ))
            .bold(),
            None => Line::from("No claim yet: a new round"),
        });
        if self.revealing() {
            lines.extend(self.challenge_lines(view, names));
        } else {
            let room = usize::from(text.height).saturating_sub(lines.len() + 1);
            let plays: Vec<Line<'static>> = view
                .pile
                .iter()
                .map(|(seat, n)| {
                    let claim = view
                        .claim
                        .map(|rank| name_n(rank, usize::from(*n)))
                        .unwrap_or_default();
                    Line::from(format!("{} played {claim}", self.who_cap(names, *seat)))
                })
                .collect();
            let skip = plays.len().saturating_sub(room);
            lines.extend(plays.into_iter().skip(skip));
            if view.discarded > 0 {
                lines.push(
                    Line::from(format!(
                        "Discarded unseen: {}",
                        count(usize::from(view.discarded), "card", "cards")
                    ))
                    .dim(),
                );
            }
            lines.extend(self.challenge_lines(view, names));
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), text);
    }

    fn draw_hand(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        view: &BluffView,
        seating: &Seating,
        rows: u16,
    ) {
        let mut title = format!(" Your hand: {} ", count(view.hand.len(), "card", "cards"));
        if self.seat.is_some() && seating.host == self.seat {
            title.push_str("· host ");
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
        let [control, fan] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(cards::HEIGHT)]).areas(inner);
        let lines = self.hand_lines(view);
        if let Some(first) = lines.into_iter().next() {
            frame.render_widget(first, control);
        }
        let faces: Vec<Face> = self
            .order
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                view.hand.get(slot).map(|card| Face {
                    card: Some(*card),
                    cursor: i == self.cursor,
                    raised: self.selected.contains(slot),
                    ..Face::default()
                })
            })
            .collect();
        cards::draw_hand(frame.buffer_mut(), fan, &faces, rows);
    }

    /// The table as lists: players, pile, challenge and hand, for small terminals.
    fn draw_lists(&self, frame: &mut Frame<'_>, area: Rect, snapshot: &Snapshot, view: &BluffView) {
        let names = names_of(snapshot);
        let [top, challenge, hand] = Layout::vertical([
            Constraint::Min(6),
            Constraint::Length(5),
            Constraint::Length(6),
        ])
        .areas(area);
        let [players, pile] =
            Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(top);
        frame.render_widget(
            Paragraph::new(self.player_lines(view, snapshot))
                .block(Block::bordered().title(" Players ")),
            players,
        );
        frame.render_widget(
            Paragraph::new(self.pile_lines(view, &names))
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Pile ")),
            pile,
        );
        frame.render_widget(
            Paragraph::new(self.challenge_lines(view, &names))
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Challenge ")),
            challenge,
        );
        let (title, lines) = if self.watching(view) {
            (
                " Watching ".to_owned(),
                vec![Line::from(watching_note(self.seat)).dim()],
            )
        } else {
            (
                format!(" Your hand: {} ", count(view.hand.len(), "card", "cards")),
                self.hand_lines(view),
            )
        };
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(title)),
            hand,
        );
    }

    fn player_lines(&self, view: &BluffView, snapshot: &Snapshot) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        for (seat, name) in &snapshot.names {
            if snapshot.removed.contains(*seat) {
                continue;
            }
            let mut tags = Vec::new();
            if snapshot.room_host == Some(*seat) {
                tags.push("host");
            }
            if self.seat == Some(*seat) {
                tags.push("you");
            }
            if view.passed.contains(*seat) {
                tags.push("passed");
            }
            if snapshot.pending.contains(*seat) {
                tags.push("next game");
            }
            if snapshot.disconnected.contains(*seat) {
                tags.push("away");
            }
            let cards = view
                .hand_sizes
                .get(seat)
                .map(|n| count(usize::from(*n), "card", "cards"))
                .unwrap_or_default();
            let turn = view.turn == Some(*seat);
            let line = Line::from(format!(
                "{} {:<20} {cards:>9}  {}",
                if turn { ">" } else { " " },
                name.to_string(),
                tags.join(", ")
            ));
            lines.push(if turn { line.bold() } else { line });
        }
        lines
    }

    fn pile_lines(&self, view: &BluffView, names: &Names) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        match view.claim {
            Some(rank) => lines.push(Line::from(format!("Claim: {}", plural(rank))).bold()),
            None => lines.push(Line::from("No claim yet: a new round")),
        }
        let piled: usize = view.pile.iter().map(|(_, n)| usize::from(*n)).sum();
        lines.push(Line::from(format!(
            "Pile: {} face down",
            count(piled, "card", "cards")
        )));
        for (seat, n) in &view.pile {
            let claim = view
                .claim
                .map(|rank| name_n(rank, usize::from(*n)))
                .unwrap_or_default();
            lines.push(Line::from(format!(
                "  {} played {claim}",
                self.who_cap(names, *seat)
            )));
        }
        if view.discarded > 0 {
            lines.push(
                Line::from(format!(
                    "Discarded unseen: {}",
                    count(usize::from(view.discarded), "card", "cards")
                ))
                .dim(),
            );
        }
        lines.push(Line::from(""));
        lines.push(self.turn_line(view, names));
        lines
    }

    fn turn_line(&self, view: &BluffView, names: &Names) -> Line<'static> {
        if let Some(winner) = view.winner {
            return Line::from(format!("{} won!", self.who_cap(names, winner))).bold();
        }
        let Some(turn) = view.turn else {
            return Line::from("Bluff called: revealing the challenged cards...").yellow();
        };
        if !self.ready {
            return Line::from("Waiting for the room...").dim();
        }
        let last = view.pile.last().map(|(seat, _)| self.who_cap(names, *seat));
        if !self.my_turn() {
            let verb = if view.leading { "to lead" } else { "to answer" };
            return Line::from(format!("Waiting for {} {verb}", self.who(names, turn)));
        }
        let text = if view.leading {
            "Your turn: pick cards, choose the rank to claim, then Enter".to_owned()
        } else if view.final_play {
            format!(
                "{} played their last cards: call bluff (b), or pass (p) and they win",
                last.unwrap_or_default()
            )
        } else {
            let claim = view.claim.map(plural).unwrap_or_default();
            format!("Your turn: play more {claim} (Enter), pass (p) or call bluff (b)")
        };
        Line::from(text).bold().green()
    }

    fn challenge_lines(&self, view: &BluffView, names: &Names) -> Vec<Line<'static>> {
        let Some(outcome) = &view.last_challenge else {
            return vec![Line::from(if self.watching(view) {
                "No challenge yet."
            } else {
                "No challenge yet. On your turn, b calls bluff on the last play."
            })
            .dim()];
        };
        let challenger = self.who_cap(names, outcome.challenger);
        let challenged = self.who(names, outcome.challenged);
        let (verdict, loser) = if outcome.truthful {
            ("the truth", outcome.challenger)
        } else {
            ("a lie", outcome.challenged)
        };
        if self.revealing() {
            let loser = self.who_cap(names, loser);
            let mut cards = vec![Span::raw("Shown: ")];
            for card in outcome.shown.values() {
                cards.push(card_span(*card, Style::new()));
                cards.push(Span::raw(" "));
            }
            vec![
                Line::from(format!(
                    "{challenger} called bluff on {challenged} (claimed {}):",
                    plural(outcome.claim)
                ))
                .bold(),
                Line::from(cards),
                Line::from(format!("It was {verdict}! {loser} picked up the pile.")).bold(),
            ]
        } else {
            let loser = self.who(names, loser);
            vec![Line::from(format!(
                "Last: {challenger} called bluff on {challenged}: {verdict}; {loser} picked up \
                 the pile."
            ))
            .dim()]
        }
    }

    fn hand_lines(&self, view: &BluffView) -> Vec<Line<'static>> {
        let max = Self::max_play(view);
        let picked = self.selected.len();
        let control = if self.my_turn() && view.leading {
            format!(
                "Claim < {} > (Up/Down)   picked {picked} of up to {max}",
                plural(self.claim)
            )
        } else if self.my_turn() && !view.final_play {
            let claim = view.claim.map(plural).unwrap_or_default();
            format!("Picked {picked} of up to {max}, played as {claim}")
        } else {
            format!("Picked {picked}")
        };
        let mut cards = Vec::new();
        for (i, slot) in self.order.iter().enumerate() {
            let Some(card) = view.hand.get(slot) else {
                continue;
            };
            let mut style = Style::new();
            if i == self.cursor {
                style = style.add_modifier(Modifier::REVERSED);
            }
            if self.selected.contains(slot) {
                cards.push(Span::styled("[", style.bold()));
                cards.push(card_span(*card, style.bold()));
                cards.push(Span::styled("]", style.bold()));
            } else {
                cards.push(Span::styled(" ", style));
                cards.push(card_span(*card, style));
                cards.push(Span::styled(" ", style));
            }
            cards.push(Span::raw(" "));
        }
        vec![Line::from(control).dim(), Line::from(cards)]
    }

    /// How the game ended, for the Results screen.
    pub fn results(&self, snapshot: &Snapshot) -> Vec<Line<'static>> {
        self.results_lines(&names_of(snapshot))
    }

    fn results_lines(&self, names: &Names) -> Vec<Line<'static>> {
        let Some(view) = &self.view else {
            return vec![Line::from("The game is over.")];
        };
        let mut lines = vec![match view.winner {
            Some(winner) if self.seat == Some(winner) => Line::from("You win!").bold().green(),
            Some(winner) => Line::from(format!("{} wins!", self.who_cap(names, winner))).bold(),
            None => Line::from("No winner: the game ended early.").bold(),
        }];
        lines.push(Line::from(""));
        lines.push(Line::from("Cards left:"));
        let mut left: Vec<(u16, Seat)> = view.hand_sizes.iter().map(|(s, n)| (*n, *s)).collect();
        left.sort();
        for (n, seat) in left {
            let name = names.get(&seat).cloned().unwrap_or_default();
            lines.push(Line::from(format!(
                "  {name:<20} {:>9}",
                count(usize::from(n), "card", "cards")
            )));
        }
        lines
    }
}

/// The table before an update, to tell what changed.
struct Before {
    view: Option<BluffView>,
    my_turn: bool,
    reveal_until: Option<Instant>,
}

fn submit(action: &BluffAction) -> TableInput {
    match action.to_bytes() {
        Ok(bytes) => TableInput::Act(bytes),
        Err(e) => TableInput::Notice(e.to_string()),
    }
}

fn step(rank: Rank, by: i8) -> Rank {
    let len = Rank::ALL.len();
    let at = Rank::ALL.iter().position(|r| *r == rank).unwrap_or(0);
    let next = if by >= 0 {
        (at + 1) % len
    } else {
        (at + len - 1) % len
    };
    Rank::ALL.get(next).copied().unwrap_or(rank)
}

fn singular(rank: Rank) -> &'static str {
    match rank {
        Rank::Jack => "Jack",
        Rank::Queen => "Queen",
        Rank::King => "King",
        Rank::Ace => "Ace",
        other => other.label(),
    }
}

/// `Kings`, `7s`.
fn plural(rank: Rank) -> String {
    format!("{}s", singular(rank))
}

/// `1 King`, `3 Kings`.
fn name_n(rank: Rank, n: usize) -> String {
    if n == 1 {
        format!("1 {}", singular(rank))
    } else {
        format!("{n} {}", plural(rank))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::{render, render_buffer};
    use cipher_cards_core::Card;
    use cipher_cards_core::{SeatSet, Suit};
    use std::collections::BTreeMap;

    const ME: Seat = Seat(0);
    const BEA: Seat = Seat(1);

    fn card(rank: Rank, suit: Suit) -> Card {
        Card::new(rank, suit)
    }

    /// My turn to lead with `hand`; Bea holds the rest of a 52-card deck.
    fn view(hand: &[(u16, Card)]) -> BluffView {
        let n = u16::try_from(hand.len()).unwrap();
        BluffView {
            hand: hand.iter().map(|(s, c)| (SlotId(*s), *c)).collect(),
            hand_sizes: [(ME, n), (BEA, 52 - n)].into_iter().collect(),
            known_held: BTreeMap::new(),
            claim: None,
            pile: Vec::new(),
            discarded: 0,
            passed: SeatSet::default(),
            turn: Some(ME),
            leading: true,
            final_play: false,
            last_challenge: None,
            winner: None,
        }
    }

    fn leads(view: &BluffView) -> Vec<BluffAction> {
        view.hand
            .keys()
            .flat_map(|slot| {
                Rank::ALL.into_iter().map(|rank| BluffAction::Lead {
                    rank,
                    slots: vec![*slot],
                })
            })
            .collect()
    }

    fn follows(view: &BluffView) -> Vec<BluffAction> {
        let mut legal: Vec<BluffAction> = view
            .hand
            .keys()
            .map(|slot| BluffAction::Play { slots: vec![*slot] })
            .collect();
        legal.extend([BluffAction::Pass, BluffAction::Challenge]);
        legal
    }

    fn table(view: BluffView, legal: Vec<BluffAction>, now: Instant) -> BluffTable {
        let mut table = BluffTable {
            seat: Some(ME),
            ready: true,
            legal,
            ..BluffTable::default()
        };
        table.set_view(view, now);
        table
    }

    fn names() -> Names {
        [(ME, "Achal".to_owned()), (BEA, "Bea".to_owned())]
            .into_iter()
            .collect()
    }

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(table: &mut BluffTable, code: KeyCode) -> TableInput {
        table.key(&KeyEvent::from(code))
    }

    fn action(input: TableInput) -> BluffAction {
        match input {
            TableInput::Act(bytes) => postcard::from_bytes(&bytes).unwrap(),
            other => panic!("not an action: {other:?}"),
        }
    }

    fn hand() -> Vec<(u16, Card)> {
        vec![
            (0, card(Rank::Seven, Suit::Clubs)),
            (1, card(Rank::King, Suit::Spades)),
            (2, card(Rank::Two, Suit::Diamonds)),
        ]
    }

    #[test]
    fn a_lead_and_a_follow_send_the_picked_cards() {
        let now = Instant::now();
        let lead = view(&hand());
        let mut t = table(lead.clone(), leads(&lead), now);
        // Sorted by rank: 2♦ (slot 2), 7♣ (slot 0), K♠ (slot 1).
        assert!(text(&t.hand_lines(&lead)).contains(" 2♦   7♣   K♠ "));
        press(&mut t, KeyCode::Char(' '));
        press(&mut t, KeyCode::Right);
        press(&mut t, KeyCode::Char(' '));
        press(&mut t, KeyCode::Down);
        let shown = text(&t.hand_lines(&lead));
        assert!(shown.contains("Claim < Kings >"), "{shown}");
        assert!(shown.contains("[2♦] [7♣]  K♠ "), "{shown}");
        assert_eq!(
            action(press(&mut t, KeyCode::Enter)),
            BluffAction::Lead {
                rank: Rank::King,
                slots: vec![SlotId(0), SlotId(2)]
            }
        );
        assert!(t.selected().is_empty());

        let mut follow = view(&hand());
        follow.leading = false;
        follow.claim = Some(Rank::King);
        follow.pile = vec![(BEA, 2)];
        t.legal = follows(&follow);
        t.set_view(follow.clone(), now);
        press(&mut t, KeyCode::Right);
        press(&mut t, KeyCode::Char(' '));
        assert_eq!(
            action(press(&mut t, KeyCode::Enter)),
            BluffAction::Play {
                slots: vec![SlotId(1)]
            }
        );
        assert_eq!(action(press(&mut t, KeyCode::Char('p'))), BluffAction::Pass);
        assert_eq!(
            action(press(&mut t, KeyCode::Char('b'))),
            BluffAction::Challenge
        );
        let pile = text(&t.pile_lines(&follow, &names()));
        for line in [
            "Claim: Kings",
            "Bea played 2 Kings",
            "Your turn: play more Kings",
        ] {
            assert!(pile.contains(line), "{line:?} missing:\n{pile}");
        }
    }

    #[test]
    fn moves_the_rules_refuse_are_not_sent() {
        let now = Instant::now();
        let five: Vec<(u16, Card)> = (0..5)
            .map(|i| (i, card(Rank::ALL[usize::from(i)], Suit::Hearts)))
            .collect();
        let lead = view(&five);
        let mut t = table(lead.clone(), leads(&lead), now);
        assert!(
            matches!(press(&mut t, KeyCode::Enter), TableInput::Notice(n) if n.contains("Pick cards"))
        );
        assert!(
            matches!(press(&mut t, KeyCode::Char('p')), TableInput::Notice(n) if n.contains("cannot pass"))
        );
        for _ in 0..4 {
            press(&mut t, KeyCode::Char(' '));
            press(&mut t, KeyCode::Right);
        }
        // One pack has four of each rank, so a play holds at most four cards.
        assert!(
            matches!(press(&mut t, KeyCode::Char(' ')), TableInput::Notice(n) if n.contains("at most 4"))
        );
        assert_eq!(t.selected().len(), 4);
        press(&mut t, KeyCode::Esc);
        assert!(t.selected().is_empty());

        let mut last = view(&five);
        last.leading = false;
        last.final_play = true;
        last.claim = Some(Rank::Ace);
        last.pile = vec![(BEA, 1)];
        t.legal = vec![BluffAction::Pass, BluffAction::Challenge];
        t.set_view(last.clone(), now);
        press(&mut t, KeyCode::Char(' '));
        assert!(
            matches!(press(&mut t, KeyCode::Enter), TableInput::Notice(n) if n.contains("call bluff"))
        );
        assert!(text(&t.pile_lines(&last, &names())).contains("Bea played their last cards"));

        let mut theirs = view(&five);
        theirs.turn = Some(BEA);
        t.legal = Vec::new();
        t.set_view(theirs.clone(), now);
        assert!(
            matches!(press(&mut t, KeyCode::Char('b')), TableInput::Notice(n) if n.contains("Wait"))
        );
        assert!(text(&t.pile_lines(&theirs, &names())).contains("Waiting for Bea to lead"));
    }

    #[test]
    fn a_challenge_shows_its_cards_briefly_then_hides_them() {
        let now = Instant::now();
        let before = view(&hand());
        let mut t = table(before.clone(), Vec::new(), now);
        assert!(!t.revealing());
        let mut after = view(&hand());
        // Bea called bluff on my K♠-claimed 7♣ and Q♥: I picked the pile up, and everyone
        // has seen those two cards in my hand.
        after
            .hand
            .insert(SlotId(8), card(Rank::Queen, Suit::Hearts));
        after.known_held = [(
            ME,
            [
                (SlotId(0), card(Rank::Seven, Suit::Clubs)),
                (SlotId(8), card(Rank::Queen, Suit::Hearts)),
            ]
            .into_iter()
            .collect(),
        )]
        .into_iter()
        .collect();
        after.last_challenge = Some(ChallengeOutcome {
            challenger: BEA,
            challenged: ME,
            claim: Rank::King,
            shown: [
                (SlotId(0), card(Rank::Seven, Suit::Clubs)),
                (SlotId(8), card(Rank::Queen, Suit::Hearts)),
            ]
            .into_iter()
            .collect(),
            truthful: false,
        });
        t.set_view(after.clone(), now);
        assert!(t.revealing());
        let shown = text(&t.challenge_lines(&after, &names()));
        for line in [
            "Bea called bluff on you (claimed Kings):",
            "Shown: 7♣ Q♥",
            "It was a lie! You picked up the pile.",
        ] {
            assert!(shown.contains(line), "{line:?} missing:\n{shown}");
        }

        t.tick(now + REVEAL - Duration::from_millis(1));
        assert!(t.revealing());
        t.tick(now + REVEAL);
        let hidden = text(&t.challenge_lines(&after, &names()));
        assert_eq!(
            hidden,
            "Last: Bea called bluff on you: a lie; you picked up the pile."
        );
        // The same challenge in a later view is not shown again.
        t.set_view(after.clone(), now + REVEAL);
        assert!(!t.revealing());
        // Picked-up cards look like the rest of the hand.
        let held = text(&t.hand_lines(&after));
        assert!(held.contains(" Q♥ ") && !held.contains("known"), "{held}");
    }

    #[test]
    fn cards_seen_in_another_hand_are_not_drawn() {
        let now = Instant::now();
        let mut v = view(&hand());
        v.known_held = [(
            BEA,
            [(SlotId(40), card(Rank::Queen, Suit::Hearts))]
                .into_iter()
                .collect(),
        )]
        .into_iter()
        .collect();
        let t = table(v.clone(), leads(&v), now);
        let all = [
            text(&t.hand_lines(&v)),
            text(&t.pile_lines(&v, &names())),
            text(&t.challenge_lines(&v, &names())),
            text(&t.results_lines(&names())),
        ]
        .join("\n");
        assert!(!all.contains("Q♥"), "{all}");
        assert!(!format!("{t:?}").contains('♥'));
    }

    #[test]
    fn a_challenge_from_before_the_first_view_is_not_shown() {
        let mut v = view(&hand());
        v.last_challenge = Some(ChallengeOutcome {
            challenger: BEA,
            challenged: ME,
            claim: Rank::Two,
            shown: BTreeMap::new(),
            truthful: true,
        });
        let t = table(v, Vec::new(), Instant::now());
        assert!(!t.revealing());
    }

    #[test]
    fn results_name_the_winner_and_the_cards_left() {
        let now = Instant::now();
        let mut v = view(&[]);
        v.turn = None;
        v.winner = Some(ME);
        let t = table(v.clone(), Vec::new(), now);
        let won = text(&t.results_lines(&names()));
        assert!(won.starts_with("You win!"), "{won}");
        assert!(won.contains("Achal                  0 cards"), "{won}");
        assert!(won.contains("Bea                   52 cards"), "{won}");
        v.winner = Some(BEA);
        let t = table(v, Vec::new(), now);
        assert!(text(&t.results_lines(&names())).starts_with("Bea wins!"));
    }

    #[test]
    fn each_change_has_its_sound() {
        let now = Instant::now();
        let mut t = BluffTable {
            seat: Some(ME),
            ready: true,
            ..BluffTable::default()
        };
        let step = |t: &mut BluffTable, v: &BluffView| {
            let before = t.before();
            t.set_view(v.clone(), now);
            t.cue_since(before)
        };
        let mut v = view(&hand());
        v.turn = Some(BEA);
        assert_eq!(step(&mut t, &v), Some(Cue::Deal));
        assert_eq!(step(&mut t, &v), None);
        v.pile = vec![(BEA, 2)];
        v.claim = Some(Rank::King);
        v.leading = false;
        v.turn = Some(ME);
        assert_eq!(step(&mut t, &v), Some(Cue::Turn));
        v.hand.remove(&SlotId(0));
        v.pile.push((ME, 1));
        v.turn = Some(BEA);
        assert_eq!(step(&mut t, &v), Some(Cue::Play));
        v.last_challenge = Some(ChallengeOutcome {
            challenger: BEA,
            challenged: ME,
            claim: Rank::King,
            shown: BTreeMap::new(),
            truthful: true,
        });
        v.pile.clear();
        assert_eq!(step(&mut t, &v), Some(Cue::Challenge));
        let mut lost = v.clone();
        lost.winner = Some(BEA);
        v.winner = Some(ME);
        assert_eq!(step(&mut t.clone(), &lost), Some(Cue::Lose));
        assert_eq!(step(&mut t, &v), Some(Cue::Win));
        assert_eq!(step(&mut t, &v), None);
    }

    /// Four players at the table: Bea led two Kings, Cy played one, and it is Dev's turn;
    /// Cy is away and Bea hosts.
    fn four_at_the_table() -> (BluffTable, BluffView, Seating) {
        let hand: Vec<(u16, Card)> = [
            (Rank::Two, Suit::Clubs),
            (Rank::Five, Suit::Hearts),
            (Rank::Seven, Suit::Clubs),
            (Rank::Nine, Suit::Diamonds),
            (Rank::Ten, Suit::Spades),
            (Rank::Ten, Suit::Hearts),
            (Rank::Jack, Suit::Clubs),
            (Rank::Queen, Suit::Hearts),
            (Rank::King, Suit::Spades),
            (Rank::Ace, Suit::Diamonds),
        ]
        .iter()
        .zip(0..)
        .map(|((r, s), i)| (i, card(*r, *s)))
        .collect();
        let mut v = view(&hand);
        v.hand_sizes = [(ME, 10), (BEA, 11), (Seat(2), 12), (Seat(3), 13)]
            .into_iter()
            .collect();
        v.leading = false;
        v.claim = Some(Rank::King);
        v.pile = vec![(BEA, 2), (Seat(2), 1)];
        v.turn = Some(Seat(3));
        let mut t = table(v.clone(), Vec::new(), Instant::now());
        press(&mut t, KeyCode::Right);
        press(&mut t, KeyCode::Char(' '));
        press(&mut t, KeyCode::Right);
        let seating = Seating {
            names: [
                (ME, "Achal".to_owned()),
                (BEA, "Bea".to_owned()),
                (Seat(2), "Cy".to_owned()),
                (Seat(3), "Dev".to_owned()),
            ]
            .into_iter()
            .collect(),
            host: Some(BEA),
            away: [Seat(2)].into_iter().collect(),
        };
        (t, v, seating)
    }

    #[test]
    fn the_players_sit_around_the_pile_and_the_hand_is_cards() {
        let (t, v, seating) = four_at_the_table();
        let drawn = render(100, 22, |f| {
            assert!(t.draw_round(f, f.area(), &seating, &v));
        });
        for text in [
            // Clockwise from your left: Bea (left), Cy (top), Dev (right, to play).
            "╭ Bea ",
            "11 cards",
            "╭ Cy ",
            "away",
            "╭▶ Dev ",
            " Pile ",
            "Waiting for Dev to answer",
            "Claim: Kings   3 cards face down",
            "Bea played 2 Kings",
            "Your hand: 10 cards",
            "│10♠",
            "│10♥",
        ] {
            assert!(drawn.contains(text), "{text:?} missing:\n{drawn}");
        }
        let lines: Vec<&str> = drawn.lines().collect();
        let row = |text: &str| lines.iter().position(|l| l.contains(text)).unwrap();
        assert!(row("╭ Cy ") < row("╭ Bea ") && row("╭ Bea ") < row("Your hand"));
        // The picked 5♥ stands a row above the rest of the hand.
        assert!(row("│5♥ ") < row("│2♣ "), "{drawn}");
    }

    #[test]
    fn ten_players_fit_around_the_table() {
        let (mut t, mut v, mut seating) = four_at_the_table();
        for i in 4..10u8 {
            v.hand_sizes.insert(Seat(i), 5);
            seating.names.insert(Seat(i), format!("Player {i}"));
        }
        t.set_view(v.clone(), Instant::now());
        let drawn = render(118, 26, |f| {
            assert!(t.draw_round(f, f.area(), &seating, &v));
        });
        for i in 4..10 {
            assert!(
                drawn.contains(&format!("╭ Player {i} ")),
                "{i} missing:\n{drawn}"
            );
        }
        assert!(drawn.contains(" Pile "), "{drawn}");
    }

    #[test]
    fn a_challenge_turns_its_cards_face_up_on_the_pile() {
        let (mut t, mut v, seating) = four_at_the_table();
        let now = Instant::now();
        v.last_challenge = Some(ChallengeOutcome {
            challenger: Seat(3),
            challenged: Seat(2),
            claim: Rank::King,
            shown: [(SlotId(40), card(Rank::Seven, Suit::Clubs))]
                .into_iter()
                .collect(),
            truthful: false,
        });
        v.pile.clear();
        t.set_view(v.clone(), now);
        assert!(t.revealing());
        let drawn = render(100, 22, |f| {
            assert!(t.draw_round(f, f.area(), &seating, &v));
        });
        for text in [
            "│7♣ │",
            "Dev called bluff on Cy (claimed Kings):",
            "It was a lie! Cy picked up the pile.",
        ] {
            assert!(drawn.contains(text), "{text:?} missing:\n{drawn}");
        }
    }

    #[test]
    fn plain_terminals_get_ascii_cards_without_colours() {
        let (t, v, seating) = four_at_the_table();
        let look = crate::look::Look {
            color: false,
            ascii: true,
        };
        let (_, buffer) = render_buffer(100, 22, |f| {
            assert!(t.draw_round(f, f.area(), &seating, &v));
            look.apply(f.buffer_mut());
        });
        let text: String = buffer.content.iter().map(|c| c.symbol()).collect();
        assert!(text.is_ascii());
        // The cursor's card (7♣) keeps a border of its own.
        for drawn in [
            "+---+", "|10S|", "|10H|", "|5H |", "#7C #", "#===#", "+ Bea ", "> Dev ",
        ] {
            assert!(text.contains(drawn), "{drawn:?} missing");
        }
        assert!(buffer
            .content
            .iter()
            .all(|c| c.fg == ratatui::style::Color::Reset && c.bg == ratatui::style::Color::Reset));
        // The turn and the cursor still show, in bold and reverse video.
        assert!(buffer
            .content
            .iter()
            .any(|c| c.modifier.contains(Modifier::REVERSED)));
    }

    #[test]
    fn a_watcher_sees_every_player_and_the_pile_but_no_hand() {
        let (_, mut v, seating) = four_at_the_table();
        v.hand.clear();
        let mut t = BluffTable {
            ready: true,
            ..BluffTable::default()
        };
        t.set_view(v.clone(), Instant::now());
        let drawn = render(100, 22, |f| {
            assert!(t.draw_round(f, f.area(), &seating, &v));
        });
        for text in [
            // Achal (the first seat) sits at the bottom, the rest clockwise from there.
            "╭ Bea ",
            "11 cards",
            "╭ Cy ",
            "╭▶ Dev ",
            " Pile ",
            "Claim: Kings   3 cards face down",
            "Bea played 2 Kings",
            "Waiting for Dev to answer",
            " Achal · 10 cards ",
            "You are watching: every hand stays hidden",
            "│░░░│",
        ] {
            assert!(drawn.contains(text), "{text:?} missing:\n{drawn}");
        }
        for face in ['♠', '♥', '♦', '♣'] {
            assert!(!drawn.contains(face), "{face} drawn:\n{drawn}");
        }
        assert!(!drawn.contains("Your hand"), "{drawn}");

        // A seat waiting for the next hand watches too.
        t.seat = Some(Seat(4));
        let pending = render(100, 22, |f| {
            assert!(t.draw_round(f, f.area(), &seating, &v));
        });
        assert!(
            pending.contains("Your seat joins at the next hand"),
            "{pending}"
        );
    }

    #[test]
    fn a_watcher_hears_no_win_or_loss() {
        let (_, mut v, _) = four_at_the_table();
        v.hand.clear();
        for seat in [None, Some(Seat(4))] {
            let mut t = BluffTable {
                seat,
                ready: true,
                ..BluffTable::default()
            };
            t.set_view(v.clone(), Instant::now());
            let before = t.before();
            let mut over = v.clone();
            over.turn = None;
            over.winner = Some(BEA);
            t.set_view(over, Instant::now());
            assert_eq!(t.cue_since(before), None);
        }
    }

    #[test]
    fn a_small_terminal_gets_the_lists() {
        let (t, v, seating) = four_at_the_table();
        render(60, 14, |f| {
            assert!(!t.draw_round(f, f.area(), &seating, &v));
        });
    }

    #[test]
    fn claims_cycle_through_every_rank() {
        assert_eq!(step(Rank::Ace, 1), Rank::Two);
        assert_eq!(step(Rank::Two, -1), Rank::Ace);
        assert_eq!(plural(Rank::Ten), "10s");
        assert_eq!(name_n(Rank::Queen, 1), "1 Queen");
    }
}
