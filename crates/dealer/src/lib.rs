//! The [`Dealer`] trait and shared dealing types (FR-20).
//!
//! A dealer turns the room's [`DealerTask`](cipher_cards_core::DealerTask)s into cards: it sets
//! up and shuffles a deck per hand, deals slots privately to a seat, reveals public slots
//! and opens cards a seat owns. It is synchronous and message-driven: the session feeds it
//! [`DealerInput`]s and routes the [`DealerOutput`]s (dealer messages to the other peers,
//! private cards to their seat, and the finished task's public cards as a
//! `DealerDone` room input). No I/O, threads or async; an async wrapper belongs in
//! `session`.
//!
//! [`DealtSlots`] tracks which slots are dealt to whom and turns a task into the four
//! dealing operations ([`DealOp`]); dealers share it so they validate tasks identically.
//!
//! The `insecure-test-dealer` feature exposes `InsecureTestDealer`, a seeded central dealer
//! that sees every card. It is **not secure** and exists for tests and the simulator only.

mod dealer;
mod error;
#[cfg(any(test, feature = "insecure-test-dealer"))]
mod insecure;
mod slots;
#[cfg(test)]
mod tests;

pub use dealer::{Dealer, DealerInput, DealerMsg, DealerOutput, HandSetup};
pub use error::DealError;
#[cfg(any(test, feature = "insecure-test-dealer"))]
pub use insecure::InsecureTestDealer;
pub use slots::{DealOp, DealtSlots, SlotState};
