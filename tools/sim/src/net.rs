//! In-memory transport: one FIFO inbox per seat; packets to a disconnected seat are lost.

use std::collections::{BTreeMap, VecDeque};

use cipher_cards_core::{Card, Seat, SeatSet, SlotId};

/// What travels between peers.
#[derive(Clone, PartialEq, Eq)]
pub enum Packet {
    /// An actor's signed envelope, sent to the sequencer for ordering.
    Submit(Vec<u8>),
    /// An envelope the sequencer accepted, rebroadcast to every other peer.
    Envelope(Vec<u8>),
    /// A card dealt face down, sent only to its owner.
    Private {
        /// Hand the card belongs to.
        hand: u32,
        /// Dealt slot.
        slot: SlotId,
        /// The card.
        card: Card,
    },
    /// A face-down card left its holder's hand (a transfer), sent only to that holder.
    Released {
        /// Hand the card belongs to.
        hand: u32,
        /// The slot.
        slot: SlotId,
    },
}

impl std::fmt::Debug for Packet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Packet::Submit(b) => write!(f, "Submit({} bytes)", b.len()),
            Packet::Envelope(b) => write!(f, "Envelope({} bytes)", b.len()),
            Packet::Private { hand, slot, .. } => {
                write!(f, "Private {{ hand: {hand}, slot: {slot}, .. }}")
            }
            Packet::Released { hand, slot } => {
                write!(f, "Released {{ hand: {hand}, slot: {slot} }}")
            }
        }
    }
}

/// Delivery counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetStats {
    /// Packets placed in an inbox.
    pub delivered: u64,
    /// Packets addressed to a disconnected seat and lost.
    pub dropped: u64,
    /// `Private` packets delivered (always to the card's owner only).
    pub private: u64,
    /// `Released` packets delivered (a handed-over card leaving its giver).
    pub released: u64,
}

/// The in-memory network of one room.
#[derive(Debug, Default)]
pub struct Network {
    inboxes: BTreeMap<Seat, VecDeque<(Seat, Packet)>>,
    connected: SeatSet,
    stats: NetStats,
}

impl Network {
    /// A network with no peers.
    pub fn new() -> Self {
        Network::default()
    }

    /// Attaches `seat` (again); packets to it are delivered from now on.
    pub fn connect(&mut self, seat: Seat) {
        self.connected.insert(seat);
        self.inboxes.entry(seat).or_default();
    }

    /// Detaches `seat` and discards its undelivered packets.
    pub fn disconnect(&mut self, seat: Seat) {
        self.connected.remove(seat);
        self.inboxes.remove(&seat);
    }

    /// Connected seats.
    pub fn connected(&self) -> &SeatSet {
        &self.connected
    }

    /// Sends `packet` from `from` to `to`.
    pub fn send(&mut self, from: Seat, to: Seat, packet: Packet) {
        match self.inboxes.get_mut(&to) {
            Some(inbox) if self.connected.contains(to) => {
                match packet {
                    Packet::Private { .. } => self.stats.private += 1,
                    Packet::Released { .. } => self.stats.released += 1,
                    _ => {}
                }
                inbox.push_back((from, packet));
                self.stats.delivered += 1;
            }
            _ => self.stats.dropped += 1,
        }
    }

    /// Sends `packet` to every connected seat except `from`.
    pub fn broadcast(&mut self, from: Seat, packet: &Packet) {
        let targets: Vec<Seat> = self.connected.iter().filter(|&s| s != from).collect();
        for to in targets {
            self.send(from, to, packet.clone());
        }
    }

    /// The next packet for the lowest seat with mail, if any.
    pub fn receive(&mut self) -> Option<(Seat, Seat, Packet)> {
        self.inboxes
            .iter_mut()
            .find_map(|(&to, inbox)| inbox.pop_front().map(|(from, packet)| (to, from, packet)))
    }

    /// Delivery counters so far.
    pub fn stats(&self) -> NetStats {
        self.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivers_in_order_and_drops_to_disconnected_seats() {
        let mut net = Network::new();
        net.connect(Seat(0));
        net.connect(Seat(1));
        net.broadcast(Seat(0), &Packet::Envelope(vec![1]));
        net.send(Seat(0), Seat(1), Packet::Envelope(vec![2]));
        net.send(Seat(0), Seat(2), Packet::Envelope(vec![3]));
        assert_eq!(
            net.receive(),
            Some((Seat(1), Seat(0), Packet::Envelope(vec![1])))
        );
        assert_eq!(
            net.receive(),
            Some((Seat(1), Seat(0), Packet::Envelope(vec![2])))
        );
        assert_eq!(net.receive(), None);
        net.send(Seat(0), Seat(1), Packet::Envelope(vec![4]));
        net.disconnect(Seat(1));
        assert_eq!(net.receive(), None);
        assert_eq!(
            net.stats(),
            NetStats {
                delivered: 3,
                dropped: 1,
                private: 0,
                released: 0,
            }
        );
    }
}
