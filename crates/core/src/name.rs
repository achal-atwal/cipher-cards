//! Display names (FR-3): what a player is called for one room, chosen when it joins.

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Punctuation allowed in a [`DisplayName`] besides letters, digits and single spaces.
/// Parentheses are left out so no name can pose as a numbered one ("Achal (2)").
pub const NAME_PUNCTUATION: &str = ".,'-_!?&";

/// Why a string is not a valid [`DisplayName`].
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum NameError {
    /// Nothing is left after trimming.
    #[error("a display name cannot be empty")]
    Empty,
    /// Longer than [`DisplayName::MAX_CHARS`] after trimming.
    #[error("a display name has at most {max} characters, not {len}")]
    TooLong {
        /// Characters after trimming.
        len: usize,
        /// [`DisplayName::MAX_CHARS`].
        max: usize,
    },
    /// A character other than an ASCII letter or digit, a space or [`NAME_PUNCTUATION`].
    #[error("{0:?} is not allowed in a display name")]
    Char(char),
    /// Decoded text that is not in its normal form (trimmed, single inner spaces).
    #[error("a display name must be trimmed, with single spaces")]
    NotNormal,
}

/// A player's display name for one room: 1 to [`MAX_CHARS`](Self::MAX_CHARS) characters,
/// ASCII letters and digits, single inner spaces and [`NAME_PUNCTUATION`]; no emoji or
/// control characters.
///
/// [`new`](Self::new) trims the input and collapses runs of spaces; decoding accepts only
/// that normal form, so every peer sees the same bytes. ASCII only keeps the check identical
/// on every build (no Unicode tables), rules out look-alike letters from other scripts, and
/// keeps one character one terminal cell.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DisplayName(String);

impl DisplayName {
    /// Longest name, in characters, after trimming.
    pub const MAX_CHARS: usize = 20;

    /// Trims `raw`, collapses runs of spaces to one and checks the result.
    pub fn new(raw: &str) -> Result<Self, NameError> {
        let mut name = String::with_capacity(raw.len());
        for word in raw.trim().split(' ').filter(|w| !w.is_empty()) {
            if !name.is_empty() {
                name.push(' ');
            }
            name.push_str(word);
        }
        if let Some(c) = name
            .chars()
            .find(|&c| !(c.is_ascii_alphanumeric() || c == ' ' || NAME_PUNCTUATION.contains(c)))
        {
            return Err(NameError::Char(c));
        }
        match name.len() {
            0 => Err(NameError::Empty),
            len if len > Self::MAX_CHARS => Err(NameError::TooLong {
                len,
                max: Self::MAX_CHARS,
            }),
            _ => Ok(DisplayName(name)),
        }
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether two names count as the same for numbering: equal ignoring ASCII case.
    pub fn same_as(&self, other: &DisplayName) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl TryFrom<String> for DisplayName {
    type Error = NameError;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        let name = DisplayName::new(&raw)?;
        if name.0 == raw {
            Ok(name)
        } else {
            Err(NameError::NotNormal)
        }
    }
}

impl From<DisplayName> for String {
    fn from(name: DisplayName) -> Self {
        name.0
    }
}

impl fmt::Display for DisplayName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for DisplayName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

/// The name a seat is shown under: its chosen [`DisplayName`] and a number that tells
/// equal names apart. The room fixes the number when the seat joins (the lowest one no
/// other named seat holds for the same name), so a seat's shown name never changes while
/// it keeps the seat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SeatName {
    name: DisplayName,
    number: u8,
}

impl SeatName {
    /// The name the player chose.
    pub fn name(&self) -> &DisplayName {
        &self.name
    }

    /// 1 for the first seat with this name, then 2, 3, …
    pub fn number(&self) -> u8 {
        self.number
    }

    /// A shown name as encoded in a room's canonical bytes.
    pub(crate) fn restored(name: DisplayName, number: u8) -> SeatName {
        SeatName { name, number }
    }

    /// `name`, numbered against `taken`, the names other seats are shown under.
    pub(crate) fn numbered<'a>(
        name: DisplayName,
        taken: impl Iterator<Item = &'a SeatName> + Clone,
    ) -> SeatName {
        let number = (1..=u8::MAX)
            .find(|&n| {
                !taken
                    .clone()
                    .any(|t| t.number == n && t.name.same_as(&name))
            })
            .unwrap_or(u8::MAX);
        SeatName { name, number }
    }
}

/// "Achal", or "Achal (2)" for the second seat named Achal.
impl fmt::Display for SeatName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.number <= 1 {
            write!(f, "{}", self.name)
        } else {
            write!(f, "{} ({})", self.name, self.number)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_trimmed_and_spaces_collapsed() {
        let name = DisplayName::new("  Achal   K  ").unwrap();
        assert_eq!(name.as_str(), "Achal K");
        assert_eq!(
            DisplayName::new("O'Neil-Smith, Jr.").unwrap().as_str(),
            "O'Neil-Smith, Jr."
        );
        assert_eq!(DisplayName::new("a").unwrap().as_str(), "a");
    }

    #[test]
    fn length_counts_after_trimming() {
        let twenty = "abcdefghij0123456789";
        assert!(DisplayName::new(&format!("   {twenty}   ")).is_ok());
        assert_eq!(
            DisplayName::new(&format!("{twenty}x")),
            Err(NameError::TooLong { len: 21, max: 20 })
        );
        assert_eq!(DisplayName::new(""), Err(NameError::Empty));
        assert_eq!(DisplayName::new("    "), Err(NameError::Empty));
    }

    #[test]
    fn only_ascii_letters_digits_spaces_and_basic_punctuation() {
        for bad in [
            "A\tB",
            "A\nB",
            "Ach\u{7}al",
            "Achal 🙂",
            "José",
            "Аchal",
            "A (2)",
            "a/b",
            "a<b",
        ] {
            assert!(
                matches!(DisplayName::new(bad), Err(NameError::Char(_))),
                "{bad:?}"
            );
        }
        for punct in NAME_PUNCTUATION.chars() {
            assert!(DisplayName::new(&format!("a{punct}b")).is_ok(), "{punct}");
        }
    }

    #[test]
    fn decoding_accepts_only_the_normal_form() {
        let name = DisplayName::new("Achal K").unwrap();
        let bytes = postcard::to_allocvec(&name).unwrap();
        assert_eq!(postcard::from_bytes::<DisplayName>(&bytes), Ok(name));
        for raw in [" Achal", "Achal ", "Achal  K", "", "Achal\u{0}"] {
            let bytes = postcard::to_allocvec(raw).unwrap();
            assert!(
                postcard::from_bytes::<DisplayName>(&bytes).is_err(),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn equal_names_get_the_lowest_free_number() {
        let name = |s| DisplayName::new(s).unwrap();
        let first = SeatName::numbered(name("Achal"), [].iter());
        assert_eq!(first.to_string(), "Achal");
        let second = SeatName::numbered(name("achal"), [first.clone()].iter());
        assert_eq!(
            (second.number(), second.to_string()),
            (2, "achal (2)".into())
        );
        let other = SeatName::numbered(name("Bea"), [first.clone(), second.clone()].iter());
        assert_eq!(other.number(), 1);
        // With the first gone, a newcomer takes number 1 again; the second keeps its 2.
        let third = SeatName::numbered(name("ACHAL"), [second.clone(), other].iter());
        assert_eq!(third.to_string(), "ACHAL");
    }
}
