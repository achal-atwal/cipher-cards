//! Clickable links with the OSC 8 terminal escape.
//!
//! Ratatui measures every character of a cell's symbol as visible width, so an escape
//! sequence inside the buffer would shift and clip the screen. The buffer therefore holds
//! only the plain URL (always readable, the fallback where links are not clickable), and
//! the view reports where it drew each URL as a [`Link`]. After each frame, [`emit`]
//! prints the same text again at those cells, wrapped in OSC 8, so terminals that support
//! it make it clickable and others show the same characters.

use std::io::{self, Write};

use ratatui::crossterm::cursor::MoveTo;
use ratatui::crossterm::queue;
use ratatui::crossterm::style::{Attribute, SetAttribute};
use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::Line;

/// Text drawn at a cell position that links to `url`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Column of the first character.
    pub x: u16,
    /// Row.
    pub y: u16,
    /// The characters drawn there: all or part of the URL, one cell each.
    pub text: String,
    /// Where the link goes.
    pub url: String,
}

/// A URL that can go into an escape sequence as is: `http(s)://` and printable ASCII only,
/// so it cannot end the sequence early or inject another one, and each character takes
/// one cell.
pub fn is_safe(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && url.bytes().all(|b| b.is_ascii_graphic())
}

/// `text` as an OSC 8 hyperlink to `url` (with the string terminator `ESC \`).
pub fn osc8(url: &str, text: &str) -> String {
    format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\")
}

/// Prints each link's text over the cells it was drawn in, as an underlined OSC 8 link.
/// Unsafe URLs (see [`is_safe`]) are skipped.
pub fn emit(out: &mut impl Write, links: &[Link]) -> io::Result<()> {
    for link in links.iter().filter(|l| is_safe(&l.url)) {
        queue!(
            out,
            MoveTo(link.x, link.y),
            SetAttribute(Attribute::Underlined)
        )?;
        out.write_all(osc8(&link.url, &link.text).as_bytes())?;
        queue!(out, SetAttribute(Attribute::NoUnderline))?;
    }
    out.flush()
}

/// Whether to print links for this `TERM`: not for `dumb` terminals or the Linux console,
/// which may show the escape as text.
pub fn supported(term: Option<&str>) -> bool {
    !matches!(term, Some("dumb" | "linux"))
}

/// The URL split into rows of at most `width` cells; a URL that is not [`is_safe`] comes
/// back whole, for the caller to wrap.
pub fn url_rows(url: &str, width: u16) -> Vec<String> {
    if !is_safe(url) {
        return vec![url.to_owned()];
    }
    let width = usize::from(width.max(1));
    url.as_bytes()
        .chunks(width)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect()
}

/// Rows of text, some of them links, drawn one per terminal row so their positions are
/// known exactly.
#[derive(Clone, Debug, Default)]
pub struct Rows {
    rows: Vec<(Line<'static>, Option<String>)>,
}

impl Rows {
    /// Adds a plain row.
    pub fn text(&mut self, line: Line<'static>) {
        self.rows.push((line, None));
    }

    /// Adds `text` word-wrapped to `width` cells, each row styled with `style`.
    pub fn wrapped(&mut self, text: &str, width: u16, indent: &str, style: Style) {
        for row in wrap(text, usize::from(width).saturating_sub(indent.len()).max(1)) {
            self.text(Line::styled(format!("{indent}{row}"), style));
        }
    }

    /// Adds the URL, split over as many rows as it needs, each a link. A URL that is not
    /// [`is_safe`] is shown wrapped, without links.
    pub fn url(&mut self, url: &str, width: u16, indent: &str) {
        if !is_safe(url) {
            return self.wrapped(url, width, indent, Style::new());
        }
        let usable = width.saturating_sub(u16::try_from(indent.len()).unwrap_or(u16::MAX));
        for row in url_rows(url, usable) {
            let line = Line::from(vec![indent.to_owned().into(), row.underlined()]);
            self.rows.push((line, Some(url.to_owned())));
        }
    }

    /// The number of rows.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// No rows yet.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The rows from `skip` on that fit in `area`, with the links among them placed in it.
    pub fn place(&self, area: Rect, skip: usize) -> (Vec<Line<'static>>, Vec<Link>) {
        let mut lines = Vec::new();
        let mut links = Vec::new();
        for (row, (line, url)) in self
            .rows
            .iter()
            .skip(skip)
            .take(usize::from(area.height))
            .enumerate()
        {
            lines.push(line.clone());
            let (Some(url), Some(text)) = (url, line.spans.last()) else {
                continue;
            };
            let indent: usize = line.spans.iter().rev().skip(1).map(|s| s.width()).sum();
            let text = text.content.to_string();
            let (Ok(indent), Ok(row)) = (u16::try_from(indent), u16::try_from(row)) else {
                continue;
            };
            let room = usize::from(area.width.saturating_sub(indent));
            if room == 0 {
                continue;
            }
            links.push(Link {
                x: area.x + indent,
                y: area.y + row,
                text: text.chars().take(room).collect(),
                url: url.clone(),
            });
        }
        (lines, links)
    }
}

/// Splits `text` at spaces into rows of at most `width` characters (longer words are cut).
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        while word.len() > width {
            if !row.is_empty() {
                rows.push(std::mem::take(&mut row));
            }
            rows.push(word.drain(..width).collect());
        }
        let word: String = word.into_iter().collect();
        if word.is_empty() {
            continue;
        }
        let needed = row.chars().count() + usize::from(!row.is_empty()) + word.chars().count();
        if needed > width && !row.is_empty() {
            rows.push(std::mem::take(&mut row));
        }
        if !row.is_empty() {
            row.push(' ');
        }
        row.push_str(&word);
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_web_urls_are_linked() {
        assert!(is_safe("https://www.pagat.com/fishing/seep.html"));
        assert!(is_safe("https://en.wikipedia.org/wiki/Cheat_(game)"));
        assert!(!is_safe("ftp://example.com"));
        assert!(!is_safe("https://example.com/\x1b]8;;evil\x1b\\"));
        assert!(!is_safe("https://example.com/a b"));
        assert!(!is_safe("https://exämple.com"));
    }

    #[test]
    fn emit_wraps_the_drawn_text_in_osc8() {
        let links = [
            Link {
                x: 3,
                y: 1,
                text: "https://a.example/x".into(),
                url: "https://a.example/x".into(),
            },
            Link {
                x: 0,
                y: 2,
                text: "bad".into(),
                url: "https://bad\x07".into(),
            },
        ];
        let mut out = Vec::new();
        emit(&mut out, &links).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(
            out,
            "\x1b[2;4H\x1b[4m\x1b]8;;https://a.example/x\x1b\\https://a.example/x\x1b]8;;\x1b\\\x1b[24m"
        );
    }

    #[test]
    fn terms_without_links() {
        assert!(supported(None));
        assert!(supported(Some("xterm-256color")));
        assert!(!supported(Some("dumb")));
        assert!(!supported(Some("linux")));
    }

    #[test]
    fn long_urls_split_into_linked_rows() {
        let url = "https://www.pagat.com/fishing/seep.html";
        assert_eq!(url_rows(url, 100), [url]);
        let rows = url_rows(url, 16);
        assert_eq!(rows.concat(), url);
        assert!(rows.iter().all(|r| r.len() <= 16));
        let mut table = Rows::default();
        table.text(Line::from("pagat.com: Seep"));
        table.url(url, 20, "  ");
        assert_eq!(table.len(), 4);
        let (lines, links) = table.place(Rect::new(5, 10, 20, 3), 0);
        assert_eq!(lines.len(), 3);
        assert_eq!(
            links,
            [
                Link {
                    x: 7,
                    y: 11,
                    text: "https://www.pagat.".into(),
                    url: url.into(),
                },
                Link {
                    x: 7,
                    y: 12,
                    text: "com/fishing/seep.h".into(),
                    url: url.into(),
                },
            ]
        );
        let (_, links) = table.place(Rect::new(0, 0, 20, 5), 3);
        assert_eq!(links[0].text, "tml");
        assert_eq!(links[0].y, 0);
    }

    #[test]
    fn words_wrap_at_spaces() {
        assert_eq!(
            wrap("the quick brown fox jumps", 10),
            ["the quick", "brown fox", "jumps"]
        );
        assert_eq!(wrap("abcdefghijkl x", 5), ["abcde", "fghij", "kl x"]);
        assert!(wrap("", 5).is_empty());
    }
}
