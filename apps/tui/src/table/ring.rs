//! Players around the table: you at the bottom (your hand), the others in seat order going
//! clockwise from your left, up the left side, along the top and down the right side, with
//! the pile or floor in the centre.
//!
//! ```text
//! ╭ Bea ──────╮   ╭▶ Cy ──────╮   ╭ Dev ──────╮
//! │ 17 cards  │   │ 17 cards  │   │ 17 cards  │
//! ╰───────────╯   ╰───────────╯   ╰───────────╯
//! ╭ Ann ─────╮ ╭ Pile ──────────────────╮ ╭ Eve ─────╮
//! │ 18 cards │ │          ...           │ │ 17 cards │
//! ╰──────────╯ ╰────────────────────────╯ ╰──────────╯
//! ```

use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};
use ratatui::Frame;

/// A player's box: a border, the name in the title and two lines.
pub const BADGE_HEIGHT: u16 = 4;
/// The widest player box.
pub const BADGE_WIDTH: u16 = 24;
/// The narrowest player box.
pub const MIN_BADGE_WIDTH: u16 = 14;

/// Where everything goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ring {
    /// One box per other player, in seat order after yours (clockwise from your left).
    pub seats: Vec<Rect>,
    /// The table's centre: the pile or the floor.
    pub center: Rect,
}

/// How many of `others` sit on the left, along the top and on the right.
pub fn split(others: usize) -> (usize, usize, usize) {
    let side = others / 3;
    (side, others - 2 * side, side)
}

/// The places for `others` players around `area`, or `None` when the boxes do not fit
/// (the table then falls back to lists).
pub fn layout(area: Rect, others: usize) -> Option<Ring> {
    let (left, top, right) = split(others);
    let column = if left + right > 0 {
        BADGE_WIDTH.min(area.width / 5).max(MIN_BADGE_WIDTH)
    } else {
        0
    };
    let inner_x = area.x + column;
    let inner_width = area.width.checked_sub(2 * column)?;
    let top_count = u16::try_from(top).ok()?;
    let top_height = if top > 0 { BADGE_HEIGHT } else { 0 };
    let mut seats = Vec::with_capacity(others);

    // The left side, bottom to top (clockwise from your left).
    let below_top = Rect::new(
        area.x,
        area.y + top_height,
        column,
        area.height.checked_sub(top_height)?,
    );
    let mut left_side = stack(below_top, left)?;
    left_side.reverse();
    seats.extend(left_side);

    if top > 0 {
        let slot = inner_width / top_count;
        let width = slot.saturating_sub(1).min(BADGE_WIDTH);
        if width < MIN_BADGE_WIDTH {
            return None;
        }
        for i in 0..top_count {
            let x = inner_x + i * slot + (slot - width) / 2;
            seats.push(Rect::new(x, area.y, width, BADGE_HEIGHT));
        }
    }

    let right_side = Rect::new(area.right() - column, below_top.y, column, below_top.height);
    seats.extend(stack(right_side, right)?);

    let gap = if column > 0 { 1 } else { 0 };
    let center = Rect::new(
        inner_x + gap,
        area.y + top_height,
        inner_width.checked_sub(2 * gap)?,
        area.height - top_height,
    );
    Some(Ring { seats, center })
}

/// `n` boxes spread down `area`, top to bottom.
fn stack(area: Rect, n: usize) -> Option<Vec<Rect>> {
    let count = u16::try_from(n).ok()?;
    if count == 0 {
        return Some(Vec::new());
    }
    if area.height < count * BADGE_HEIGHT {
        return None;
    }
    let slot = area.height / count;
    Some(
        (0..count)
            .map(|i| {
                let y = area.y + i * slot + (slot - BADGE_HEIGHT) / 2;
                Rect::new(area.x, y, area.width, BADGE_HEIGHT)
            })
            .collect(),
    )
}

/// A player's box.
#[derive(Clone, Debug, Default)]
pub struct Badge {
    /// The shown name.
    pub name: String,
    /// It is this player's turn.
    pub turn: bool,
    /// The lines under the name (cards held, marks).
    pub lines: Vec<Line<'static>>,
}

impl Badge {
    /// Draws the box in `area`.
    pub fn draw(&self, frame: &mut Frame<'_>, area: Rect) {
        let (title, border) = if self.turn {
            (format!("▶ {} ", self.name), Style::new().green().bold())
        } else {
            (format!(" {} ", self.name), Style::new())
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(border)
            .padding(Padding::horizontal(1))
            .title(Line::from(title).style(border));
        frame.render_widget(Paragraph::new(self.lines.clone()).block(block), area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_others_sit_around_without_overlapping() {
        assert_eq!(split(1), (0, 1, 0));
        assert_eq!(split(2), (0, 2, 0));
        assert_eq!(split(3), (1, 1, 1));
        assert_eq!(split(5), (1, 3, 1));
        assert_eq!(split(9), (3, 3, 3));
        let area = Rect::new(2, 3, 116, 18);
        for others in 1..=9 {
            let ring = layout(area, others).unwrap();
            assert_eq!(ring.seats.len(), others);
            let mut all = ring.seats.clone();
            all.push(ring.center);
            for (i, a) in all.iter().enumerate() {
                assert_eq!(area.union(*a), area, "{others}: {a:?}");
                for b in &all[i + 1..] {
                    assert!(!a.intersects(*b), "{others}: {a:?} and {b:?}");
                }
            }
            assert!(ring.center.width >= 60, "{others}: {:?}", ring.center);
        }
    }

    #[test]
    fn seat_order_runs_clockwise_from_your_left() {
        // Four players: left, top (your Seep partner, opposite you), right.
        let ring = layout(Rect::new(0, 0, 100, 16), 3).unwrap();
        let [left, top, right] = ring.seats[..] else {
            panic!()
        };
        assert_eq!(left.x, 0);
        assert!(left.y > top.y && right.y > top.y);
        assert!(right.x > top.x && top.x > left.x);
        // Seven: up the left side, along the top, down the right side.
        let ring = layout(Rect::new(0, 0, 116, 20), 6).unwrap();
        let s = &ring.seats;
        assert!(s[0].y > s[1].y && s[0].x == s[1].x);
        assert!(s[2].y == s[3].y && s[2].x < s[3].x);
        assert!(s[4].y < s[5].y && s[4].x == s[5].x && s[4].x > s[3].x);
    }

    #[test]
    fn a_small_area_does_not_fit() {
        assert!(layout(Rect::new(0, 0, 40, 6), 3).is_none());
        assert!(layout(Rect::new(0, 0, 50, 30), 9).is_none());
    }
}
