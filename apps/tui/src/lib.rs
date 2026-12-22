//! The CipherCards terminal app (architecture §9): Home, Create, Join, the Lobby, the game
//! table, the results and sound over `cipher-cards-net`, on the LAN or over the internet.
//!
//! - [`app`]: the state and key handling, with no terminal or network, so it is tested
//!   directly; it emits [`app::Effect`]s.
//! - [`backend`]: a tokio task owning the room's node and the LAN browser (and finding room
//!   codes on the LAN, then online); the UI talks to it over channels ([`backend::Request`], [`backend::Update`]).
//! - [`settings`]: the room settings form, with the shared shuffle presets.
//! - [`table`]: each game's table (Bluff, Seep), picked by the room's game id, with box-drawn
//!   cards and the players around the table.
//! - [`view`]: draws the state with Ratatui.
//! - [`clipboard`]: copies the room or invite code with the OSC 52 escape.
//! - [`look`]: the no-colour and ASCII fallbacks, applied to each drawn frame.
//! - [`links`]: makes the rules sources' URLs clickable with the OSC 8 escape.
//! - [`sound`]: the sound effects (played with the `sound` feature).
//! - [`bot`]: a scripted player, for the multi-process tests (`cipher-cards-bot`).
//!
//! The games come from `cipher-cards-registry`, so a new game shows up without changes here.

pub mod app;
pub mod backend;
pub mod bot;
pub mod clipboard;
pub mod links;
pub mod look;
pub mod settings;
pub mod sound;
pub mod table;
#[cfg(test)]
mod tests;
pub mod view;
