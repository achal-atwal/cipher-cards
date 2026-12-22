//! A scripted player for the multi-process tests (`cipher-cards-bot`): it reads the same [`App`] a
//! person sees and answers with the keys a person would press.
//!
//! At Bluff, when it leads it plays up to four cards claiming Aces; when it follows it
//! passes, or calls bluff once if asked to. At Seep it takes the first choice offered: the
//! lowest bid (or the throw-in), the first playable card, then the first move listed for it.
//! At Bhabhi it leads its lowest card, follows under the highest card so far when it can
//! (else as low as it can), plays its highest card as a thulla, and draws the first card
//! offered; every fifth move it plays another legal card instead, so no two games run alike.
//! At 3-2-5 it names its longest suit trump, pulls a card further along the hand each move,
//! gives back its lowest card outside trump, leads its highest card, and follows with the
//! cheapest card that wins the trick, else its lowest; every fifth move it plays another
//! legal card instead.
//! It moves once per change of the room's log, so a move in flight is not sent twice.

use ratatui::crossterm::event::KeyCode;

use crate::app::{App, RoomScreen, Screen};
use crate::table::{BhabhiTable, BluffTable, SeepTable, Table, ThreeTwoFiveTable};
use cipher_cards_seep::Step;

/// Most cards the bot plays in one lead.
const LEAD: usize = 4;

/// The scripted player's memory.
#[derive(Clone, Debug, Default)]
pub struct Bot {
    challenge: bool,
    moved_at: Option<u64>,
    moves: usize,
}

impl Bot {
    /// A bot that calls bluff on its first chance if `challenge_once`, then only passes.
    pub fn new(challenge_once: bool) -> Bot {
        Bot {
            challenge: challenge_once,
            moved_at: None,
            moves: 0,
        }
    }

    /// Moves made so far.
    pub fn moves(&self) -> usize {
        self.moves
    }

    /// The keys to press now: a whole move on the bot's turn, else none.
    pub fn keys(&mut self, app: &App) -> Vec<KeyCode> {
        let Screen::Room(RoomScreen {
            snapshot: Some(snapshot),
            table: Some(table),
            ..
        }) = &app.screen
        else {
            return Vec::new();
        };
        if self.moved_at == Some(snapshot.log_len) {
            return Vec::new();
        }
        let keys = match table {
            Table::Bluff(table) if table.my_turn() => self.move_keys(table),
            Table::Seep(table) if table.my_turn() => seep_keys(table),
            Table::Bhabhi(table) if table.my_turn() => bhabhi_keys(table, self.moves),
            Table::ThreeTwoFive(table) if table.my_turn() => three_two_five_keys(table, self.moves),
            _ => None,
        };
        let Some(keys) = keys else {
            return Vec::new();
        };
        self.moved_at = Some(snapshot.log_len);
        self.moves += 1;
        keys
    }

    fn move_keys(&mut self, table: &BluffTable) -> Option<Vec<KeyCode>> {
        let view = table.view()?;
        if !view.leading {
            let key = if std::mem::take(&mut self.challenge) {
                'b'
            } else {
                'p'
            };
            return Some(vec![KeyCode::Char(key)]);
        }
        let mut keys = vec![KeyCode::Esc];
        keys.extend(std::iter::repeat_n(KeyCode::Left, view.hand.len()));
        for i in 0..view.hand.len().min(LEAD) {
            if i > 0 {
                keys.push(KeyCode::Right);
            }
            keys.push(KeyCode::Char(' '));
        }
        keys.push(KeyCode::Enter);
        Some(keys)
    }
}

fn seep_keys(table: &SeepTable) -> Option<Vec<KeyCode>> {
    let view = table.view()?;
    match view.step {
        Step::Play => {
            let playable = table.playable();
            let at = playable.iter().position(|p| *p)?;
            let mut keys = vec![KeyCode::Left; playable.len()];
            keys.extend(std::iter::repeat_n(KeyCode::Right, at));
            keys.push(KeyCode::Enter);
            Some(keys)
        }
        Step::Bid | Step::Resolve { .. } => {
            let mut keys = vec![KeyCode::Up; table.choices().len()];
            keys.push(KeyCode::Enter);
            Some(keys)
        }
        _ => None,
    }
}

fn bhabhi_keys(table: &BhabhiTable, moves: usize) -> Option<Vec<KeyCode>> {
    let drawable = table.drawable();
    if !drawable.is_empty() {
        let mut keys = vec![KeyCode::Left; drawable.len()];
        keys.push(KeyCode::Enter);
        return Some(keys);
    }
    let view = table.view()?;
    let order = table.order();
    let playable: Vec<usize> = table
        .playable()
        .iter()
        .enumerate()
        .filter_map(|(i, p)| p.then_some(i))
        .collect();
    let card = |i: &usize| order.get(*i).and_then(|slot| view.hand.get(slot)).copied();
    let value = |i: &usize| card(i).map_or(0, |c| c.rank.value());
    let at = if moves % 5 == 4 {
        playable.get(moves / 5 % playable.len().max(1)).copied()
    } else {
        match view.led {
            None => playable.iter().copied().min_by_key(value),
            Some(led) => {
                let top = view
                    .trick
                    .iter()
                    .filter(|p| p.card.suit == led)
                    .map(|p| p.card.rank.value())
                    .max()
                    .unwrap_or(0);
                let follows: Vec<usize> = playable
                    .iter()
                    .copied()
                    .filter(|i| card(i).is_some_and(|c| c.suit == led))
                    .collect();
                follows
                    .iter()
                    .copied()
                    .filter(|i| value(i) < top)
                    .max_by_key(value)
                    .or_else(|| follows.iter().copied().min_by_key(value))
                    .or_else(|| playable.iter().copied().max_by_key(value))
            }
        }
    }?;
    let mut keys = vec![KeyCode::Left; order.len()];
    keys.extend(std::iter::repeat_n(KeyCode::Right, at));
    keys.push(KeyCode::Enter);
    Some(keys)
}

fn three_two_five_keys(table: &ThreeTwoFiveTable, moves: usize) -> Option<Vec<KeyCode>> {
    let view = table.view()?;
    let trumps = table.trumps();
    if !trumps.is_empty() {
        let longest = (0..trumps.len())
            .max_by_key(|&i| view.hand.values().filter(|c| c.suit == trumps[i]).count())?;
        let mut keys = vec![KeyCode::Left; trumps.len()];
        keys.extend(std::iter::repeat_n(KeyCode::Right, longest));
        keys.push(KeyCode::Enter);
        return Some(keys);
    }
    let pullable = table.pullable();
    if !pullable.is_empty() {
        let mut keys = vec![KeyCode::Left; pullable.len()];
        keys.extend(std::iter::repeat_n(KeyCode::Right, moves % pullable.len()));
        keys.push(KeyCode::Enter);
        return Some(keys);
    }
    let order = table.order();
    let playable: Vec<usize> = table
        .playable()
        .iter()
        .enumerate()
        .filter_map(|(i, p)| p.then_some(i))
        .collect();
    let card = |i: &usize| order.get(*i).and_then(|slot| view.hand.get(slot)).copied();
    let strength = |c: cipher_cards_core::Card| match c.suit {
        s if Some(s) == view.trump => 20 + c.rank.value(),
        s if Some(s) == view.led => c.rank.value(),
        _ => 0,
    };
    let value = |i: &usize| card(i).map_or(0, |c| c.rank.value());
    let at = if view.step == cipher_cards_three_two_five::Step::Give {
        playable
            .iter()
            .copied()
            .min_by_key(|i| card(i).map(|c| (Some(c.suit) == view.trump, c.rank.value())))
    } else if moves % 5 == 4 {
        playable.get(moves / 5 % playable.len().max(1)).copied()
    } else {
        match view.trick.iter().map(|p| strength(p.card)).max() {
            None => playable.iter().copied().max_by_key(value),
            Some(best) => playable
                .iter()
                .copied()
                .filter(|i| card(i).is_some_and(|c| strength(c) > best))
                .min_by_key(|i| card(i).map_or(0, strength))
                .or_else(|| playable.iter().copied().min_by_key(value)),
        }
    }?;
    let mut keys = vec![KeyCode::Left; order.len()];
    keys.extend(std::iter::repeat_n(KeyCode::Right, at));
    keys.push(KeyCode::Enter);
    Some(keys)
}
