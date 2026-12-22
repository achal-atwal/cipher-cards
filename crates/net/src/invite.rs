//! [`Invite`]: a short copy-paste invite code (FR-2 fallback) naming a room and where its
//! host listens, for joining without discovery.
//!
//! Text form, version 1: `CC1-` then Crockford base32 of
//! `flags (1 byte) | room id prefix (10 bytes) | address | second address? | checksum (2)`.
//! An address is an IPv4 address and port (6 bytes) or an IPv6 address and port (18
//! bytes), ports big-endian; QUIC and TCP share the port, so one address names both. Flag
//! bits: 0, the first address is IPv6; 1, also try `127.0.0.1` at the first address's port
//! (same-device play); 2, a second address follows; 3, the second address is IPv6; bits
//! 4–7 are zero. The checksum is the first 2 bytes of BLAKE3 (own key-derivation context)
//! of everything before it. Decoding ignores case, spaces, line breaks and dashes, and
//! reads `O` as `0` and `I`/`L` as `1`, so a code survives wrapping and retyping; any other
//! typo fails the checksum or the structure (a random change passes the checksum with
//! odds of 1 in 2^16). An invite to one IPv4 address is 35 characters.
//!
//! The code carries the first [`ROOM_PREFIX_BYTES`] bytes of the room id, not all 32: the
//! joiner learns the full id from the host's genesis and refuses a genesis whose id does
//! not start with the prefix.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;

use cipher_cards_protocol::RoomId;
use libp2p::core::multiaddr::Protocol;
use libp2p::Multiaddr;
use thiserror::Error;

use crate::manual_addrs;

/// Start of an invite code: `CC`, the version (1), a dash.
pub const INVITE_PREFIX: &str = "CC1-";

/// Bytes of the room id an invite carries.
pub const ROOM_PREFIX_BYTES: usize = 10;

const VERSION: char = '1';
const CHECKSUM_CONTEXT: &str = "cipher-cards v1 invite code";
const CHECKSUM_BYTES: usize = 2;
pub(crate) const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const V6_BYTES: usize = 16 + 2;
/// Longest payload: flags, the prefix, two IPv6 addresses, the checksum.
const MAX_BYTES: usize = 1 + ROOM_PREFIX_BYTES + 2 * V6_BYTES + CHECKSUM_BYTES;

const FIRST_V6: u8 = 1;
const LOOPBACK: u8 = 1 << 1;
const SECOND: u8 = 1 << 2;
const SECOND_V6: u8 = 1 << 3;
const KNOWN_FLAGS: u8 = FIRST_V6 | LOOPBACK | SECOND | SECOND_V6;

/// Why an invite code could not be made or read.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum InviteError {
    /// The text does not start with `CC` and a version.
    #[error("not an invite code: it should start with {INVITE_PREFIX}")]
    Prefix,
    /// `CC` and a digit other than this build's version: an unknown version.
    #[error("unknown invite code version {0} (invite codes start with {INVITE_PREFIX})")]
    Version(char),
    /// A character outside the code's alphabet.
    #[error("invite code character {ch:?} at position {at} is not valid")]
    Char {
        /// The character.
        ch: char,
        /// Its position in the text, counting from 0.
        at: usize,
    },
    /// Too short, too long, or cut off mid-character.
    #[error("the invite code is incomplete or too long")]
    Length,
    /// The checksum does not match: a typo, or a code cut short.
    #[error("the invite code has a typo (its checksum does not match)")]
    Checksum,
    /// The checksum matches but the contents are not a valid invite.
    #[error("the invite code is malformed: {0}")]
    Malformed(&'static str),
    /// The node does not know its room yet (a joiner before its log fetch).
    #[error("the room is not known yet")]
    NoRoom,
    /// The host has no address an invite can name (an IP address and a port).
    #[error("the host has no IP address and port to put in an invite")]
    NoAddress,
    /// An address without a specific IP (`0.0.0.0`) or port (0).
    #[error("{0} is not an address to dial (it needs a specific IP and port)")]
    BadAddress(SocketAddr),
}

/// The first [`ROOM_PREFIX_BYTES`] bytes of a room id, as an invite carries them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoomPrefix(pub [u8; ROOM_PREFIX_BYTES]);

impl RoomPrefix {
    /// The prefix of `room_id`.
    pub fn of(room_id: &RoomId) -> Self {
        let mut prefix = [0; ROOM_PREFIX_BYTES];
        prefix.copy_from_slice(&room_id.0[..ROOM_PREFIX_BYTES]);
        RoomPrefix(prefix)
    }

    /// Whether `room_id` starts with this prefix.
    pub fn matches(&self, room_id: &RoomId) -> bool {
        room_id.0.starts_with(&self.0)
    }
}

impl From<RoomId> for RoomPrefix {
    fn from(room_id: RoomId) -> Self {
        RoomPrefix::of(&room_id)
    }
}

impl fmt::Display for RoomPrefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// A room (by its id's prefix) and one or two addresses its host listens on over QUIC
/// and TCP, as an invite code ([`Display`](fmt::Display) / [`FromStr`]).
/// [`Node::join_invite`](crate::Node::join_invite) dials [`addrs`](Self::addrs) in order
/// and refuses a host whose room id does not start with the prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    room: RoomPrefix,
    first: SocketAddr,
    second: Option<SocketAddr>,
    loopback: bool,
}

impl Invite {
    /// An invite to `room` (a [`RoomId`] or its [`RoomPrefix`]) at `first`.
    pub fn new(room: impl Into<RoomPrefix>, first: SocketAddr) -> Result<Self, InviteError> {
        Ok(Invite {
            room: room.into(),
            first: dialable(first)?,
            second: None,
            loopback: false,
        })
    }

    /// The same invite with `second` as its second address, tried after the first (for a
    /// host on more than one network).
    pub fn with_second(mut self, second: SocketAddr) -> Result<Self, InviteError> {
        self.second = Some(dialable(second)?);
        Ok(self)
    }

    /// The same invite telling the joiner whether to also try `127.0.0.1` at the first
    /// address's port, last (so a player on the host's own device gets in).
    pub fn with_loopback(mut self, also: bool) -> Self {
        self.loopback = also;
        self
    }

    /// An invite to `room_id` from a host's listen addresses: the first of
    /// [`host_addrs`](Self::host_addrs) (`preferred`, normally the default-route address,
    /// comes first), with the loopback flag set if the host also listens on `127.0.0.1` at
    /// that port.
    pub fn for_host(
        room_id: RoomId,
        listening: &[Multiaddr],
        preferred: Option<IpAddr>,
    ) -> Result<Self, InviteError> {
        let addrs = Self::host_addrs(listening, preferred);
        let first = *addrs.first().ok_or(InviteError::NoAddress)?;
        let loopback = !first.ip().is_loopback()
            && sockets(listening)
                .any(|a| a == SocketAddr::from((Ipv4Addr::LOCALHOST, first.port())));
        Ok(Invite::new(room_id, first)?.with_loopback(loopback))
    }

    /// [`for_host`](Self::for_host) plus a second address: the next of
    /// [`host_addrs`](Self::host_addrs) on another IP, if the host has one.
    pub fn for_host_with_second(
        room_id: RoomId,
        listening: &[Multiaddr],
        preferred: Option<IpAddr>,
    ) -> Result<Self, InviteError> {
        let invite = Self::for_host(room_id, listening, preferred)?;
        let first = invite.first;
        match Self::host_addrs(listening, preferred)
            .into_iter()
            .find(|a| a.ip() != first.ip())
        {
            Some(second) => invite.with_second(second),
            None => Ok(invite),
        }
    }

    /// The `IP:port`s a host can be invited at, best first: `preferred` if listed, then
    /// private LAN ranges (`192.168/16`, `10/8`, then `172.16/12`), other IPv4, IPv6, and
    /// last the usual Docker bridge (`172.17/16`). Unspecified addresses, port 0 and IPv6
    /// link-local addresses (they need a zone) are dropped, and loopback ones too unless
    /// nothing else is left. QUIC and TCP on one `IP:port` count once.
    pub fn host_addrs(listening: &[Multiaddr], preferred: Option<IpAddr>) -> Vec<SocketAddr> {
        let mut addrs: Vec<SocketAddr> = Vec::new();
        for addr in sockets(listening) {
            let ip = addr.ip();
            let link_local = matches!(ip, IpAddr::V6(v6) if v6.segments()[0] & 0xffc0 == 0xfe80);
            if ip.is_unspecified() || addr.port() == 0 || link_local || addrs.contains(&addr) {
                continue;
            }
            addrs.push(addr);
        }
        if addrs.iter().any(|a| !a.ip().is_loopback()) {
            addrs.retain(|a| !a.ip().is_loopback());
        }
        addrs.sort_by_key(|a| (Some(a.ip()) != preferred, rank(a.ip())));
        addrs
    }

    /// The room id's prefix.
    pub fn room_prefix(&self) -> RoomPrefix {
        self.room
    }

    /// The first address.
    pub fn first(&self) -> SocketAddr {
        self.first
    }

    /// The second address, if any.
    pub fn second(&self) -> Option<SocketAddr> {
        self.second
    }

    /// Whether the joiner also tries `127.0.0.1` at the first address's port.
    pub fn also_loopback(&self) -> bool {
        self.loopback
    }

    /// The addresses to dial, in order: each of the first, the second and (with the flag)
    /// `127.0.0.1` at the first's port, over QUIC then TCP
    /// ([`manual_addrs`](crate::manual_addrs)).
    pub fn addrs(&self) -> Vec<Multiaddr> {
        let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, self.first.port()));
        let mut sockets = vec![self.first];
        sockets.extend(self.second);
        if self.loopback {
            sockets.push(loopback);
        }
        let mut addrs: Vec<Multiaddr> = Vec::new();
        for addr in sockets.into_iter().flat_map(manual_addrs) {
            if !addrs.contains(&addr) {
                addrs.push(addr);
            }
        }
        addrs
    }

    /// The invite code text.
    pub fn encode(&self) -> String {
        let mut bytes = Vec::with_capacity(MAX_BYTES);
        let mut flags = 0;
        if self.first.is_ipv6() {
            flags |= FIRST_V6;
        }
        if self.loopback {
            flags |= LOOPBACK;
        }
        if let Some(second) = self.second {
            flags |= SECOND;
            if second.is_ipv6() {
                flags |= SECOND_V6;
            }
        }
        bytes.push(flags);
        bytes.extend_from_slice(&self.room.0);
        pack(&mut bytes, self.first);
        if let Some(second) = self.second {
            pack(&mut bytes, second);
        }
        let sum = checksum(&bytes);
        bytes.extend_from_slice(&sum);
        let mut text = String::from(INVITE_PREFIX);
        text.push_str(&base32_encode(&bytes));
        text
    }

    /// Reads an invite code (see the module docs for what is tolerated).
    pub fn decode(text: &str) -> Result<Self, InviteError> {
        let text = text.trim();
        let mut chars = text.char_indices();
        let prefix: String = chars.by_ref().take(2).map(|(_, c)| c).collect();
        if !prefix.eq_ignore_ascii_case("CC") {
            return Err(InviteError::Prefix);
        }
        match chars.next() {
            Some((_, VERSION)) => {}
            Some((_, v)) if v.is_ascii_digit() => return Err(InviteError::Version(v)),
            _ => return Err(InviteError::Prefix),
        }
        let body = chars.as_str();
        let bytes = base32_decode(body, text.len() - body.len())?;
        let Some(split) = bytes.len().checked_sub(CHECKSUM_BYTES) else {
            return Err(InviteError::Length);
        };
        let (payload, sum) = bytes.split_at(split);
        if checksum(payload) != sum {
            return Err(InviteError::Checksum);
        }
        Self::parse(payload)
    }

    /// Checks an invite code without keeping it: [`decode`](Self::decode)'s errors.
    pub fn validate(text: &str) -> Result<(), InviteError> {
        Self::decode(text).map(|_| ())
    }

    fn parse(payload: &[u8]) -> Result<Self, InviteError> {
        let (&flags, rest) = payload
            .split_first()
            .ok_or(InviteError::Malformed("no flags"))?;
        if flags & !KNOWN_FLAGS != 0 {
            return Err(InviteError::Malformed("unknown flags"));
        }
        if flags & SECOND == 0 && flags & SECOND_V6 != 0 {
            return Err(InviteError::Malformed(
                "a flag for a missing second address",
            ));
        }
        let (room, rest) = rest
            .split_first_chunk::<ROOM_PREFIX_BYTES>()
            .ok_or(InviteError::Malformed("no room id"))?;
        let (first, rest) = unpack(rest, flags & FIRST_V6 != 0)?;
        let (second, rest) = if flags & SECOND != 0 {
            let (second, rest) = unpack(rest, flags & SECOND_V6 != 0)?;
            (Some(second), rest)
        } else {
            (None, rest)
        };
        if !rest.is_empty() {
            return Err(InviteError::Malformed("trailing bytes"));
        }
        let malformed = |_| InviteError::Malformed("an address has no IP or port");
        let mut invite = Invite::new(RoomPrefix(*room), first)
            .map_err(malformed)?
            .with_loopback(flags & LOOPBACK != 0);
        if let Some(second) = second {
            invite = invite.with_second(second).map_err(malformed)?;
        }
        Ok(invite)
    }
}

impl fmt::Display for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

impl FromStr for Invite {
    type Err = InviteError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Invite::decode(text)
    }
}

fn dialable(addr: SocketAddr) -> Result<SocketAddr, InviteError> {
    if addr.ip().is_unspecified() || addr.port() == 0 {
        return Err(InviteError::BadAddress(addr));
    }
    Ok(addr)
}

/// The `IP:port` of each IP address with a TCP or UDP port.
fn sockets(listening: &[Multiaddr]) -> impl Iterator<Item = SocketAddr> + '_ {
    listening.iter().filter_map(|addr| {
        let mut ip = None;
        let mut port = None;
        for p in addr.iter() {
            match p {
                Protocol::Ip4(v4) => ip = Some(IpAddr::V4(v4)),
                Protocol::Ip6(v6) => ip = Some(IpAddr::V6(v6)),
                Protocol::Tcp(n) | Protocol::Udp(n) => port = port.or(Some(n)),
                _ => {}
            }
        }
        Some(SocketAddr::new(ip?, port?))
    })
}

/// Lower is a likelier LAN address.
fn rank(ip: IpAddr) -> u8 {
    match ip {
        IpAddr::V4(v4) => match v4.octets() {
            [192, 168, ..] | [10, ..] => 0,
            [172, 17, ..] => 5,
            [172, b, ..] if (16..32).contains(&b) => 1,
            _ if v4.is_link_local() => 4,
            _ if v4.is_loopback() => 6,
            _ => 2,
        },
        IpAddr::V6(v6) if v6.is_loopback() => 6,
        IpAddr::V6(_) => 3,
    }
}

fn pack(bytes: &mut Vec<u8>, addr: SocketAddr) {
    match addr.ip() {
        IpAddr::V4(v4) => bytes.extend_from_slice(&v4.octets()),
        IpAddr::V6(v6) => bytes.extend_from_slice(&v6.octets()),
    }
    bytes.extend_from_slice(&addr.port().to_be_bytes());
}

fn unpack(bytes: &[u8], v6: bool) -> Result<(SocketAddr, &[u8]), InviteError> {
    let cut = InviteError::Malformed("an address is cut off");
    let (ip, rest) = if v6 {
        let (ip, rest) = bytes.split_first_chunk::<16>().ok_or(cut.clone())?;
        (IpAddr::V6(Ipv6Addr::from(*ip)), rest)
    } else {
        let (ip, rest) = bytes.split_first_chunk::<4>().ok_or(cut.clone())?;
        (IpAddr::V4(Ipv4Addr::from(*ip)), rest)
    };
    let (port, rest) = rest.split_first_chunk::<2>().ok_or(cut)?;
    Ok((SocketAddr::new(ip, u16::from_be_bytes(*port)), rest))
}

fn checksum(payload: &[u8]) -> [u8; CHECKSUM_BYTES] {
    let hash = blake3::Hasher::new_derive_key(CHECKSUM_CONTEXT)
        .update(payload)
        .finalize();
    let mut sum = [0; CHECKSUM_BYTES];
    sum.copy_from_slice(&hash.as_bytes()[..CHECKSUM_BYTES]);
    sum
}

fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let (mut acc, mut bits) = (0u16, 0u32);
    for &b in bytes {
        acc = (acc << 8) | u16::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[usize::from((acc >> bits) & 31)]));
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(char::from(ALPHABET[usize::from((acc << (5 - bits)) & 31)]));
    }
    out
}

/// Decodes the code's body, which starts at text position `offset`.
fn base32_decode(body: &str, offset: usize) -> Result<Vec<u8>, InviteError> {
    if body.len() > MAX_BYTES * 2 {
        return Err(InviteError::Length);
    }
    let mut out = Vec::with_capacity(body.len() * 5 / 8);
    let (mut acc, mut bits) = (0u16, 0u32);
    for (i, ch) in body.char_indices() {
        if ch == '-' || ch.is_whitespace() {
            continue;
        }
        let value = symbol(ch).ok_or(InviteError::Char { ch, at: offset + i })?;
        acc = (acc << 5) | u16::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    // A whole number of bytes leaves under 5 padding bits, all zero.
    if bits >= 5 || acc != 0 {
        return Err(InviteError::Length);
    }
    Ok(out)
}

pub(crate) fn symbol(ch: char) -> Option<u8> {
    let ch = match ch.to_ascii_uppercase() {
        'O' => '0',
        'I' | 'L' => '1',
        c => c,
    };
    ALPHABET
        .iter()
        .position(|&a| char::from(a) == ch)
        .map(|i| i as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(s: &str) -> Multiaddr {
        s.parse().unwrap()
    }

    fn sock(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn invite() -> Invite {
        Invite::new(RoomId([7; 32]), sock("192.168.1.20:4001"))
            .unwrap()
            .with_loopback(true)
    }

    fn seal(payload: &[u8]) -> String {
        let mut bytes = payload.to_vec();
        bytes.extend_from_slice(&checksum(payload));
        format!("{INVITE_PREFIX}{}", base32_encode(&bytes))
    }

    #[test]
    fn invites_round_trip() {
        let v4 = invite();
        let two = v4.clone().with_second(sock("10.0.0.5:4001")).unwrap();
        let v6 = Invite::new(RoomId([3; 32]), sock("[fd00::1:20]:4001"))
            .unwrap()
            .with_second(sock("[2001:db8::7]:5000"))
            .unwrap();
        for (invite, len) in [(v4, 35), (two, 44), (v6, 83)] {
            let code = invite.encode();
            assert!(code.starts_with(INVITE_PREFIX));
            assert_eq!(code.len(), len, "{code}");
            assert_eq!(Invite::decode(&code), Ok(invite.clone()));
            assert_eq!(code.parse::<Invite>(), Ok(invite.clone()));
            assert_eq!(invite.to_string(), code);
            assert_eq!(Invite::validate(&code), Ok(()));
        }
    }

    #[test]
    fn the_encoding_is_pinned() {
        // Pins the text format; change only with a new version prefix.
        let one = Invite::new(RoomId([0; 32]), sock("192.168.1.20:4001")).unwrap();
        assert_eq!(one.encode(), "CC1-0000000000000000030AG08M1YGGKE0");
    }

    #[test]
    fn the_room_prefix_is_the_start_of_the_room_id() {
        let mut id = [0; 32];
        id.iter_mut().enumerate().for_each(|(i, b)| *b = i as u8);
        let prefix = RoomPrefix::of(&RoomId(id));
        assert_eq!(prefix.to_string(), "00010203040506070809");
        assert!(prefix.matches(&RoomId(id)));
        id[9] ^= 1;
        assert!(!prefix.matches(&RoomId(id)));
        id[9] ^= 1;
        id[31] ^= 1;
        assert!(prefix.matches(&RoomId(id)));
    }

    #[test]
    fn joiners_dial_quic_then_tcp_at_each_address_then_loopback() {
        let invite = invite().with_second(sock("10.0.0.5:4002")).unwrap();
        assert_eq!(
            invite.addrs(),
            [
                addr("/ip4/192.168.1.20/udp/4001/quic-v1"),
                addr("/ip4/192.168.1.20/tcp/4001"),
                addr("/ip4/10.0.0.5/udp/4002/quic-v1"),
                addr("/ip4/10.0.0.5/tcp/4002"),
                addr("/ip4/127.0.0.1/udp/4001/quic-v1"),
                addr("/ip4/127.0.0.1/tcp/4001"),
            ]
        );
        let plain = Invite::new(RoomId([1; 32]), sock("127.0.0.1:9")).unwrap();
        assert_eq!(plain.with_loopback(true).addrs().len(), 2);
    }

    #[test]
    fn wrapping_case_and_look_alikes_are_tolerated() {
        let invite = invite();
        let code = invite.encode();
        let lower = code.to_lowercase();
        let wrapped: String = code
            .chars()
            .enumerate()
            .flat_map(|(i, c)| (i > 0 && i % 8 == 0).then_some('\n').into_iter().chain([c]))
            .collect();
        let body = &code[INVITE_PREFIX.len()..];
        let look_alike = format!(
            "{INVITE_PREFIX}{}",
            body.replace('0', "o").replace('1', "l")
        );
        for text in [lower, format!("  {wrapped}  "), look_alike] {
            assert_eq!(Invite::decode(&text), Ok(invite.clone()), "{text}");
        }
    }

    #[test]
    fn single_typos_are_caught() {
        let code = invite().encode();
        let body_at = INVITE_PREFIX.len();
        for at in body_at..code.len() {
            for replacement in ALPHABET.iter().map(|&a| char::from(a)) {
                let mut typo: Vec<char> = code.chars().collect();
                if typo[at] == replacement {
                    continue;
                }
                typo[at] = replacement;
                let typo: String = typo.into_iter().collect();
                assert!(Invite::decode(&typo).is_err(), "{typo}");
            }
        }
        // Dropping or adding a character is caught too.
        let short = &code[..code.len() - 1];
        assert!(Invite::decode(short).is_err());
        assert!(Invite::decode(&format!("{code}0")).is_err());
    }

    #[test]
    fn bad_codes_say_why() {
        let code = invite().encode();
        assert_eq!(Invite::decode("hello"), Err(InviteError::Prefix));
        assert_eq!(Invite::decode(""), Err(InviteError::Prefix));
        for (other, v) in [("CC2", '2'), ("CC0", '0')] {
            assert_eq!(
                Invite::decode(&code.replacen("CC1", other, 1)),
                Err(InviteError::Version(v))
            );
        }
        let mut bad = code.clone();
        bad.replace_range(10..11, "U");
        assert_eq!(
            Invite::decode(&bad),
            Err(InviteError::Char { ch: 'U', at: 10 })
        );
        assert_eq!(Invite::decode("CC1-"), Err(InviteError::Length));
        assert_eq!(
            Invite::decode(&format!("CC1-{}", "0".repeat(MAX_BYTES * 2 + 1))),
            Err(InviteError::Length)
        );
        assert_eq!(
            Invite::decode(&format!("{INVITE_PREFIX}{}", base32_encode(&[7; 20]))),
            Err(InviteError::Checksum)
        );
    }

    #[test]
    fn a_valid_checksum_over_bad_contents_is_malformed() {
        let mut v4 = vec![0];
        v4.extend_from_slice(&[7; ROOM_PREFIX_BYTES]);
        v4.extend_from_slice(&[192, 168, 1, 20, 0x0f, 0xa1]);
        assert!(Invite::decode(&seal(&v4)).is_ok());
        let cases: [(Vec<u8>, &str); 7] = [
            (Vec::new(), "no flags"),
            (vec![0x10], "unknown flags"),
            (vec![SECOND_V6], "a flag for a missing second address"),
            (v4[..8].to_vec(), "no room id"),
            (v4[..14].to_vec(), "an address is cut off"),
            ([&v4[..], &[0]].concat(), "trailing bytes"),
            (
                [&v4[..15], &[0, 0]].concat(),
                "an address has no IP or port",
            ),
        ];
        for (payload, what) in cases {
            assert_eq!(
                Invite::decode(&seal(&payload)),
                Err(InviteError::Malformed(what)),
                "{payload:?}"
            );
        }
        let mut second = v4.clone();
        second[0] = SECOND;
        assert_eq!(
            Invite::decode(&seal(&second)),
            Err(InviteError::Malformed("an address is cut off"))
        );
        second.extend_from_slice(&[0, 0, 0, 0, 0, 1]);
        assert_eq!(
            Invite::decode(&seal(&second)),
            Err(InviteError::Malformed("an address has no IP or port"))
        );
    }

    #[test]
    fn invites_need_a_specific_ip_and_port() {
        let room = RoomId([1; 32]);
        for bad in ["0.0.0.0:4001", "192.168.1.20:0", "[::]:4001"] {
            assert_eq!(
                Invite::new(room, sock(bad)),
                Err(InviteError::BadAddress(sock(bad)))
            );
        }
        let ok = Invite::new(room, sock("192.168.1.20:4001")).unwrap();
        assert!(ok.with_second(sock("0.0.0.0:1")).is_err());
    }

    #[test]
    fn host_invites_pick_the_default_route_then_the_likeliest_lan_address() {
        let room = RoomId([2; 32]);
        let listening = [
            addr("/ip4/127.0.0.1/udp/4001/quic-v1"),
            addr("/ip4/0.0.0.0/tcp/4001"),
            addr("/ip4/172.17.0.1/tcp/4001"),
            addr("/ip6/fe80::1/tcp/4001"),
            addr("/ip6/fd00::20/tcp/4001"),
            addr("/ip4/10.0.0.5/udp/4001/quic-v1"),
            addr("/ip4/192.168.1.20/udp/4001/quic-v1"),
            addr("/ip4/192.168.1.20/tcp/4001"),
            addr("/ip4/127.0.0.1/tcp/4001"),
        ];
        assert_eq!(
            Invite::host_addrs(&listening, None),
            [
                sock("10.0.0.5:4001"),
                sock("192.168.1.20:4001"),
                sock("[fd00::20]:4001"),
                sock("172.17.0.1:4001"),
            ]
        );
        let preferred = Some("192.168.1.20".parse().unwrap());
        let invite = Invite::for_host(room, &listening, preferred).unwrap();
        assert_eq!(invite.first(), sock("192.168.1.20:4001"));
        assert_eq!(invite.second(), None);
        assert!(invite.also_loopback());
        let two = Invite::for_host_with_second(room, &listening, preferred).unwrap();
        assert_eq!(two.second(), Some(sock("10.0.0.5:4001")));
        // A route the host does not listen on is ignored.
        let elsewhere = Some("192.168.9.9".parse().unwrap());
        let invite = Invite::for_host(room, &listening, elsewhere).unwrap();
        assert_eq!(invite.first(), sock("10.0.0.5:4001"));

        // Loopback only: invited at loopback, without the flag; nothing at all: no invite.
        let local = [addr("/ip4/127.0.0.1/tcp/4001"), addr("/memory/9")];
        let invite = Invite::for_host_with_second(room, &local, None).unwrap();
        assert_eq!(invite.first(), sock("127.0.0.1:4001"));
        assert!(!invite.also_loopback());
        assert_eq!(invite.second(), None);
        for none in [&[addr("/ip4/0.0.0.0/tcp/1")][..], &[addr("/memory/9")]] {
            assert_eq!(
                Invite::for_host(room, none, None),
                Err(InviteError::NoAddress)
            );
        }
    }
}
