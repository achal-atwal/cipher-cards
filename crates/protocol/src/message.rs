//! [`RoomInput`]: one message type per [`Room`](cipher_cards_core::Room) input.
//!
//! The encoded input is the `payload` of a [`SignedEnvelope`](crate::SignedEnvelope). The
//! actor is always the envelope's signed `seat`, so inputs never repeat it; inputs about
//! another seat (disconnect, timeout, kick) name that seat.
//!
//! Size caps: an encoded input over [`MAX_ENVELOPE_BYTES`] is rejected before decoding, and
//! a [`RoomInput::Dealer`] body over [`MAX_DEALER_BODY`] when it is applied.

use cipher_cards_core::{DisplayName, Revealed, RoomSettings, Seat};
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};

use crate::codec::{decode, encode};
use crate::{HandoverMotion, KickMotion, ProtocolError, TimeoutMotion, MAX_ENVELOPE_BYTES};

/// Largest [`RoomInput::Dealer`] body: 1 MiB. A worst-case 104-card (two-deck) shuffle at
/// the maximum 256 rounds is about 0.9 MB (every round opened as a link); the measured
/// average is about half that.
pub const MAX_DEALER_BODY: usize = 1 << 20;

/// A room input, signed by its actor. Variant order is part of the wire format: new
/// variants are appended, existing ones never reordered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RoomInput {
    /// The signer joins with its per-session key, its display name and the seat the room
    /// will assign (the envelope seat). Signed with `key` itself.
    Join {
        /// The joiner's session key, registered for the seat.
        key: VerifyingKey,
        /// The joiner's display name (FR-3), fixed for as long as it keeps the seat; the
        /// room numbers a name another seat holds ([`SeatName`](cipher_cards_core::SeatName)).
        name: DisplayName,
    },
    /// The actor leaves ([`Room::leave`](cipher_cards_core::Room::leave)).
    Leave,
    /// The host replaces the settings (lobby).
    SetSettings(RoomSettings),
    /// The host starts the game named in the settings.
    Start,
    /// The actor plays a postcard-encoded game action.
    Act(Vec<u8>),
    /// The current dealer task finished with these public cards.
    DealerDone(Revealed),
    /// The seat dropped (reported by a connected seat).
    Disconnect(Seat),
    /// The actor (a dropped seat) rejoined, proving it with its session key.
    Reconnect,
    /// The disconnected seat's rejoin timeout expired: a motion co-signed by a majority of
    /// the seated, connected seats (sequenced by one of them).
    Timeout(TimeoutMotion),
    /// A seat is removed for cheating or stalling, by a motion co-signed by a majority of
    /// the other seated, connected seats (sequenced by a connected seat).
    Kick(KickMotion),
    /// After an aborted hand, start the next one (reported by a connected seat).
    NextHand,
    /// The host ends the game.
    EndGame,
    /// The actor took over as host, by a motion co-signed by a majority of the seated,
    /// connected seats; its `last_seq` / `head_hash` must be the entry before this one and
    /// its hash, i.e. the envelope's `seq - 1` and `prev_hash`.
    HostHandover(HandoverMotion),
    /// A message from the actor's dealer to the other seats' dealers (mental-poker keys,
    /// shuffles, decryption shares), logged so every peer and every replay sees the same
    /// dealer transcript. The fields are those of `cipher_cards_dealer::DealerMsg`; `body` is
    /// opaque to the protocol.
    Dealer {
        /// Hand the message belongs to; must be the room's current hand.
        hand: u32,
        /// Dealer-defined payload, at most [`MAX_DEALER_BODY`] bytes.
        body: Vec<u8>,
    },
    /// The host swaps the players in these two seats (lobby only;
    /// [`Room::swap_seats`](cipher_cards_core::Room::swap_seats)). Each player's key moves
    /// with them, so after it each signs as their new seat. Appended last so the other
    /// inputs keep their encoding.
    SwapSeats(Seat, Seat),
}

impl RoomInput {
    /// Input name for errors and logs.
    pub fn name(&self) -> &'static str {
        match self {
            RoomInput::Join { .. } => "join",
            RoomInput::Leave => "leave",
            RoomInput::SetSettings(_) => "set settings",
            RoomInput::Start => "start",
            RoomInput::Act(_) => "act",
            RoomInput::DealerDone(_) => "dealer done",
            RoomInput::Disconnect(_) => "disconnect",
            RoomInput::Reconnect => "reconnect",
            RoomInput::Timeout(_) => "timeout",
            RoomInput::Kick(_) => "kick",
            RoomInput::NextHand => "next hand",
            RoomInput::EndGame => "end game",
            RoomInput::HostHandover(_) => "host handover",
            RoomInput::Dealer { .. } => "dealer message",
            RoomInput::SwapSeats(..) => "swap seats",
        }
    }

    /// Postcard encoding (an envelope payload).
    pub fn to_bytes(&self) -> Result<Vec<u8>, ProtocolError> {
        encode(self, "room input")
    }

    /// Decodes an envelope payload; trailing bytes and payloads over
    /// [`MAX_ENVELOPE_BYTES`] are rejected.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(ProtocolError::TooLarge {
                what: "room input",
                size: bytes.len(),
                max: MAX_ENVELOPE_BYTES,
            });
        }
        decode(bytes, "room input")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{test_key, test_name};
    use cipher_cards_core::{Card, Coins, Digest, GameId, Rank, SlotId, Suit};

    fn all_inputs() -> Vec<RoomInput> {
        let settings = RoomSettings {
            game: GameId::new("high-card").unwrap(),
            options: vec![10],
            starting_coins: Coins::new(100),
            rejoin_timeout_secs: 60,
            shuffle_rounds: None,
            stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
            connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
        };
        let cards: Revealed = [(SlotId(3), Card::new(Rank::Ace, Suit::Spades))]
            .into_iter()
            .collect();
        vec![
            RoomInput::Join {
                key: test_key(1).verifying_key(),
                name: test_name(1),
            },
            RoomInput::Leave,
            RoomInput::SetSettings(settings),
            RoomInput::Start,
            RoomInput::Act(vec![1, 2]),
            RoomInput::DealerDone(cards),
            RoomInput::Disconnect(Seat(2)),
            RoomInput::Reconnect,
            RoomInput::Timeout(TimeoutMotion::timeout(Seat(2), 1)),
            RoomInput::Kick(KickMotion::kick(Seat(3), 2, crate::KickReason::Stall)),
            RoomInput::NextHand,
            RoomInput::EndGame,
            RoomInput::HostHandover(HandoverMotion::handover(Seat(1), 7, Digest([5; 32]))),
            RoomInput::Dealer {
                hand: 3,
                body: vec![0, 9, 9],
            },
            RoomInput::SwapSeats(Seat(1), Seat(3)),
        ]
    }

    #[test]
    fn every_input_round_trips() {
        for input in all_inputs() {
            let bytes = input.to_bytes().unwrap();
            assert_eq!(RoomInput::from_bytes(&bytes), Ok(input.clone()));
            assert_eq!(input.to_bytes().unwrap(), bytes, "{}", input.name());
        }
    }

    #[test]
    fn settings_outside_the_bounds_do_not_decode() {
        let settings = RoomSettings {
            game: GameId::new("bluff").unwrap(),
            options: Vec::new(),
            starting_coins: Coins::ZERO,
            rejoin_timeout_secs: 60,
            shuffle_rounds: Some(cipher_cards_core::ShuffleRounds::new(64).unwrap()),
            stall_timeout: cipher_cards_core::StallTimeout::DEFAULT,
            connection_limit: cipher_cards_core::ConnectionLimit::DEFAULT,
        };
        let input = RoomInput::SetSettings(settings);
        let mut bytes = input.to_bytes().unwrap();
        assert_eq!(RoomInput::from_bytes(&bytes), Ok(input));
        // `Some` (1), the varint 64, the stall timeout (60), then the connection limit (17).
        let at = bytes.len() - 3;
        assert_eq!(bytes[at - 1..], [1, 64, 60, 17]);
        bytes[at] = 39;
        assert!(RoomInput::from_bytes(&bytes).is_err());
        bytes[at] = 64;
        bytes[at + 1] = 29;
        assert!(RoomInput::from_bytes(&bytes).is_err());
        bytes[at + 1] = 60;
        bytes[at + 2] = 1;
        assert!(RoomInput::from_bytes(&bytes).is_err());
    }

    #[test]
    fn variant_tags_are_stable() {
        // The first byte is the variant index; reordering variants breaks the wire format.
        let tags: Vec<u8> = all_inputs()
            .iter()
            .map(|i| i.to_bytes().unwrap()[0])
            .collect();
        assert_eq!(tags, (0..15).collect::<Vec<u8>>());
        assert_eq!(
            RoomInput::SwapSeats(Seat(1), Seat(3)).to_bytes().unwrap(),
            [14, 1, 3]
        );
    }

    #[test]
    fn dealer_messages_encode_like_a_dealer_msg_after_the_tag() {
        // Tag 13, then `hand` (varint) and `body` (length-prefixed): the same bytes as a
        // postcard `DealerMsg { hand, body }`, so sessions convert field by field.
        let input = RoomInput::Dealer {
            hand: 300,
            body: vec![7, 8],
        };
        assert_eq!(input.to_bytes().unwrap(), vec![13, 0xac, 0x02, 2, 7, 8]);
    }

    #[test]
    fn oversized_payloads_are_rejected_before_decoding() {
        let at_cap = vec![0xff; MAX_ENVELOPE_BYTES];
        assert_eq!(
            RoomInput::from_bytes(&at_cap),
            Err(ProtocolError::Decode("room input"))
        );
        let over = vec![0xff; MAX_ENVELOPE_BYTES + 1];
        assert_eq!(
            RoomInput::from_bytes(&over),
            Err(ProtocolError::TooLarge {
                what: "room input",
                size: MAX_ENVELOPE_BYTES + 1,
                max: MAX_ENVELOPE_BYTES
            })
        );
        // A maximal dealer body still fits in an input.
        let dealer = RoomInput::Dealer {
            hand: u32::MAX,
            body: vec![0; MAX_DEALER_BODY],
        };
        let bytes = dealer.to_bytes().unwrap();
        assert!(bytes.len() <= MAX_ENVELOPE_BYTES);
        assert_eq!(RoomInput::from_bytes(&bytes), Ok(dealer));
    }

    #[test]
    fn a_join_with_an_unchecked_name_does_not_decode() {
        let join = RoomInput::Join {
            key: test_key(1).verifying_key(),
            name: test_name(1),
        };
        let bytes = join.to_bytes().unwrap();
        assert_eq!(RoomInput::from_bytes(&bytes), Ok(join));
        // Tag 0, the key (length 32 and its bytes), then the name's length and bytes.
        assert_eq!(bytes[34..], *b"\x08Player 1");
        for bad in [
            &b"\x09Player 1 "[..],
            b"\x00",
            b"\x05A\tB C",
            b"\x09Player  1",
        ] {
            let mut forged = bytes[..34].to_vec();
            forged.extend_from_slice(bad);
            assert!(RoomInput::from_bytes(&forged).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn decoding_rejects_garbage_and_trailing_bytes() {
        assert_eq!(
            RoomInput::from_bytes(&[0xff]),
            Err(ProtocolError::Decode("room input"))
        );
        let mut bytes = RoomInput::Leave.to_bytes().unwrap();
        bytes.push(0);
        assert_eq!(
            RoomInput::from_bytes(&bytes),
            Err(ProtocolError::Decode("room input"))
        );
    }
}
