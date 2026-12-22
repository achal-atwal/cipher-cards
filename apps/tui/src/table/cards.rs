//! Cards drawn as small boxes, rank and suit in two corners, and hands drawn as a fan that
//! overlaps when the row is narrow.
//!
//! ```text
//! ┌───┐ ┌───┐   ┌──┌──┏━━━┓───┐
//! │10♥│ │K♠ │   │10│K♠┃A♦ ┃2♣ │
//! │10♥│ │ K♠│   │10│ K┃ A♦┃ 2♣│
//! └───┘ └───┘   └──└──┗━━━┛───┘
//! ```
//!
//! Faces are written straight into the frame's buffer, one character per cell (every
//! character used is one column wide). The ASCII and no-color fallbacks are applied to the
//! whole frame afterwards ([`crate::look`]).

use cipher_cards_core::Card;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

/// A card's width in cells.
pub const WIDTH: u16 = 5;
/// A card's height in cells.
pub const HEIGHT: u16 = 4;
/// The narrowest overlap: the card's left border and the first two cells of its rank.
pub const MIN_STEP: u16 = 3;

/// How one card of a row is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Face {
    /// The card; `None` draws its back.
    pub card: Option<Card>,
    /// Under the cursor: a heavy border, highlighted and drawn over its neighbours.
    pub cursor: bool,
    /// Raised one row (picked for a play, or the card under the cursor in Seep).
    pub raised: bool,
    /// Shown dimmed (it cannot be played now).
    pub dim: bool,
    /// Marked with a double border (a floor card the chosen move takes or uses).
    pub lit: bool,
}

impl Face {
    /// A face-up card.
    pub fn up(card: Card) -> Face {
        Face {
            card: Some(card),
            ..Face::default()
        }
    }

    /// A card's back.
    pub fn back() -> Face {
        Face::default()
    }
}

/// The step between card origins for `n` cards in `width` cells: a gap of one cell when
/// they fit, else the widest overlap that fits, or `None` when even [`MIN_STEP`] does not.
pub fn step(n: usize, width: u16) -> Option<u16> {
    let Some(gaps) = n.checked_sub(1) else {
        return Some(WIDTH + 1);
    };
    let gaps = u16::try_from(gaps).ok()?;
    (MIN_STEP..=WIDTH + 1)
        .rev()
        .find(|s| gaps.saturating_mul(*s).saturating_add(WIDTH) <= width)
}

/// Cells a row of `n` cards takes at `step`.
pub fn row_width(n: usize, step: u16) -> u16 {
    let gaps = u16::try_from(n.saturating_sub(1)).unwrap_or(u16::MAX);
    match n {
        0 => 0,
        _ => gaps.saturating_mul(step).saturating_add(WIDTH),
    }
}

/// Draws `faces` left to right from the top left of `area` (the bottom [`HEIGHT`] rows hold
/// the cards; a raised card uses the row above), overlapping as [`step`] says. Returns the
/// cells used, or `None` (and draws nothing) when they do not fit.
pub fn draw_row(buf: &mut Buffer, area: Rect, faces: &[Face]) -> Option<u16> {
    if area.height < HEIGHT {
        return None;
    }
    let step = step(faces.len(), area.width)?;
    let top = area.y + area.height - HEIGHT;
    let mut cursor = None;
    let mut x = area.x;
    for face in faces {
        if face.cursor {
            cursor = Some((x, *face));
        } else {
            draw(buf, area, x, top, face);
        }
        x = x.saturating_add(step);
    }
    // The cursor's card lies over its neighbours, as if pulled out of the fan.
    if let Some((x, face)) = cursor {
        draw(buf, area, x, top, &face);
    }
    Some(row_width(faces.len(), step))
}

/// Rows a hand of `n` cards needs to fit in `width`: one, or two when one row would overlap
/// more than [`MIN_STEP`] allows; `None` when two do not fit either.
pub fn hand_rows(n: usize, width: u16) -> Option<u16> {
    (1..=2u16).find(|rows| step(n.div_ceil(usize::from(*rows)), width).is_some())
}

/// Height of a hand drawn over `rows` rows (each with a row above for raised cards).
pub fn hand_height(rows: u16) -> u16 {
    rows * (HEIGHT + 1)
}

/// Draws a hand over `rows` rows (the first half of the cards on the first), each row
/// centred. Returns `false`, drawing nothing, when it does not fit `area`.
pub fn draw_hand(buf: &mut Buffer, area: Rect, faces: &[Face], rows: u16) -> bool {
    let per_row = faces.len().div_ceil(usize::from(rows.max(1))).max(1);
    if area.height < hand_height(rows) || step(per_row, area.width).is_none() {
        return false;
    }
    for (i, chunk) in faces.chunks(per_row).enumerate() {
        let i = u16::try_from(i).unwrap_or(0);
        let width = step(chunk.len(), area.width).map_or(area.width, |s| row_width(chunk.len(), s));
        let row = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + i * (HEIGHT + 1),
            width,
            HEIGHT + 1,
        );
        draw_row(buf, row, chunk);
    }
    true
}

/// Draws a stack of `n` backs (up to three shown, offset by a cell): a face-down pile.
pub fn draw_stack(buf: &mut Buffer, area: Rect, n: usize) {
    let shown = u16::try_from(n.min(3)).unwrap_or(3);
    let top = area.y + area.height.saturating_sub(HEIGHT);
    for i in 0..shown {
        draw(buf, area, area.x + i, top, &Face::back());
    }
}

fn draw(buf: &mut Buffer, area: Rect, x: u16, top: u16, face: &Face) {
    let y = if face.raised {
        top.saturating_sub(1)
    } else {
        top
    };
    let y = y.max(area.y);
    let mut frame = Style::new();
    let mut text = Style::new();
    if let Some(card) = face.card {
        if card.suit.is_red() {
            text = text.fg(Color::Red);
        }
    } else {
        frame = frame.fg(Color::Blue);
        text = text.fg(Color::Blue);
    }
    if face.lit {
        frame = frame.fg(Color::Yellow).add_modifier(Modifier::BOLD);
        text = text.add_modifier(Modifier::BOLD);
    }
    if face.cursor {
        frame = frame.fg(Color::Cyan).add_modifier(Modifier::BOLD);
        text = text.add_modifier(Modifier::BOLD | Modifier::REVERSED);
    }
    if face.dim {
        frame = frame.add_modifier(Modifier::DIM);
        text = text.add_modifier(Modifier::DIM);
    }
    let (top_row, bottom_row) = match face.card {
        Some(card) => {
            let label = format!("{}{}", card.rank.label(), card.suit.symbol());
            (format!("{label:<3}"), format!("{label:>3}"))
        }
        None => ("░░░".to_owned(), "░░░".to_owned()),
    };
    let mut put = |dx: u16, dy: u16, c: char, style: Style| {
        let (cx, cy) = (x.saturating_add(dx), y.saturating_add(dy));
        if cx < area.right() && cy < area.bottom() {
            if let Some(cell) = buf.cell_mut((cx, cy)) {
                cell.set_char(c).set_style(style);
            }
        }
    };
    // The cursor's card has a heavy border and a marked card a double one, so they show
    // without colours too.
    let [tl, tr, bl, br, h, v] = if face.cursor {
        ['┏', '┓', '┗', '┛', '━', '┃']
    } else if face.lit {
        ['╔', '╗', '╚', '╝', '═', '║']
    } else {
        ['┌', '┐', '└', '┘', '─', '│']
    };
    put(0, 0, tl, frame);
    put(4, 0, tr, frame);
    put(0, 3, bl, frame);
    put(4, 3, br, frame);
    for dx in 1..4 {
        put(dx, 0, h, frame);
        put(dx, 3, h, frame);
    }
    for dy in 1..3 {
        put(0, dy, v, frame);
        put(4, dy, v, frame);
    }
    for (dy, row) in [(1, &top_row), (2, &bottom_row)] {
        for (dx, c) in (1..4).zip(row.chars()) {
            put(dx, dy, c, if c == ' ' { Style::new() } else { text });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cipher_cards_core::{Rank, Suit};

    fn text(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn faces(cards: &[(Rank, Suit)]) -> Vec<Face> {
        cards
            .iter()
            .map(|(r, s)| Face::up(Card::new(*r, *s)))
            .collect()
    }

    #[test]
    fn a_row_spaces_its_cards_and_overlaps_when_narrow() {
        assert_eq!(step(0, 0), Some(6));
        assert_eq!(step(1, 5), Some(6));
        assert_eq!(step(1, 4), None);
        assert_eq!(step(3, 17), Some(6));
        assert_eq!(step(3, 16), Some(5));
        assert_eq!(step(3, 11), Some(3));
        assert_eq!(step(3, 10), None);
        assert_eq!(row_width(4, 4), 17);

        let cards = faces(&[(Rank::Ten, Suit::Hearts), (Rank::King, Suit::Spades)]);
        let buf_area = Rect::new(0, 0, 11, 4);
        let mut buf = Buffer::empty(buf_area);
        assert_eq!(draw_row(&mut buf, buf_area, &cards), Some(11));
        assert_eq!(
            text(&buf),
            "┌───┐ ┌───┐\n│10♥│ │K♠ │\n│10♥│ │ K♠│\n└───┘ └───┘\n"
        );
        // Red suits are red, black ones keep the terminal's colour.
        assert_eq!(buf[(1, 1)].fg, Color::Red);
        assert_eq!(buf[(7, 1)].fg, Color::Reset);

        let cards = faces(&[
            (Rank::Ten, Suit::Hearts),
            (Rank::King, Suit::Spades),
            (Rank::Ace, Suit::Diamonds),
            (Rank::Two, Suit::Clubs),
        ]);
        let buf_area = Rect::new(0, 0, 14, 4);
        let mut buf = Buffer::empty(buf_area);
        assert_eq!(draw_row(&mut buf, buf_area, &cards), Some(14));
        assert_eq!(
            text(&buf),
            "┌──┌──┌──┌───┐\n│10│K♠│A♦│2♣ │\n│10│ K│ A│ 2♣│\n└──└──└──└───┘\n"
        );
        let narrow_area = Rect::new(0, 0, 13, 4);
        let mut narrow = Buffer::empty(narrow_area);
        assert_eq!(draw_row(&mut narrow, narrow_area, &cards), None);
        assert_eq!(text(&narrow).trim(), "");
    }

    #[test]
    fn the_cursor_card_lies_on_top_and_picks_are_raised() {
        let mut cards = faces(&[
            (Rank::Two, Suit::Clubs),
            (Rank::Seven, Suit::Hearts),
            (Rank::King, Suit::Spades),
        ]);
        cards[0].cursor = true;
        cards[2].raised = true;
        let buf_area = Rect::new(0, 0, 11, 5);
        let mut buf = Buffer::empty(buf_area);
        draw_row(&mut buf, buf_area, &cards);
        assert_eq!(
            text(&buf),
            "      ┌───┐\n┏━━━┓─│K♠ │\n┃2♣ ┃♥│ K♠│\n┃ 2♣┃7└───┘\n┗━━━┛──┘   \n"
        );
        assert!(buf[(1, 2)].modifier.contains(Modifier::REVERSED));

        let lit = Face {
            lit: true,
            ..Face::up(Card::new(Rank::Two, Suit::Clubs))
        };
        let area = Rect::new(0, 0, 5, 4);
        let mut buf = Buffer::empty(area);
        draw_row(&mut buf, area, &[lit]);
        assert_eq!(text(&buf), "╔═══╗\n║2♣ ║\n║ 2♣║\n╚═══╝\n");
    }

    #[test]
    fn a_long_hand_takes_two_rows() {
        assert_eq!(hand_rows(18, 116), Some(1));
        assert_eq!(hand_rows(52, 116), Some(2));
        assert_eq!(hand_rows(104, 116), None);
        let cards = faces(&[
            (Rank::Two, Suit::Clubs),
            (Rank::Three, Suit::Clubs),
            (Rank::Four, Suit::Clubs),
        ]);
        let area = Rect::new(0, 0, 10, 10);
        let mut buf = Buffer::empty(area);
        assert!(!draw_hand(&mut buf, area, &cards, 1));
        assert!(draw_hand(&mut buf, area, &cards, 2));
        let drawn = text(&buf);
        assert!(drawn.contains("│2♣ ││3♣ │"), "{drawn}");
        assert!(drawn.contains("│4♣ │"), "{drawn}");
    }

    #[test]
    fn a_pile_is_a_stack_of_backs() {
        let buf_area = Rect::new(0, 0, 7, 4);
        let mut buf = Buffer::empty(buf_area);
        draw_stack(&mut buf, buf_area, 12);
        assert_eq!(text(&buf), "┌┌┌───┐\n│││░░░│\n│││░░░│\n└└└───┘\n");
    }
}
