//! Co-signed motions ([`CoSigned`]): a kick ([`KickMotion`]), a rejoin timeout
//! ([`TimeoutMotion`]) and a host handover ([`HandoverMotion`]).
//!
//! A motion is one logged [`RoomInput`] carrying a body and the voters' signatures. The
//! proposer collects the other seats' signatures off the log (like a checkpoint's), then
//! sequences it. Every peer accepts it only with signatures from a majority of the voters
//! under the [`Electorate`] rules: the seated, connected seats other than the motion's
//! target count; removed seats' signatures are ignored; anyone else's (a spectator, a
//! pending or disconnected seat, the target itself) are refused
//! ([`ProtocolError::NotEligible`]). With [`KickReason::BadDealerMessage`] each peer's
//! dealer also checks the evidence ([`DealerCheck::evidence`](crate::DealerCheck)); with
//! [`KickReason::IllegalAction`] each peer replays its log to the action's position and
//! checks it there ([`Replica::check_illegal_action`](crate::Replica::check_illegal_action)).
//!
//! Signatures cover `(version, room id, body)` under a per-kind context, so they cannot be
//! moved to another room, kind, seat or hand.

use std::collections::BTreeMap;

use cipher_cards_core::{Digest, Seat};
use ed25519_dalek::{Signature, Signer, SigningKey};
use serde::{Deserialize, Serialize};

use crate::codec::{signed_bytes, HANDOVER_CONTEXT, KICK_CONTEXT, TIMEOUT_CONTEXT};
use crate::vote::{tally, verify_vote, Vote};
use crate::{
    Electorate, ProtocolError, Quorum, RoomId, RoomInput, SeatKeys, SignedEnvelope,
    PROTOCOL_VERSION,
};

/// The body of a co-signed motion.
pub trait MotionBody: Serialize {
    /// Signing context; distinct per kind.
    const CONTEXT: &'static str;
    /// Name for errors and logs.
    const WHAT: &'static str;

    /// The seat the motion is about, which may not vote on it.
    fn target(&self) -> Option<Seat>;
}

/// A motion body with the voters' signatures. Accepted with a [`Quorum::Majority`] of the
/// voters ([`check_quorum`](Self::check_quorum)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoSigned<B> {
    /// What is proposed.
    pub body: B,
    /// Signatures by voter seat.
    pub sigs: BTreeMap<Seat, Signature>,
}

#[derive(Serialize)]
struct Signed<'a, B> {
    version: u16,
    room_id: &'a RoomId,
    body: &'a B,
}

impl<B: MotionBody> CoSigned<B> {
    /// An unsigned motion.
    pub fn new(body: B) -> Self {
        CoSigned {
            body,
            sigs: BTreeMap::new(),
        }
    }

    /// The bytes each voter signs, for room `room_id`.
    pub fn signed_bytes(&self, room_id: &RoomId) -> Result<Vec<u8>, ProtocolError> {
        let signed = Signed {
            version: PROTOCOL_VERSION,
            room_id,
            body: &self.body,
        };
        signed_bytes(B::CONTEXT, &signed, B::WHAT)
    }

    /// Signs as `seat` with `key` (replacing an earlier signature by that seat).
    pub fn sign(
        &mut self,
        room_id: &RoomId,
        seat: Seat,
        key: &SigningKey,
    ) -> Result<Signature, ProtocolError> {
        let sig = key.sign(&self.signed_bytes(room_id)?);
        self.sigs.insert(seat, sig);
        Ok(sig)
    }

    /// `electorate` without the target.
    pub fn electorate(&self, electorate: &Electorate) -> Electorate {
        match self.body.target() {
            Some(target) => electorate.without(target),
            None => electorate.clone(),
        }
    }

    /// Adds a signature from `seat`: a voter's (never the target's) must verify with its key
    /// in `keys`; an ignored seat's is dropped (`Ok`, not stored); anyone else's is refused.
    pub fn add_signature(
        &mut self,
        room_id: &RoomId,
        seat: Seat,
        sig: Signature,
        keys: &SeatKeys,
        electorate: &Electorate,
    ) -> Result<(), ProtocolError> {
        let electorate = self.electorate(electorate);
        if verify_vote(&self.signed_bytes(room_id)?, seat, &sig, keys, &electorate)?
            == Vote::Counted
        {
            self.sigs.insert(seat, sig);
        }
        Ok(())
    }

    /// Checks every signature under the [`Electorate`] rules (with the target refused), then
    /// that a majority of the voters other than the target signed.
    pub fn check_quorum(
        &self,
        room_id: &RoomId,
        keys: &SeatKeys,
        electorate: &Electorate,
    ) -> Result<(), ProtocolError> {
        tally(
            &self.signed_bytes(room_id)?,
            &self.sigs,
            keys,
            &self.electorate(electorate),
            Quorum::Majority,
        )
    }
}

/// Why a seat is kicked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum KickReason {
    /// The hand's dealing has waited on the seat past the stall deadline
    /// ([`RoomSettings::stall_timeout`](cipher_cards_core::RoomSettings)). Time is not
    /// verifiable from the log, so each co-signer checks this against its own clock before
    /// signing; the majority of signatures is the proof.
    Stall,
    /// A dealer message the seat signed that the dealers reject (a bad proof, an
    /// equivocation, a shuffle out of turn): the seat's own signed envelope, verifiable by
    /// every peer.
    BadDealerMessage(Box<SignedEnvelope>),
    /// A game action the seat signed that the rules reject at its own log position (the
    /// position its `seq` and `prev_hash` name): the seat's own signed envelope, verifiable
    /// by every peer from its log. An action that was legal where it was signed (a resend,
    /// or one that lost a race) is no evidence. Appended last so the other variants keep
    /// their encoding.
    IllegalAction(Box<SignedEnvelope>),
}

/// Kick `seat` in hand `hand` for `reason` ([`RoomInput::Kick`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KickBody {
    /// The seat to remove.
    pub seat: Seat,
    /// The room's hand when the motion was made.
    pub hand: u32,
    /// Why.
    pub reason: KickReason,
}

impl MotionBody for KickBody {
    const CONTEXT: &'static str = KICK_CONTEXT;
    const WHAT: &'static str = "kick motion";

    fn target(&self) -> Option<Seat> {
        Some(self.seat)
    }
}

/// The disconnected `seat`'s rejoin timeout expired during hand `hand`
/// ([`RoomInput::Timeout`]). Time is not verifiable from the log, so each co-signer checks
/// it against its own clock before signing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeoutBody {
    /// The disconnected seat to remove.
    pub seat: Seat,
    /// The room's hand when the motion was made.
    pub hand: u32,
}

impl MotionBody for TimeoutBody {
    const CONTEXT: &'static str = TIMEOUT_CONTEXT;
    const WHAT: &'static str = "timeout motion";

    fn target(&self) -> Option<Seat> {
        Some(self.seat)
    }
}

/// `new_host` takes over as host after log entry `last_seq` with hash `head_hash`
/// ([`RoomInput::HostHandover`]): the motion's envelope must be the next entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoverBody {
    /// The new host (the sequencing actor and the room's current host).
    pub new_host: Seat,
    /// Last entry the new host has.
    pub last_seq: u64,
    /// Hash of that entry.
    pub head_hash: Digest,
}

impl MotionBody for HandoverBody {
    const CONTEXT: &'static str = HANDOVER_CONTEXT;
    const WHAT: &'static str = "host handover";

    fn target(&self) -> Option<Seat> {
        None
    }
}

/// A co-signed kick.
pub type KickMotion = CoSigned<KickBody>;
/// A co-signed rejoin timeout.
pub type TimeoutMotion = CoSigned<TimeoutBody>;
/// A co-signed host handover.
pub type HandoverMotion = CoSigned<HandoverBody>;

impl KickMotion {
    /// An unsigned kick of `seat` in hand `hand`.
    pub fn kick(seat: Seat, hand: u32, reason: KickReason) -> Self {
        CoSigned::new(KickBody { seat, hand, reason })
    }

    /// The dealer message body the evidence holds, after checking the envelope around it:
    /// signed for room `room_id` by the target with its key in `keys`, and a
    /// [`RoomInput::Dealer`] for the motion's hand. `None` for a [`KickReason::Stall`].
    /// Whether the body is actually invalid is the dealer's call
    /// ([`DealerCheck::evidence`](crate::DealerCheck::evidence)).
    pub fn evidence(
        &self,
        room_id: &RoomId,
        keys: &SeatKeys,
    ) -> Result<Option<Vec<u8>>, ProtocolError> {
        let KickBody { seat, hand, reason } = &self.body;
        let KickReason::BadDealerMessage(env) = reason else {
            return Ok(None);
        };
        let bad = |reason: &str| ProtocolError::BadEvidence {
            seat: *seat,
            reason: reason.into(),
        };
        if env.seat != *seat {
            return Err(bad("not signed as the target"));
        }
        if env.room_id != *room_id || env.version != PROTOCOL_VERSION {
            return Err(bad("signed for another room or version"));
        }
        let key = keys.get(*seat).ok_or(bad("the target has no key"))?;
        env.verify_signature(key)
            .map_err(|_| bad("not signed by the target's key"))?;
        match RoomInput::from_bytes(&env.payload) {
            Ok(RoomInput::Dealer { hand: h, body }) if h == *hand => Ok(Some(body)),
            Ok(RoomInput::Dealer { .. }) => Err(bad("dealer message for another hand")),
            _ => Err(bad("not a dealer message")),
        }
    }
}

impl TimeoutMotion {
    /// An unsigned timeout of `seat` in hand `hand`.
    pub fn timeout(seat: Seat, hand: u32) -> Self {
        CoSigned::new(TimeoutBody { seat, hand })
    }
}

impl HandoverMotion {
    /// An unsigned handover to `new_host` after entry `last_seq` with hash `head_hash`.
    pub fn handover(new_host: Seat, last_seq: u64, head_hash: Digest) -> Self {
        CoSigned::new(HandoverBody {
            new_host,
            last_seq,
            head_hash,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::test_key;
    use cipher_cards_core::{ActionLog, SeatSet};

    const ROOM: RoomId = RoomId([4; 32]);

    fn keys() -> SeatKeys {
        let mut keys = SeatKeys::new();
        for n in 0..5 {
            keys.insert(Seat(n), test_key(n).verifying_key()).unwrap();
        }
        keys
    }

    fn evidence(signer: u8, seat: u8, room: RoomId, input: &RoomInput) -> KickReason {
        let env = SignedEnvelope::sign_next(
            &test_key(signer),
            room,
            &ActionLog::new(),
            Seat(seat),
            input,
        )
        .unwrap();
        KickReason::BadDealerMessage(Box::new(env))
    }

    #[test]
    fn a_majority_of_voters_kicks_and_nobody_else_counts() {
        // Seats 0–3 are seated and connected; seat 3 is the target, seat 4 was removed and
        // seat 9 is a spectator.
        let electorate = Electorate {
            voters: SeatSet::first_n(4),
            ignored: SeatSet::from_iter([Seat(4)]),
        };
        let mut motion = KickMotion::kick(Seat(3), 1, KickReason::Stall);
        motion.sign(&ROOM, Seat(0), &test_key(0)).unwrap();
        assert_eq!(
            motion.check_quorum(&ROOM, &keys(), &electorate),
            Err(ProtocolError::NoQuorum {
                signed: 1,
                needed: 2
            })
        );
        // The removed seat's signature is dropped, so it does not help either.
        let sig4 = test_key(4).sign(&motion.signed_bytes(&ROOM).unwrap());
        motion
            .add_signature(&ROOM, Seat(4), sig4, &keys(), &electorate)
            .unwrap();
        assert!(!motion.sigs.contains_key(&Seat(4)));
        let sig1 = test_key(1).sign(&motion.signed_bytes(&ROOM).unwrap());
        motion
            .add_signature(&ROOM, Seat(1), sig1, &keys(), &electorate)
            .unwrap();
        assert_eq!(motion.check_quorum(&ROOM, &keys(), &electorate), Ok(()));
        let mut with_removed = motion.clone();
        with_removed.sigs.insert(Seat(4), sig4);
        assert_eq!(
            with_removed.check_quorum(&ROOM, &keys(), &electorate),
            Ok(())
        );

        for (seat, key) in [(3, 3), (9, 9)] {
            let sig = test_key(key).sign(&motion.signed_bytes(&ROOM).unwrap());
            assert_eq!(
                motion
                    .clone()
                    .add_signature(&ROOM, Seat(seat), sig, &keys(), &electorate),
                Err(ProtocolError::NotEligible { seat: Seat(seat) })
            );
            let mut padded = motion.clone();
            padded.sigs.insert(Seat(seat), sig);
            assert_eq!(
                padded.check_quorum(&ROOM, &keys(), &electorate),
                Err(ProtocolError::NotEligible { seat: Seat(seat) })
            );
        }
        // Signatures do not carry over to another hand, seat, room or kind.
        let mut moved = motion.clone();
        moved.body.hand = 2;
        assert!(matches!(
            moved.check_quorum(&ROOM, &keys(), &electorate),
            Err(ProtocolError::BadSignature { .. })
        ));
        assert!(motion
            .check_quorum(&RoomId([5; 32]), &keys(), &electorate)
            .is_err());
        let timeout = TimeoutMotion {
            body: TimeoutBody {
                seat: Seat(3),
                hand: 1,
            },
            sigs: motion.sigs.clone(),
        };
        assert!(matches!(
            timeout.check_quorum(&ROOM, &keys(), &electorate),
            Err(ProtocolError::BadSignature { .. })
        ));
    }

    #[test]
    fn kick_bytes_keep_the_step_2_layout() {
        // `CoSigned<KickBody>` encodes and signs exactly like the flat step-2 `KickMotion`
        // (`seat, hand, reason, sigs`), so logged kicks keep decoding and verifying.
        #[derive(Serialize)]
        struct Flat<'a> {
            seat: Seat,
            hand: u32,
            reason: &'a KickReason,
            sigs: &'a BTreeMap<Seat, Signature>,
        }
        let mut motion = KickMotion::kick(Seat(2), 7, KickReason::Stall);
        motion.sign(&ROOM, Seat(0), &test_key(0)).unwrap();
        let flat = Flat {
            seat: Seat(2),
            hand: 7,
            reason: &KickReason::Stall,
            sigs: &motion.sigs,
        };
        assert_eq!(
            postcard::to_allocvec(&motion).unwrap(),
            postcard::to_allocvec(&flat).unwrap()
        );
        assert_eq!(
            motion.signed_bytes(&ROOM).unwrap(),
            postcard::to_allocvec(&(
                KICK_CONTEXT,
                (PROTOCOL_VERSION, &ROOM, Seat(2), 7u32, &KickReason::Stall)
            ))
            .unwrap()
        );
    }

    #[test]
    fn timeouts_and_handovers_need_a_majority_too() {
        let electorate = Electorate {
            voters: SeatSet::from_iter([Seat(0), Seat(1), Seat(2)]),
            ignored: SeatSet::from_iter([Seat(4)]),
        };
        // Seat 3 is disconnected: not a voter, and the target.
        let mut timeout = TimeoutMotion::timeout(Seat(3), 1);
        timeout.sign(&ROOM, Seat(0), &test_key(0)).unwrap();
        assert_eq!(
            timeout.check_quorum(&ROOM, &keys(), &electorate),
            Err(ProtocolError::NoQuorum {
                signed: 1,
                needed: 2
            })
        );
        timeout.sign(&ROOM, Seat(2), &test_key(2)).unwrap();
        assert_eq!(timeout.check_quorum(&ROOM, &keys(), &electorate), Ok(()));
        let sig3 = test_key(3).sign(&timeout.signed_bytes(&ROOM).unwrap());
        assert_eq!(
            timeout.add_signature(&ROOM, Seat(3), sig3, &keys(), &electorate),
            Err(ProtocolError::NotEligible { seat: Seat(3) })
        );

        // A handover has no target: the new host's own signature counts.
        let mut handover = HandoverMotion::handover(Seat(1), 9, Digest([7; 32]));
        handover.sign(&ROOM, Seat(1), &test_key(1)).unwrap();
        assert!(handover.check_quorum(&ROOM, &keys(), &electorate).is_err());
        handover.sign(&ROOM, Seat(2), &test_key(2)).unwrap();
        assert_eq!(handover.check_quorum(&ROOM, &keys(), &electorate), Ok(()));
        let mut moved = handover.clone();
        moved.body.last_seq = 10;
        assert!(moved.check_quorum(&ROOM, &keys(), &electorate).is_err());
    }

    #[test]
    fn evidence_must_be_the_targets_own_dealer_message_for_the_hand() {
        let dealer = |hand| RoomInput::Dealer {
            hand,
            body: vec![1, 2, 3],
        };
        let motion = |reason| KickMotion::kick(Seat(2), 1, reason);
        assert_eq!(
            motion(evidence(2, 2, ROOM, &dealer(1))).evidence(&ROOM, &keys()),
            Ok(Some(vec![1, 2, 3]))
        );
        assert_eq!(motion(KickReason::Stall).evidence(&ROOM, &keys()), Ok(None));
        let rejected = |reason: KickReason| {
            matches!(
                motion(reason).evidence(&ROOM, &keys()),
                Err(ProtocolError::BadEvidence { seat: Seat(2), .. })
            )
        };
        // Another seat's message, a forged signature, another room, another hand, not a
        // dealer message.
        assert!(rejected(evidence(1, 1, ROOM, &dealer(1))));
        assert!(rejected(evidence(1, 2, ROOM, &dealer(1))));
        assert!(rejected(evidence(2, 2, RoomId([5; 32]), &dealer(1))));
        assert!(rejected(evidence(2, 2, ROOM, &dealer(2))));
        assert!(rejected(evidence(2, 2, ROOM, &RoomInput::Act(vec![0]))));
        let mut tampered =
            SignedEnvelope::sign_next(&test_key(2), ROOM, &ActionLog::new(), Seat(2), &dealer(1))
                .unwrap();
        tampered.prev_hash = Digest([1; 32]);
        assert!(rejected(KickReason::BadDealerMessage(Box::new(tampered))));
    }
}
