//! [`DealerSeed`]: the secret seed of a peer's mental-poker dealer.

use std::fmt;

use cipher_cards_core::Seat;
use cipher_cards_dealer_mental::MentalDealer;
use zeroize::Zeroize;

use crate::SessionError;

/// The 32-byte secret that seeds a peer's [`MentalDealer`] for one room: every key, shuffle
/// and proof nonce of the peer's hands derives from it. Drawn fresh from the OS CSPRNG per
/// room ([`from_os`](Self::from_os)); never cloned, printed or logged, and wiped on drop.
pub struct DealerSeed([u8; 32]);

impl DealerSeed {
    /// A fresh seed from the operating system's secure random generator.
    pub fn from_os() -> Result<Self, SessionError> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| SessionError::Random(e.to_string()))?;
        Ok(DealerSeed(bytes))
    }

    /// A fixed seed, for deterministic simulator runs and tests only. Never use outside
    /// tests: anyone who knows the seed learns the peer's cards.
    #[cfg(any(test, feature = "test-support"))]
    pub fn fixed(bytes: [u8; 32]) -> Self {
        DealerSeed(bytes)
    }

    /// The dealer of `seat` in room `room`, consuming the seed.
    pub(crate) fn into_dealer(self, seat: Seat, room: [u8; 32]) -> MentalDealer {
        MentalDealer::new(seat, room, self.0)
    }
}

impl Drop for DealerSeed {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for DealerSeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DealerSeed(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_seeds_are_fresh_and_never_printed() {
        let a = DealerSeed::from_os().unwrap();
        let b = DealerSeed::from_os().unwrap();
        assert_ne!(a.0, b.0);
        assert_ne!(a.0, [0; 32]);
        assert_eq!(format!("{a:?}"), "DealerSeed(..)");
        assert_eq!(
            format!("{:?}", crate::DealerMode::Mental(b)),
            "Mental(DealerSeed(..))"
        );
    }
}
