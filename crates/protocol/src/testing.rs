//! Test support (crate tests, or the `test-support` feature): deterministic signing keys
//! and display names. Never use these keys outside tests.

use cipher_cards_core::DisplayName;
use ed25519_dalek::SigningKey;

/// A fixed Ed25519 key derived from `seed` (BLAKE3, own context); the same on every run.
pub fn test_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&blake3::derive_key(
        "cipher-cards v1 protocol test key",
        &[seed],
    ))
}

/// The display name "Player `seed`", for the seat whose key is [`test_key`]`(seed)`.
pub fn test_name(seed: u8) -> DisplayName {
    match DisplayName::new(&format!("Player {seed}")) {
        Ok(name) => name,
        Err(_) => unreachable!("\"Player <u8>\" is a valid display name"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_deterministic_and_distinct() {
        assert_eq!(test_key(1).to_bytes(), test_key(1).to_bytes());
        assert_ne!(test_key(1).verifying_key(), test_key(2).verifying_key());
    }
}
