//! Cards as group points and the hand's initial deck, ElGamal-encrypted under the joint key.
//!
//! Each of the 52 distinct cards maps to a fixed Ristretto255 point (hash to group, so no
//! discrete-log relation between two card points is known). The initial deck lists the
//! hand's [`DeckSpec`] in canonical slot order, each card encrypted under the joint key
//! with randomness derived from public data only: every peer, spectator or replaying
//! peer recomputes the same deck from the room id, the joint key and the deck spec, so the
//! deck is checkable by anyone and hides nothing yet. Secrecy starts with the shuffles.

use std::fmt;

use cipher_cards_core::{Card, DeckSpec, SlotId};
use curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use merlin::Transcript;
use serde::{Deserialize, Serialize};

use crate::{JointKey, KeyError, TRANSCRIPT_LABEL};

/// The fixed group point of `card`: 64 merlin challenge bytes mapped to Ristretto255
/// (`RistrettoPoint::from_uniform_bytes`). Cards from different physical decks share a
/// point; deck positions are told apart by slot.
pub fn card_point(card: Card) -> RistrettoPoint {
    let mut t = Transcript::new(TRANSCRIPT_LABEL);
    t.append_message(b"map", b"card point");
    t.append_u64(b"card", u64::from(card.index()));
    let mut wide = [0u8; 64];
    t.challenge_bytes(b"point", &mut wide);
    RistrettoPoint::from_uniform_bytes(&wide)
}

/// All 52 card points, for decoding a decrypted point back to its card.
#[derive(Clone, Debug)]
pub struct CardPoints {
    points: Vec<RistrettoPoint>,
}

impl CardPoints {
    /// Computes every card's point.
    pub fn new() -> Self {
        let points = (0..Card::COUNT)
            .filter_map(|i| Card::from_index(i).ok())
            .map(card_point)
            .collect();
        CardPoints { points }
    }

    /// The point of `card`.
    pub fn point(&self, card: Card) -> RistrettoPoint {
        self.points[usize::from(card.index())]
    }

    /// The card whose point is `point`, if any.
    pub fn card(&self, point: &RistrettoPoint) -> Option<Card> {
        let index = self.points.iter().position(|p| p == point)?;
        Card::from_index(u8::try_from(index).ok()?).ok()
    }
}

impl Default for CardPoints {
    fn default() -> Self {
        Self::new()
    }
}

/// An ElGamal ciphertext `(c1, c2) = (r·G, M + r·PK)` of a card point `M`. Serialized as
/// the two compressed points (`[[u8; 32]; 2]`); decoding rejects non-canonical points.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "[[u8; 32]; 2]", into = "[[u8; 32]; 2]")]
pub struct Ciphertext {
    c1: RistrettoPoint,
    c2: RistrettoPoint,
}

impl Ciphertext {
    /// Encrypts `message` under `key` with randomness `r`.
    pub fn encrypt(message: &RistrettoPoint, key: &RistrettoPoint, r: &Scalar) -> Self {
        Ciphertext {
            c1: RistrettoPoint::mul_base(r),
            c2: message + r * key,
        }
    }

    pub(crate) fn from_points(c1: RistrettoPoint, c2: RistrettoPoint) -> Self {
        Ciphertext { c1, c2 }
    }

    /// `r·G`.
    pub fn c1(&self) -> &RistrettoPoint {
        &self.c1
    }

    /// `M + r·PK`.
    pub fn c2(&self) -> &RistrettoPoint {
        &self.c2
    }

    /// `c1 ‖ c2`, both compressed.
    pub fn to_bytes(&self) -> [u8; 64] {
        let mut bytes = [0u8; 64];
        bytes[..32].copy_from_slice(self.c1.compress().as_bytes());
        bytes[32..].copy_from_slice(self.c2.compress().as_bytes());
        bytes
    }

    /// Decodes `c1 ‖ c2`; both halves must be canonical point encodings.
    pub fn from_bytes(bytes: &[u8; 64]) -> Result<Self, KeyError> {
        let point = |half: &[u8]| {
            CompressedRistretto::from_slice(half)
                .ok()
                .and_then(|c| c.decompress())
                .ok_or(KeyError::InvalidPoint)
        };
        Ok(Ciphertext {
            c1: point(&bytes[..32])?,
            c2: point(&bytes[32..])?,
        })
    }
}

impl TryFrom<[[u8; 32]; 2]> for Ciphertext {
    type Error = KeyError;

    fn try_from(halves: [[u8; 32]; 2]) -> Result<Self, KeyError> {
        let mut bytes = [0u8; 64];
        bytes[..32].copy_from_slice(&halves[0]);
        bytes[32..].copy_from_slice(&halves[1]);
        Ciphertext::from_bytes(&bytes)
    }
}

impl From<Ciphertext> for [[u8; 32]; 2] {
    fn from(c: Ciphertext) -> Self {
        [c.c1.compress().to_bytes(), c.c2.compress().to_bytes()]
    }
}

impl fmt::Debug for Ciphertext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ciphertext(")?;
        self.to_bytes()
            .iter()
            .try_for_each(|b| write!(f, "{b:02x}"))?;
        write!(f, ")")
    }
}

/// A hand's deck: one ciphertext per slot, in slot order.
#[derive(Clone, PartialEq, Eq)]
pub struct EncryptedDeck {
    room: [u8; 32],
    hand: u32,
    cards: Vec<Ciphertext>,
}

impl EncryptedDeck {
    /// The initial deck of `joint`'s hand in room `room`: slot `i` holds the canonical card
    /// of `deck` at `i`, encrypted under the joint key with randomness `r_i` from a public
    /// transcript (room, hand, joint key, card count, slot). Deterministic; anyone with the
    /// joint key recomputes it.
    pub fn initial(room: [u8; 32], deck: DeckSpec, joint: &JointKey) -> Self {
        let key = joint.public();
        let mut t = Transcript::new(TRANSCRIPT_LABEL);
        t.append_message(b"deck", b"initial");
        t.append_message(b"room", &room);
        t.append_u64(b"hand", u64::from(joint.hand()));
        t.append_message(b"joint", &key.to_bytes());
        t.append_u64(b"cards", u64::from(deck.card_count()));
        let points = CardPoints::new();
        let cards = deck
            .cards()
            .into_iter()
            .zip(deck.slots())
            .map(|(card, slot)| {
                let mut slot_t = t.clone();
                slot_t.append_u64(b"slot", u64::from(slot.index()));
                let mut wide = [0u8; 64];
                slot_t.challenge_bytes(b"r", &mut wide);
                let r = Scalar::from_bytes_mod_order_wide(&wide);
                Ciphertext::encrypt(&points.point(card), key.point(), &r)
            })
            .collect();
        EncryptedDeck {
            room,
            hand: joint.hand(),
            cards,
        }
    }

    /// Whether this is exactly the initial deck for `room`, `deck` and `joint`.
    pub fn is_initial(&self, room: [u8; 32], deck: DeckSpec, joint: &JointKey) -> bool {
        *self == Self::initial(room, deck, joint)
    }

    /// The deck of hand `hand` in room `room` holding `cards` in slot order, e.g. a shuffle
    /// output received from a peer.
    pub fn from_ciphertexts(room: [u8; 32], hand: u32, cards: Vec<Ciphertext>) -> Self {
        EncryptedDeck { room, hand, cards }
    }

    /// The same room and hand with other ciphertexts.
    pub(crate) fn with_cards(&self, cards: Vec<Ciphertext>) -> Self {
        EncryptedDeck {
            room: self.room,
            hand: self.hand,
            cards,
        }
    }

    /// Room id.
    pub fn room(&self) -> [u8; 32] {
        self.room
    }

    /// Hand number.
    pub fn hand(&self) -> u32 {
        self.hand
    }

    /// Number of slots.
    pub fn len(&self) -> usize {
        self.cards.len()
    }

    /// Whether the deck has no slots.
    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    /// The ciphertext at `slot`.
    pub fn get(&self, slot: SlotId) -> Option<&Ciphertext> {
        self.cards.get(usize::from(slot.index()))
    }

    /// Every ciphertext, in slot order.
    pub fn ciphertexts(&self) -> &[Ciphertext] {
        &self.cards
    }

    /// 32-byte commitment to the deck: the merlin challenge `"commitment"` over room, hand,
    /// card count and every ciphertext in slot order. Equal decks give equal commitments.
    pub fn commitment(&self) -> [u8; 32] {
        let mut t = Transcript::new(TRANSCRIPT_LABEL);
        t.append_message(b"deck", b"commitment");
        t.append_message(b"room", &self.room);
        t.append_u64(b"hand", u64::from(self.hand));
        t.append_u64(b"cards", self.cards.len() as u64);
        for c in &self.cards {
            t.append_message(b"ct", &c.to_bytes());
        }
        let mut out = [0u8; 32];
        t.challenge_bytes(b"commitment", &mut out);
        out
    }
}

impl fmt::Debug for EncryptedDeck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let commitment: String = self
            .commitment()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        f.debug_struct("EncryptedDeck")
            .field("hand", &self.hand)
            .field("cards", &self.cards.len())
            .field("commitment", &commitment)
            .finish()
    }
}
