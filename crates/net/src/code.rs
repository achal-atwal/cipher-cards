//! [`RoomCode`]: the short code every room has (FR-1, FR-2), and [`JoinCode`], which reads
//! either a room code or an [`Invite`] from one text box.
//!
//! A room code is the first 50 bits of the room id as 10 Crockford base32 characters,
//! shown `XXXXX-XXXXX`. It names the room, not where its host is: a LAN joiner finds the
//! host by asking the hosts mDNS finds to describe their rooms, an internet joiner by
//! looking the code up on the DHT (the host announces itself there). Either way the joiner
//! then refuses a host whose genesis id does not start with the code, so showing a joiner
//! the wrong room takes about 2^50 genesis hashes. The code has no checksum: a typo names
//! a room nobody hosts, and the lookup finds nothing.

use std::fmt;
use std::str::FromStr;

use cipher_cards_protocol::RoomId;
use thiserror::Error;

use crate::invite::{symbol, ALPHABET};
use crate::{Invite, InviteError};

/// Characters in a room code (dashes and spaces aside).
pub const ROOM_CODE_CHARS: usize = 10;

/// Bits of the room id a room code carries.
pub const ROOM_CODE_BITS: u32 = 50;

/// The derive-key context of a room code's DHT key.
const DHT_CONTEXT: &str = "cipher-cards v1 room code dht key";

/// Why a room code could not be read.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum RoomCodeError {
    /// A character outside the code's alphabet.
    #[error("room code character {ch:?} at position {at} is not valid")]
    Char {
        /// The character.
        ch: char,
        /// Its position in the text, counting from 0.
        at: usize,
    },
    /// Not 10 characters.
    #[error("a room code has {ROOM_CODE_CHARS} characters (XXXXX-XXXXX)")]
    Length,
}

/// A room's short code: the first [`ROOM_CODE_BITS`] bits of its id
/// ([`Display`](fmt::Display) / [`FromStr`] as `XXXXX-XXXXX`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoomCode(u64);

impl RoomCode {
    /// The code of `room_id`.
    pub fn of(room_id: &RoomId) -> Self {
        let mut head = [0; 8];
        head.copy_from_slice(&room_id.0[..8]);
        RoomCode(u64::from_be_bytes(head) >> (64 - ROOM_CODE_BITS))
    }

    /// Whether `room_id` starts with this code.
    pub fn matches(&self, room_id: &RoomId) -> bool {
        RoomCode::of(room_id) == *self
    }

    /// The code as `XXXXX-XXXXX`.
    pub fn encode(&self) -> String {
        let mut out = String::with_capacity(ROOM_CODE_CHARS + 1);
        for i in 0..ROOM_CODE_CHARS {
            if i == ROOM_CODE_CHARS / 2 {
                out.push('-');
            }
            let shift = 5 * (ROOM_CODE_CHARS - 1 - i);
            out.push(char::from(ALPHABET[((self.0 >> shift) & 31) as usize]));
        }
        out
    }

    /// Reads a room code, ignoring case, spaces and dashes, and reading `O` as `0` and
    /// `I`/`L` as `1`.
    pub fn decode(text: &str) -> Result<Self, RoomCodeError> {
        let text = text.trim();
        let mut value = 0u64;
        let mut chars = 0;
        for (at, ch) in text.char_indices() {
            if ch == '-' || ch.is_whitespace() {
                continue;
            }
            let digit = symbol(ch).ok_or(RoomCodeError::Char { ch, at })?;
            chars += 1;
            if chars > ROOM_CODE_CHARS {
                return Err(RoomCodeError::Length);
            }
            value = (value << 5) | u64::from(digit);
        }
        if chars != ROOM_CODE_CHARS {
            return Err(RoomCodeError::Length);
        }
        Ok(RoomCode(value))
    }

    /// Checks `text` as [`decode`](Self::decode) would, for a code being typed.
    pub fn validate(text: &str) -> Result<(), RoomCodeError> {
        Self::decode(text).map(|_| ())
    }

    /// The key the host announces itself under on the DHT: a BLAKE3 hash of the code with
    /// its own context, so the key says nothing about the code without it.
    pub(crate) fn dht_key(&self) -> Vec<u8> {
        blake3::Hasher::new_derive_key(DHT_CONTEXT)
            .update(&self.0.to_be_bytes())
            .finalize()
            .as_bytes()
            .to_vec()
    }
}

impl From<RoomId> for RoomCode {
    fn from(room_id: RoomId) -> Self {
        RoomCode::of(&room_id)
    }
}

impl fmt::Display for RoomCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

impl FromStr for RoomCode {
    type Err = RoomCodeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::decode(text)
    }
}

/// What a player typed into the Join box: a room code or an invite code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinCode {
    /// A room code, to look up (mDNS, the DHT).
    Room(RoomCode),
    /// An invite code, naming the host's addresses.
    Invite(Invite),
}

/// Why the Join box's text is neither a room code nor an invite.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum JoinCodeError {
    /// Read as a room code (10 characters, or not starting with `CC`).
    #[error(transparent)]
    Room(#[from] RoomCodeError),
    /// Read as an invite code (starting with `CC` and longer than a room code).
    #[error(transparent)]
    Invite(#[from] InviteError),
}

impl JoinCode {
    /// Reads either form: 10 characters (dashes and spaces aside) are a room code;
    /// anything longer starting with `CC` is an invite code (no invite is that short);
    /// anything else is read as a room code and reports why it is not one.
    pub fn parse(text: &str) -> Result<Self, JoinCodeError> {
        let chars = text
            .chars()
            .filter(|c| *c != '-' && !c.is_whitespace())
            .count();
        let invite = text
            .trim_start()
            .get(..2)
            .is_some_and(|p| p.eq_ignore_ascii_case("CC"));
        if chars != ROOM_CODE_CHARS && invite {
            return Ok(JoinCode::Invite(Invite::decode(text)?));
        }
        Ok(JoinCode::Room(RoomCode::decode(text)?))
    }

    /// Checks `text` as [`parse`](Self::parse) would, for a code being typed.
    pub fn validate(text: &str) -> Result<(), JoinCodeError> {
        Self::parse(text).map(|_| ())
    }
}

impl FromStr for JoinCode {
    type Err = JoinCodeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::*;

    fn room(first: u8) -> RoomId {
        let mut id = [0x5a; 32];
        id[0] = first;
        RoomId(id)
    }

    #[test]
    fn a_room_code_is_the_start_of_the_room_id() {
        let id = room(0xab);
        let code = RoomCode::of(&id);
        assert!(code.matches(&id));
        let text = code.encode();
        assert_eq!(text.len(), ROOM_CODE_CHARS + 1);
        assert_eq!(&text[5..6], "-");
        assert_eq!(text.parse::<RoomCode>().unwrap(), code);
        // Bits 0-49 (from the top) are in the code, bit 50 on are not.
        let mut later = id;
        later.0[6] ^= 0x20;
        assert!(code.matches(&later));
        let mut inside = id;
        inside.0[6] ^= 0x40;
        assert!(!code.matches(&inside));
        assert!(!code.matches(&room(0xac)));
    }

    #[test]
    fn the_encoding_is_pinned() {
        let code = RoomCode::of(&RoomId([0xff; 32]));
        assert_eq!(code.encode(), "ZZZZZ-ZZZZZ");
        let code = RoomCode::of(&RoomId([0; 32]));
        assert_eq!(code.encode(), "00000-00000");
        let mut id = [0; 32];
        id[..7].copy_from_slice(&[0x08, 0x86, 0x42, 0x98, 0xe8, 0x4a, 0x80]);
        assert_eq!(RoomCode::of(&RoomId(id)).encode(), "12345-6789A");
    }

    #[test]
    fn case_spacing_and_look_alikes_are_tolerated() {
        let code: RoomCode = "12345-6789A".parse().unwrap();
        for text in ["123456789a", " 12345 6789A ", "I2345-6789a", "l2345-6789A"] {
            assert_eq!(RoomCode::decode(text).unwrap(), code, "{text}");
        }
        assert_eq!(
            RoomCode::decode("0OOOO-00000").unwrap(),
            RoomCode::decode("00000-00000").unwrap()
        );
    }

    #[test]
    fn bad_room_codes_say_why() {
        assert_eq!(RoomCode::decode("12345-6789"), Err(RoomCodeError::Length));
        assert_eq!(RoomCode::decode("12345-6789AB"), Err(RoomCodeError::Length));
        assert_eq!(RoomCode::decode(""), Err(RoomCodeError::Length));
        assert_eq!(
            RoomCode::decode("12345-U789A"),
            Err(RoomCodeError::Char { ch: 'U', at: 6 })
        );
        assert_eq!(
            RoomCode::validate("1234!"),
            Err(RoomCodeError::Char { ch: '!', at: 4 })
        );
    }

    #[test]
    fn the_dht_key_depends_on_the_code_only() {
        let a = RoomCode::of(&room(1));
        let b = RoomCode::of(&room(2));
        assert_eq!(a.dht_key(), RoomCode::of(&room(1)).dht_key());
        assert_ne!(a.dht_key(), b.dht_key());
        assert_eq!(a.dht_key().len(), 32);
    }

    #[test]
    fn the_join_box_reads_either_form() {
        let code = RoomCode::of(&room(7));
        assert_eq!(
            JoinCode::parse(&code.encode()).unwrap(),
            JoinCode::Room(code)
        );
        let first: SocketAddr = "192.168.1.20:4100".parse().unwrap();
        let invite = Invite::new(room(7), first).unwrap();
        assert_eq!(
            JoinCode::parse(&invite.encode()).unwrap(),
            JoinCode::Invite(invite.clone())
        );
        assert_eq!(
            JoinCode::parse(&invite.encode().to_lowercase()).unwrap(),
            JoinCode::Invite(invite)
        );
        // A room code may start with CC.
        let cc = RoomCode::decode("CC123-45678").unwrap();
        assert_eq!(JoinCode::parse("cc123 45678").unwrap(), JoinCode::Room(cc));
        // Each form reports its own errors.
        assert!(matches!(
            JoinCode::parse("CC1-ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ"),
            Err(JoinCodeError::Invite(_))
        ));
        assert_eq!(
            JoinCode::parse("12345"),
            Err(JoinCodeError::Room(RoomCodeError::Length))
        );
        assert_eq!(
            JoinCode::validate("12345-6789U"),
            Err(JoinCodeError::Room(RoomCodeError::Char { ch: 'U', at: 10 }))
        );
    }
}
