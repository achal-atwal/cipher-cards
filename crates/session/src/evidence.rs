//! [`EvidenceKind`]: what kind of dealer message a cheating kick's evidence is, to name it
//! without showing its bytes.

use cipher_cards_core::Seat;
use cipher_cards_dealer::DealerMsg;
use cipher_cards_dealer_mental::MentalMsg;

/// The kind of dealer message a
/// [`KickReason::BadDealerMessage`](cipher_cards_protocol::KickReason::BadDealerMessage) holds,
/// read from its body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EvidenceKind {
    /// The seat's public key for the hand.
    KeyShare,
    /// Its shuffle of the deck.
    Shuffle,
    /// Its decryption shares for a deal or an open.
    DecryptionShares,
    /// Its share of a random pick.
    PickShare,
    /// Cards it handed over to another seat.
    Handover,
    /// Its decryption shares of handed-over cards.
    HeldShares,
    /// A body that is no mental-poker dealer message.
    Unreadable,
}

impl EvidenceKind {
    /// The kind of the dealer message `body` (from any seat, for any hand).
    pub fn of(body: &[u8]) -> Self {
        let msg = DealerMsg {
            hand: 0,
            body: body.to_vec(),
        };
        match MentalMsg::from_dealer_msg(Seat(0), &msg) {
            Ok(MentalMsg::KeyShare(_)) => EvidenceKind::KeyShare,
            Ok(MentalMsg::Shuffle(_)) => EvidenceKind::Shuffle,
            Ok(MentalMsg::Shares(_)) => EvidenceKind::DecryptionShares,
            Ok(MentalMsg::Pick(_)) => EvidenceKind::PickShare,
            Ok(MentalMsg::Transfer(_)) => EvidenceKind::Handover,
            Ok(MentalMsg::HeldShares(_)) => EvidenceKind::HeldShares,
            Err(_) => EvidenceKind::Unreadable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cipher_cards_dealer_mental::{SharesMsg, TransferMsg};

    #[test]
    fn kinds_come_from_the_body() {
        let body = |msg: MentalMsg| msg.to_dealer_msg(Seat(1), 3).unwrap().body;
        let shares = || SharesMsg { shares: Vec::new() };
        assert_eq!(
            EvidenceKind::of(&body(MentalMsg::Shares(shares()))),
            EvidenceKind::DecryptionShares
        );
        assert_eq!(
            EvidenceKind::of(&body(MentalMsg::HeldShares(shares()))),
            EvidenceKind::HeldShares
        );
        let transfer = MentalMsg::Transfer(TransferMsg {
            handovers: Vec::new(),
        });
        assert_eq!(EvidenceKind::of(&body(transfer)), EvidenceKind::Handover);
        let mut trailing = body(MentalMsg::Shares(shares()));
        trailing.push(0);
        assert_eq!(EvidenceKind::of(&trailing), EvidenceKind::Unreadable);
        assert_eq!(EvidenceKind::of(&[0xff; 4]), EvidenceKind::Unreadable);
    }
}
