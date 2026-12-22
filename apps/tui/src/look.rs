//! How the screen may look on this terminal: colours or not, Unicode or plain ASCII.
//!
//! Screens are drawn as usual (box-drawn cards and panels, suit symbols, red suits), and
//! [`Look::apply`] then rewrites the finished frame: without colour every cell keeps its
//! bold, dim and reversed marks but loses its colours; in ASCII every character becomes one
//! of the same width (`┌` to `+`, `┏━┓` to `#=#`, `♥` to `H`, anything else outside ASCII to
//! `?`), so the
//! layout stays the same.

use ratatui::buffer::Buffer;
use ratatui::style::Color;

/// The terminal's abilities the app draws for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// Draw in colour.
    pub color: bool,
    /// Draw only ASCII characters.
    pub ascii: bool,
}

impl Default for Look {
    fn default() -> Self {
        Look {
            color: true,
            ascii: false,
        }
    }
}

impl Look {
    /// The look for a terminal named `term` (`TERM`), with `no_color` the value of
    /// `NO_COLOR` (any non-empty value turns colour off, as no-color.org asks), and the
    /// user's `--no-color` and `--ascii` flags. `TERM=dumb` gets neither colour nor Unicode.
    pub fn detect(term: Option<&str>, no_color: Option<&str>, flags: Look) -> Look {
        let dumb = term == Some("dumb");
        Look {
            color: flags.color && !dumb && no_color.is_none_or(str::is_empty),
            ascii: flags.ascii || dumb,
        }
    }

    /// Rewrites a drawn frame for this look.
    pub fn apply(&self, buf: &mut Buffer) {
        if self.color && !self.ascii {
            return;
        }
        for cell in buf.content.iter_mut() {
            if !self.color {
                cell.fg = Color::Reset;
                cell.bg = Color::Reset;
            }
            if self.ascii {
                let symbol = cell.symbol();
                if !symbol.is_ascii() {
                    let plain: String = symbol.chars().map(ascii).collect();
                    cell.set_symbol(&plain);
                }
            }
        }
    }
}

/// One ASCII character for `c`, as wide as it.
pub fn ascii(c: char) -> char {
    match c {
        '─' | '╌' | '┄' => '-',
        '│' | '║' | '╎' | '┆' => '|',
        '┌' | '┐' | '└' | '┘' | '├' | '┤' | '┬' | '┴' | '┼' | '╭' | '╮' | '╯' | '╰' | '╔' | '╗'
        | '╚' | '╝' => '+',
        // Heavy and double lines (the cursor's card, marked cards) stay told apart.
        '━' | '═' => '=',
        '┏' | '┓' | '┗' | '┛' | '┃' => '#',
        '♠' => 'S',
        '♥' => 'H',
        '♦' => 'D',
        '♣' => 'C',
        '░' | '▒' | '▓' | '█' => '#',
        '▶' | '►' => '>',
        '◀' | '◄' => '<',
        '▲' => '^',
        '▼' => 'v',
        '·' | '•' => '*',
        c if c.is_ascii() => c,
        _ => '?',
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;
    use ratatui::style::{Modifier, Style};

    #[test]
    fn the_terminal_and_the_flags_pick_the_look() {
        let full = Look::default();
        assert_eq!(Look::detect(Some("xterm-256color"), None, full), full);
        assert_eq!(
            Look::detect(Some("xterm"), Some("1"), full),
            Look {
                color: false,
                ascii: false
            }
        );
        // An empty NO_COLOR does not count.
        assert_eq!(Look::detect(None, Some(""), full), full);
        assert_eq!(
            Look::detect(Some("dumb"), None, full),
            Look {
                color: false,
                ascii: true
            }
        );
        let flags = Look {
            color: false,
            ascii: true,
        };
        assert_eq!(Look::detect(Some("xterm"), None, flags), flags);
    }

    #[test]
    fn a_frame_loses_its_colours_or_its_unicode() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 1));
        buf.set_string(
            0,
            0,
            "┌10♥é",
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        );
        let mut plain = buf.clone();
        Look {
            color: false,
            ascii: false,
        }
        .apply(&mut plain);
        assert_eq!(plain[(3, 0)].symbol(), "♥");
        assert_eq!(plain[(3, 0)].fg, Color::Reset);
        assert!(plain[(3, 0)].modifier.contains(Modifier::BOLD));

        Look {
            color: true,
            ascii: true,
        }
        .apply(&mut buf);
        let text: String = (0..5).map(|x| buf[(x, 0)].symbol().to_owned()).collect();
        assert_eq!(text, "+10H?");
        assert_eq!(buf[(3, 0)].fg, Color::Red);
    }
}
