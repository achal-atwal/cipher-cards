//! [`DealtSlots`]: which slots of the hand's deck are dealt, and to whom.

use std::collections::{BTreeMap, BTreeSet};

use cipher_cards_core::{DealTarget, DealerTask, Seat, SlotId, Transfer};

use crate::{DealError, HandSetup};

/// Where a dealt slot is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlotState {
    /// Face down, known only to this seat.
    Private(Seat),
    /// Face up, known to everyone.
    Public,
}

/// One dealing operation; a [`DealerTask`] is a sequence of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DealOp {
    /// Deal an undealt slot face down to `to`.
    DealPrivate {
        /// Slot.
        slot: SlotId,
        /// Recipient.
        to: Seat,
    },
    /// Deal an undealt slot face up.
    RevealPublic {
        /// Slot.
        slot: SlotId,
    },
    /// Open a slot `owner` holds face down (Bluff challenge, showdown).
    OpenOwned {
        /// Slot.
        slot: SlotId,
        /// Its holder.
        owner: Seat,
    },
    /// A face-up slot a [`DealerTask::Pick`] may choose; it stays public.
    Candidate {
        /// Slot.
        slot: SlotId,
    },
    /// Move a slot `from` holds face down to `to` ([`DealerTask::Transfer`]); it stays
    /// face down.
    Transfer(Transfer),
}

impl DealOp {
    /// The slot this operation acts on.
    pub fn slot(&self) -> SlotId {
        match *self {
            DealOp::DealPrivate { slot, .. }
            | DealOp::RevealPublic { slot }
            | DealOp::OpenOwned { slot, .. }
            | DealOp::Candidate { slot } => slot,
            DealOp::Transfer(t) => t.slot,
        }
    }

    /// Whether the card becomes public.
    pub fn is_public(&self) -> bool {
        !matches!(self, DealOp::DealPrivate { .. } | DealOp::Transfer(_))
    }
}

/// The dealt slots of one hand. Validates tasks the same way for every dealer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DealtSlots {
    setup: HandSetup,
    slots: BTreeMap<SlotId, SlotState>,
}

impl DealtSlots {
    /// Nothing dealt yet.
    pub fn new(setup: HandSetup) -> Self {
        DealtSlots {
            setup,
            slots: BTreeMap::new(),
        }
    }

    /// The hand.
    pub fn setup(&self) -> &HandSetup {
        &self.setup
    }

    /// Where `slot` is, if dealt.
    pub fn get(&self, slot: SlotId) -> Option<SlotState> {
        self.slots.get(&slot).copied()
    }

    /// The operations for `task`, in task order, without changing anything. A
    /// [`DealerTask::Deal`] step must name an undealt slot in the deck and, if private, a
    /// seat in the hand; a [`DealerTask::Reveal`] slot must be held face down by a seat; a
    /// [`DealerTask::Pick`] needs at least one candidate, each already public; a
    /// [`DealerTask::Transfer`] slot must be held face down by its `from` seat and go to
    /// another seat of the hand. A slot may appear only once per task.
    pub fn plan(&self, task: &DealerTask) -> Result<Vec<DealOp>, DealError> {
        let mut seen = BTreeSet::new();
        match task {
            DealerTask::Deal(steps) => steps
                .iter()
                .map(|step| {
                    self.setup.deck.card_at(step.slot)?;
                    if self.slots.contains_key(&step.slot) || !seen.insert(step.slot) {
                        return Err(DealError::AlreadyDealt(step.slot));
                    }
                    Ok(match step.to {
                        DealTarget::Seat(to) if self.setup.seats.contains(to) => {
                            DealOp::DealPrivate {
                                slot: step.slot,
                                to,
                            }
                        }
                        DealTarget::Seat(to) => return Err(DealError::UnknownSeat(to)),
                        DealTarget::Public => DealOp::RevealPublic { slot: step.slot },
                    })
                })
                .collect(),
            DealerTask::Reveal(slots) => slots
                .iter()
                .map(|&slot| match self.slots.get(&slot) {
                    Some(&SlotState::Private(owner)) if seen.insert(slot) => {
                        Ok(DealOp::OpenOwned { slot, owner })
                    }
                    Some(_) => Err(DealError::AlreadyPublic(slot)),
                    None => Err(DealError::NotDealt(slot)),
                })
                .collect(),
            DealerTask::Pick { slots, .. } => {
                if slots.is_empty() {
                    return Err(DealError::NotPublic(SlotId(0)));
                }
                slots
                    .iter()
                    .map(|&slot| match self.slots.get(&slot) {
                        Some(SlotState::Public) if seen.insert(slot) => {
                            Ok(DealOp::Candidate { slot })
                        }
                        _ => Err(DealError::NotPublic(slot)),
                    })
                    .collect()
            }
            DealerTask::Transfer(moves) => moves
                .iter()
                .map(|&t| {
                    let held = self.slots.get(&t.slot) == Some(&SlotState::Private(t.from));
                    let to_ok = t.to != t.from && self.setup.seats.contains(t.to);
                    if held && to_ok && seen.insert(t.slot) {
                        Ok(DealOp::Transfer(t))
                    } else {
                        Err(DealError::BadTransfer {
                            slot: t.slot,
                            from: t.from,
                            to: t.to,
                        })
                    }
                })
                .collect(),
        }
    }

    /// Records planned operations as done.
    pub fn apply(&mut self, ops: &[DealOp]) {
        for op in ops {
            let state = match *op {
                DealOp::DealPrivate { to, .. } | DealOp::Transfer(Transfer { to, .. }) => {
                    SlotState::Private(to)
                }
                DealOp::RevealPublic { .. }
                | DealOp::OpenOwned { .. }
                | DealOp::Candidate { .. } => SlotState::Public,
            };
            self.slots.insert(op.slot(), state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cipher_cards_core::{DealStep, DeckError, DeckSpec, SeatSet};

    fn slots() -> DealtSlots {
        DealtSlots::new(HandSetup {
            hand: 1,
            deck: DeckSpec::SINGLE,
            seats: SeatSet::first_n(2),
            shuffle_rounds: Default::default(),
        })
    }

    #[test]
    fn plans_the_four_operations() {
        let mut s = slots();
        let deal = DealerTask::Deal(vec![
            DealStep::private(SlotId(0), Seat(1)),
            DealStep::public(SlotId(1)),
        ]);
        let ops = s.plan(&deal).unwrap();
        assert_eq!(
            ops,
            [
                DealOp::DealPrivate {
                    slot: SlotId(0),
                    to: Seat(1)
                },
                DealOp::RevealPublic { slot: SlotId(1) },
            ]
        );
        assert!(s.get(SlotId(0)).is_none(), "plan changes nothing");
        s.apply(&ops);
        assert_eq!(s.get(SlotId(0)), Some(SlotState::Private(Seat(1))));
        assert_eq!(s.get(SlotId(1)), Some(SlotState::Public));

        let open = DealerTask::Reveal(vec![SlotId(0)]);
        let ops = s.plan(&open).unwrap();
        assert_eq!(
            ops,
            [DealOp::OpenOwned {
                slot: SlotId(0),
                owner: Seat(1)
            }]
        );
        s.apply(&ops);
        assert_eq!(s.get(SlotId(0)), Some(SlotState::Public));

        let pick = DealerTask::Pick {
            pick: 0,
            slots: vec![SlotId(1), SlotId(0)],
        };
        let ops = s.plan(&pick).unwrap();
        assert_eq!(
            ops,
            [
                DealOp::Candidate { slot: SlotId(1) },
                DealOp::Candidate { slot: SlotId(0) }
            ]
        );
        s.apply(&ops);
        assert_eq!(s.get(SlotId(1)), Some(SlotState::Public));
        let twice = DealerTask::Pick {
            pick: 1,
            slots: vec![SlotId(1), SlotId(1)],
        };
        assert_eq!(s.plan(&twice), Err(DealError::NotPublic(SlotId(1))));
    }

    #[test]
    fn transfers_move_a_held_slot_to_another_seat() {
        let mut s = slots();
        s.apply(&[
            DealOp::DealPrivate {
                slot: SlotId(0),
                to: Seat(0),
            },
            DealOp::RevealPublic { slot: SlotId(1) },
        ]);
        let give = |slot, from, to| {
            DealerTask::Transfer(vec![Transfer::new(SlotId(slot), Seat(from), Seat(to))])
        };
        let ops = s.plan(&give(0, 0, 1)).unwrap();
        assert_eq!(
            ops,
            [DealOp::Transfer(Transfer::new(SlotId(0), Seat(0), Seat(1)))]
        );
        assert!(!ops[0].is_public());
        let bad = |slot, from, to| {
            Err(DealError::BadTransfer {
                slot: SlotId(slot),
                from: Seat(from),
                to: Seat(to),
            })
        };
        assert_eq!(s.plan(&give(0, 1, 0)), bad(0, 1, 0), "not the holder");
        assert_eq!(s.plan(&give(0, 0, 0)), bad(0, 0, 0), "to itself");
        assert_eq!(s.plan(&give(0, 0, 5)), bad(0, 0, 5), "outside the hand");
        assert_eq!(s.plan(&give(1, 0, 1)), bad(1, 0, 1), "a public slot");
        assert_eq!(s.plan(&give(2, 0, 1)), bad(2, 0, 1), "an undealt slot");
        let twice = DealerTask::Transfer(vec![
            Transfer::new(SlotId(0), Seat(0), Seat(1)),
            Transfer::new(SlotId(0), Seat(0), Seat(1)),
        ]);
        assert_eq!(s.plan(&twice), bad(0, 0, 1));
        s.apply(&ops);
        assert_eq!(s.get(SlotId(0)), Some(SlotState::Private(Seat(1))));
        assert!(s.plan(&give(0, 1, 0)).is_ok(), "and back again");
        assert_eq!(
            s.plan(&DealerTask::Reveal(vec![SlotId(0)])).unwrap(),
            [DealOp::OpenOwned {
                slot: SlotId(0),
                owner: Seat(1)
            }]
        );
    }

    #[test]
    fn rejects_invalid_tasks() {
        let mut s = slots();
        s.apply(&[DealOp::DealPrivate {
            slot: SlotId(0),
            to: Seat(0),
        }]);
        let deal = |steps: Vec<DealStep>| s.plan(&DealerTask::Deal(steps));
        assert_eq!(
            deal(vec![DealStep::public(SlotId(0))]),
            Err(DealError::AlreadyDealt(SlotId(0)))
        );
        assert_eq!(
            deal(vec![
                DealStep::public(SlotId(1)),
                DealStep::public(SlotId(1))
            ]),
            Err(DealError::AlreadyDealt(SlotId(1)))
        );
        assert_eq!(
            deal(vec![DealStep::private(SlotId(1), Seat(5))]),
            Err(DealError::UnknownSeat(Seat(5)))
        );
        assert_eq!(
            deal(vec![DealStep::public(SlotId(52))]),
            Err(DealError::Deck(DeckError::SlotOutOfRange {
                slot: SlotId(52),
                len: 52
            }))
        );
        let pick = |slots: Vec<SlotId>| s.plan(&DealerTask::Pick { pick: 0, slots });
        assert_eq!(pick(vec![]), Err(DealError::NotPublic(SlotId(0))));
        assert_eq!(pick(vec![SlotId(0)]), Err(DealError::NotPublic(SlotId(0))));
        assert_eq!(pick(vec![SlotId(1)]), Err(DealError::NotPublic(SlotId(1))));
        let reveal = |slots: Vec<SlotId>| s.plan(&DealerTask::Reveal(slots));
        assert_eq!(reveal(vec![SlotId(1)]), Err(DealError::NotDealt(SlotId(1))));
        assert_eq!(
            reveal(vec![SlotId(0), SlotId(0)]),
            Err(DealError::AlreadyPublic(SlotId(0)))
        );
    }
}
