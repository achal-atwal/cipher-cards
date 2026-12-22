//! Postcard encoding helpers and the domain-separation contexts for signatures and hashes.

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::ProtocolError;

/// Context signed with every [`SignedEnvelope`](crate::SignedEnvelope).
pub(crate) const ENVELOPE_CONTEXT: &str = "cipher-cards v1 signed envelope";
/// Context signed with every [`SignedCheckpoint`](crate::SignedCheckpoint) signature.
pub(crate) const CHECKPOINT_CONTEXT: &str = "cipher-cards v1 signed checkpoint";
/// Context signed with every [`KickMotion`](crate::KickMotion) signature.
pub(crate) const KICK_CONTEXT: &str = "cipher-cards v1 kick motion";
/// Context signed with every [`TimeoutMotion`](crate::TimeoutMotion) signature.
pub(crate) const TIMEOUT_CONTEXT: &str = "cipher-cards v1 timeout motion";
/// Context signed with every [`HandoverMotion`](crate::HandoverMotion) signature.
pub(crate) const HANDOVER_CONTEXT: &str = "cipher-cards v1 host handover";
/// BLAKE3 context for the seat keys and removal records a
/// [`SignedCheckpoint`](crate::SignedCheckpoint) commits to.
pub(crate) const SEATS_CONTEXT: &str = "cipher-cards v1 checkpoint seats";
/// BLAKE3 context for [`RoomId::of`](crate::RoomId::of).
pub(crate) const ROOM_ID_CONTEXT: &str = "cipher-cards v1 room id";

/// Postcard encoding of `value`; `what` names it in the error.
pub fn encode<T: Serialize + ?Sized>(
    value: &T,
    what: &'static str,
) -> Result<Vec<u8>, ProtocolError> {
    postcard::to_allocvec(value).map_err(|_| ProtocolError::Encode(what))
}

/// Decodes postcard `bytes` as `T`, rejecting trailing bytes; `what` names it in the error.
pub fn decode<T: DeserializeOwned>(bytes: &[u8], what: &'static str) -> Result<T, ProtocolError> {
    match postcard::take_from_bytes(bytes) {
        Ok((value, [])) => Ok(value),
        _ => Err(ProtocolError::Decode(what)),
    }
}

/// Bytes a signature covers: postcard of `(context, body)`. The context is length-prefixed,
/// so no two contexts can produce the same signed bytes.
pub(crate) fn signed_bytes<T: Serialize>(
    context: &'static str,
    body: &T,
    what: &'static str,
) -> Result<Vec<u8>, ProtocolError> {
    encode(&(context, body), what)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_rejects_trailing_bytes() {
        let bytes = encode(&7u32, "n").unwrap();
        assert_eq!(decode::<u32>(&bytes, "n"), Ok(7));
        let mut long = bytes.clone();
        long.push(0);
        assert_eq!(decode::<u32>(&long, "n"), Err(ProtocolError::Decode("n")));
        assert_eq!(decode::<u32>(&[], "n"), Err(ProtocolError::Decode("n")));
    }

    #[test]
    fn contexts_separate_signed_bytes() {
        let a = signed_bytes(ENVELOPE_CONTEXT, &1u8, "x").unwrap();
        let b = signed_bytes(CHECKPOINT_CONTEXT, &1u8, "x").unwrap();
        let c = signed_bytes(KICK_CONTEXT, &1u8, "x").unwrap();
        let d = signed_bytes(TIMEOUT_CONTEXT, &1u8, "x").unwrap();
        let e = signed_bytes(HANDOVER_CONTEXT, &1u8, "x").unwrap();
        let all: std::collections::BTreeSet<_> = [&a, &b, &c, &d, &e].into_iter().collect();
        assert_eq!(all.len(), 5);
    }
}
