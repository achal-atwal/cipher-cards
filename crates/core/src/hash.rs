//! [`Digest`]: the 32-byte BLAKE3 hash used for the action-log chain and room state hashes.
//!
//! Every hash in core is computed in BLAKE3 key-derivation mode with its own context string,
//! so a log entry hash can never equal a state hash of the same bytes.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Context for [`LogEntry`](crate::LogEntry) hashes.
pub(crate) const LOG_ENTRY_CONTEXT: &str = "cipher-cards v1 action-log entry";
/// Context for [`Room::state_hash`](crate::Room::state_hash).
pub(crate) const ROOM_STATE_CONTEXT: &str = "cipher-cards v1 room state";

/// A 32-byte BLAKE3 hash. Display and `Debug` show lowercase hex; the default is [`ZERO`](Digest::ZERO).
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Digest(pub [u8; 32]);

impl Digest {
    /// All-zero digest: the `prev_hash` of the first log entry and the head of an empty log.
    pub const ZERO: Digest = Digest([0; 32]);

    /// The raw bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Hashes `parts`, in order, under the domain-separation `context`.
    pub(crate) fn derive(context: &str, parts: &[&[u8]]) -> Digest {
        let mut hasher = blake3::Hasher::new_derive_key(context);
        for part in parts {
            hasher.update(part);
        }
        Digest(*hasher.finalize().as_bytes())
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({self})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_is_lowercase_hex() {
        let mut bytes = [0u8; 32];
        bytes[0] = 0xab;
        bytes[31] = 0x01;
        let hex = Digest(bytes).to_string();
        assert_eq!(hex.len(), 64);
        assert!(hex.starts_with("ab00") && hex.ends_with("0001"));
        assert_eq!(
            format!("{:?}", Digest::ZERO),
            format!("Digest({})", "0".repeat(64))
        );
    }

    #[test]
    fn contexts_separate_domains() {
        let a = Digest::derive(LOG_ENTRY_CONTEXT, &[b"x"]);
        let b = Digest::derive(ROOM_STATE_CONTEXT, &[b"x"]);
        assert_ne!(a, b);
        assert_eq!(a, Digest::derive(LOG_ENTRY_CONTEXT, &[b"x"]));
    }

    #[test]
    fn serde_is_32_raw_bytes() {
        let d = Digest([7; 32]);
        let bytes = postcard::to_allocvec(&d).unwrap();
        assert_eq!(bytes, [7; 32]);
        assert_eq!(postcard::from_bytes::<Digest>(&bytes).unwrap(), d);
    }
}
