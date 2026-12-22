//! [`InsecureTestDealer`]: a seeded central dealer for tests and the simulator. NOT SECURE.

use std::fmt;

use cipher_cards_core::{Card, DealerTask, Revealed, Seat};
use rand_chacha::rand_core::{Rng, SeedableRng};
use rand_chacha::ChaCha20Rng;

use crate::{
    DealError, DealOp, Dealer, DealerInput, DealerMsg, DealerOutput, DealtSlots, HandSetup,
};

/// A deterministic dealer that holds the whole shuffled deck in plaintext.
///
/// **Not secure.** Whoever runs it sees every card, and anyone who knows the seed can
/// predict every hand. Use it only in tests, the simulator and local development, never in
/// a real game; trustless dealing is `dealer-mental` (M2).
///
/// Hand `n` is shuffled with ChaCha20 seeded by the dealer seed on stream `n` (Fisher–Yates,
/// unbiased integer sampling), so a seed and hand number fix the order regardless of what
/// happened in earlier hands. Every task completes within one [`Dealer::handle`] call; it
/// sends and accepts no dealer messages.
pub struct InsecureTestDealer {
    seed: [u8; 32],
    hand: Option<Hand>,
}

struct Hand {
    order: Vec<Card>,
    slots: DealtSlots,
}

impl InsecureTestDealer {
    /// A dealer whose shuffles are fixed by `seed`.
    pub fn new(seed: [u8; 32]) -> Self {
        InsecureTestDealer { seed, hand: None }
    }

    fn shuffle(&self, setup: &HandSetup) -> Vec<Card> {
        let mut rng = ChaCha20Rng::from_seed(self.seed);
        rng.set_stream(u64::from(setup.hand));
        let mut cards = setup.deck.cards();
        for i in (1..cards.len()).rev() {
            let j = below(&mut rng, i + 1);
            cards.swap(i, j);
        }
        cards
    }
}

/// The index hand `hand`'s pick `pick` chooses among `len` candidates: ChaCha20 seeded by
/// the dealer seed on stream `(pick + 1) · 2^32 + hand`, disjoint from the shuffles'.
fn pick_index(seed: [u8; 32], hand: u32, pick: u32, len: usize) -> usize {
    let mut rng = ChaCha20Rng::from_seed(seed);
    rng.set_stream((u64::from(pick) + 1) << 32 | u64::from(hand));
    below(&mut rng, len)
}

/// Uniform in `0..bound` (`bound > 0`), by rejecting the biased low range.
fn below(rng: &mut ChaCha20Rng, bound: usize) -> usize {
    let bound = bound as u64;
    let reject_below = bound.wrapping_neg() % bound;
    loop {
        let x = rng.next_u64();
        if x >= reject_below {
            // `x % bound < bound`, and `bound` came from a `usize`.
            return (x % bound) as usize;
        }
    }
}

impl fmt::Debug for InsecureTestDealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InsecureTestDealer")
            .field("hand", &self.hand.as_ref().map(|h| h.slots.setup().hand))
            .finish_non_exhaustive()
    }
}

impl Dealer for InsecureTestDealer {
    fn handle(&mut self, input: DealerInput) -> Result<Vec<DealerOutput>, DealError> {
        match input {
            DealerInput::Shuffle(setup) => {
                let order = self.shuffle(&setup);
                self.hand = Some(Hand {
                    order,
                    slots: DealtSlots::new(setup),
                });
                Ok(Vec::new())
            }
            DealerInput::Task(task) => {
                let seed = self.seed;
                let hand = self.hand.as_mut().ok_or(DealError::NoHand)?;
                let ops = hand.slots.plan(&task)?;
                if let DealerTask::Pick { pick, slots } = &task {
                    let number = hand.slots.setup().hand;
                    let slot = slots[pick_index(seed, number, *pick, slots.len())];
                    let card = hand.order[usize::from(slot.index())];
                    return Ok(vec![DealerOutput::Done(
                        [(slot, card)].into_iter().collect(),
                    )]);
                }
                let mut out = Vec::new();
                let mut public = Revealed::new();
                for op in &ops {
                    let slot = op.slot();
                    // `plan` checked the slot against the deck, whose length is `order`'s.
                    let card = hand.order[usize::from(slot.index())];
                    match *op {
                        DealOp::DealPrivate { to, .. } => out.push(DealerOutput::Private {
                            seat: to,
                            slot,
                            card,
                        }),
                        DealOp::Transfer(t) => {
                            out.push(DealerOutput::Released { seat: t.from, slot });
                            out.push(DealerOutput::Private {
                                seat: t.to,
                                slot,
                                card,
                            });
                        }
                        DealOp::RevealPublic { .. }
                        | DealOp::OpenOwned { .. }
                        | DealOp::Candidate { .. } => {
                            public.insert(slot, card);
                        }
                    }
                }
                hand.slots.apply(&ops);
                out.push(DealerOutput::Done(public));
                Ok(out)
            }
            DealerInput::Message { from, msg } => {
                self.verify(from, &msg)?;
                Ok(Vec::new())
            }
        }
    }

    fn verify(&self, from: Seat, _msg: &DealerMsg) -> Result<(), DealError> {
        Err(DealError::UnexpectedMessage(from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cipher_cards_core::{DealStep, DealerTask, DeckSpec, SeatSet, SlotId, Transfer};

    fn setup(hand: u32, deck: DeckSpec) -> HandSetup {
        HandSetup {
            hand,
            deck,
            seats: SeatSet::first_n(2),
            shuffle_rounds: Default::default(),
        }
    }

    /// Deals the whole deck face up and returns it in slot order.
    fn deal_all(seed: [u8; 32], hand: u32, deck: DeckSpec) -> Vec<Card> {
        let mut dealer = InsecureTestDealer::new(seed);
        dealer
            .handle(DealerInput::Shuffle(setup(hand, deck)))
            .unwrap();
        let task = DealerTask::Deal(deck.slots().map(DealStep::public).collect());
        let out = dealer.handle(DealerInput::Task(task)).unwrap();
        let [DealerOutput::Done(cards)] = out.as_slice() else {
            panic!("expected only Done, got {out:?}");
        };
        cards.iter().map(|(_, card)| card).collect()
    }

    #[test]
    fn shuffles_are_deterministic_permutations() {
        let a = deal_all([7; 32], 1, DeckSpec::SINGLE);
        assert_eq!(a, deal_all([7; 32], 1, DeckSpec::SINGLE));
        assert_ne!(a, deal_all([8; 32], 1, DeckSpec::SINGLE));
        assert_ne!(a, deal_all([7; 32], 2, DeckSpec::SINGLE));
        assert_ne!(a, DeckSpec::SINGLE.cards());
        let mut sorted = a.clone();
        sorted.sort();
        assert_eq!(sorted, DeckSpec::SINGLE.cards());

        let mut double = deal_all([7; 32], 1, DeckSpec::DOUBLE);
        double.sort();
        let mut expected = DeckSpec::DOUBLE.cards();
        expected.sort();
        assert_eq!(double, expected);
    }

    #[test]
    fn shuffle_is_pinned() {
        // Pins ChaCha20 + Fisher–Yates; change only on purpose.
        let first: Vec<String> = deal_all([7; 32], 1, DeckSpec::SINGLE)[..6]
            .iter()
            .map(Card::to_string)
            .collect();
        assert_eq!(first, ["J♦", "A♥", "9♦", "4♥", "K♠", "8♠"]);
    }

    #[test]
    fn rejected_inputs_change_nothing() {
        let mut dealer = InsecureTestDealer::new([1; 32]);
        let one = DealerTask::Deal(vec![DealStep::private(SlotId(0), Seat(1))]);
        assert_eq!(
            dealer.handle(DealerInput::Task(one.clone())),
            Err(DealError::NoHand)
        );
        dealer
            .handle(DealerInput::Shuffle(setup(1, DeckSpec::SINGLE)))
            .unwrap();
        let bad = DealerTask::Deal(vec![
            DealStep::private(SlotId(0), Seat(1)),
            DealStep::private(SlotId(1), Seat(9)),
        ]);
        assert_eq!(
            dealer.handle(DealerInput::Task(bad)),
            Err(DealError::UnknownSeat(Seat(9)))
        );
        let msg = DealerMsg {
            hand: 1,
            body: Vec::new(),
        };
        assert_eq!(
            dealer.handle(DealerInput::Message { from: Seat(1), msg }),
            Err(DealError::UnexpectedMessage(Seat(1)))
        );
        // Slot 0 is still undealt after the rejected task.
        let out = dealer.handle(DealerInput::Task(one)).unwrap();
        assert!(matches!(
            out.as_slice(),
            [DealerOutput::Private { seat: Seat(1), slot: SlotId(0), .. }, DealerOutput::Done(cards)]
                if cards.is_empty()
        ));
    }

    #[test]
    fn picks_choose_a_public_candidate_per_pick_number() {
        let mut dealer = InsecureTestDealer::new([4; 32]);
        dealer
            .handle(DealerInput::Shuffle(setup(1, DeckSpec::SINGLE)))
            .unwrap();
        let candidates: Vec<SlotId> = (0..20).map(SlotId).collect();
        let task = DealerTask::Deal(candidates.iter().map(|&s| DealStep::public(s)).collect());
        let out = dealer.handle(DealerInput::Task(task)).unwrap();
        let [DealerOutput::Done(faces)] = out.as_slice() else {
            panic!("expected only Done");
        };
        let mut chosen = std::collections::BTreeSet::new();
        for pick in 0..8 {
            let task = DealerTask::Pick {
                pick,
                slots: candidates.clone(),
            };
            let out = dealer.handle(DealerInput::Task(task.clone())).unwrap();
            let [DealerOutput::Done(cards)] = out.as_slice() else {
                panic!("expected only Done, got {out:?}");
            };
            assert!(task.fits(cards));
            let (slot, card) = cards.iter().next().unwrap();
            assert_eq!(faces.get(slot), Some(card));
            // The same pick gives the same choice.
            assert_eq!(dealer.handle(DealerInput::Task(task)).unwrap(), out);
            chosen.insert(slot);
        }
        assert!(chosen.len() > 1, "picks differ by number");
        let hidden = DealerTask::Pick {
            pick: 9,
            slots: vec![SlotId(30)],
        };
        assert_eq!(
            dealer.handle(DealerInput::Task(hidden)),
            Err(DealError::NotPublic(SlotId(30)))
        );
    }

    #[test]
    fn transfers_release_the_card_and_give_it_to_the_new_holder() {
        let mut dealer = InsecureTestDealer::new([2; 32]);
        dealer
            .handle(DealerInput::Shuffle(setup(1, DeckSpec::SINGLE)))
            .unwrap();
        let deal = DealerTask::Deal(vec![DealStep::private(SlotId(4), Seat(0))]);
        let out = dealer.handle(DealerInput::Task(deal)).unwrap();
        let DealerOutput::Private { card, .. } = out[0] else {
            panic!("expected the card, got {out:?}");
        };
        let give = DealerTask::Transfer(vec![Transfer::new(SlotId(4), Seat(0), Seat(1))]);
        let out = dealer.handle(DealerInput::Task(give.clone())).unwrap();
        assert_eq!(
            out,
            [
                DealerOutput::Released {
                    seat: Seat(0),
                    slot: SlotId(4)
                },
                DealerOutput::Private {
                    seat: Seat(1),
                    slot: SlotId(4),
                    card
                },
                DealerOutput::Done(Revealed::new()),
            ]
        );
        assert!(matches!(
            dealer.handle(DealerInput::Task(give)),
            Err(DealError::BadTransfer { .. })
        ));
        let open = DealerTask::Reveal(vec![SlotId(4)]);
        let out = dealer.handle(DealerInput::Task(open)).unwrap();
        assert_eq!(
            out,
            [DealerOutput::Done(
                [(SlotId(4), card)].into_iter().collect()
            )]
        );
    }

    #[test]
    fn debug_hides_cards_and_seed() {
        let mut dealer = InsecureTestDealer::new([1; 32]);
        dealer
            .handle(DealerInput::Shuffle(setup(3, DeckSpec::SINGLE)))
            .unwrap();
        assert_eq!(
            format!("{dealer:?}"),
            "InsecureTestDealer { hand: Some(3), .. }"
        );
        let task = DealerTask::Deal(vec![DealStep::private(SlotId(0), Seat(0))]);
        let out = dealer.handle(DealerInput::Task(task)).unwrap();
        assert_eq!(
            format!("{:?}", out[0]),
            "Private { seat: Seat(0), slot: SlotId(0), .. }"
        );
    }
}
