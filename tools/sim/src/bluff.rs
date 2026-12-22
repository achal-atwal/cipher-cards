//! Seeded Bluff players and a game driver for [`Sim`].

use std::collections::BTreeMap;

use cipher_cards_bluff::{BluffAction, BluffView};
use cipher_cards_core::{Phase, Rank, Seat, SlotId};
use rand_chacha::rand_core::{Rng, SeedableRng};
use rand_chacha::ChaCha20Rng;

use crate::{Sim, SimError};

/// `seat`'s Bluff view, from its own replica and private hand.
pub fn view(sim: &Sim, seat: Seat) -> Result<BluffView, SimError> {
    postcard::from_bytes(&sim.view(seat)?).map_err(|_| SimError::Decode("bluff view"))
}

/// `seat`'s legal Bluff actions (single-card plays, pass, challenge).
pub fn legal_actions(sim: &Sim, seat: Seat) -> Result<Vec<BluffAction>, SimError> {
    sim.legal_actions(seat)?
        .iter()
        .map(|bytes| postcard::from_bytes(bytes).map_err(|_| SimError::Decode("bluff action")))
        .collect()
}

/// `seat` takes a Bluff action.
pub fn act(sim: &mut Sim, seat: Seat, action: &BluffAction) -> Result<(), SimError> {
    sim.act(seat, &action.to_bytes()?)
}

/// A seeded, deterministic Bluff player. Mostly honest: leads a rank it holds, follows with
/// matching cards, and sometimes slips in a lie, challenges or passes.
#[derive(Debug)]
pub struct BluffBot {
    rng: ChaCha20Rng,
    max_play: usize,
}

impl BluffBot {
    /// A bot for a game with `decks` packs (at most `4 * decks` cards per play).
    pub fn new(seed: u64, decks: u8) -> Self {
        BluffBot {
            rng: ChaCha20Rng::seed_from_u64(seed),
            max_play: 4 * usize::from(decks),
        }
    }

    /// Uniform-ish in `0..n` (`n > 0`); the tiny modulo bias is irrelevant for a test bot.
    fn below(&mut self, n: usize) -> usize {
        (self.rng.next_u64() % n as u64) as usize
    }

    fn pick(&mut self, slots: &[SlotId]) -> Option<SlotId> {
        (!slots.is_empty()).then(|| slots[self.below(slots.len())])
    }

    /// The bot's move, chosen only from what `view` shows its seat.
    pub fn choose(&mut self, view: &BluffView) -> BluffAction {
        let mut by_rank: BTreeMap<Rank, Vec<SlotId>> = BTreeMap::new();
        for (&slot, card) in &view.hand {
            by_rank.entry(card.rank).or_default().push(slot);
        }
        let all: Vec<SlotId> = view.hand.keys().copied().collect();
        let with_lie = |bot: &mut Self, mut slots: Vec<SlotId>, rank: Rank| {
            let others: Vec<SlotId> = all
                .iter()
                .copied()
                .filter(|s| view.hand.get(s).is_some_and(|c| c.rank != rank))
                .collect();
            if slots.len() < bot.max_play && bot.below(4) == 0 {
                if let Some(lie) = bot.pick(&others) {
                    slots.push(lie);
                }
            }
            slots
        };
        if view.leading {
            let first = self.pick(&all).and_then(|s| view.hand.get(&s).copied());
            let Some(card) = first else {
                return BluffAction::Pass;
            };
            let mut slots = by_rank.get(&card.rank).cloned().unwrap_or_default();
            slots.truncate(self.max_play);
            let slots = with_lie(self, slots, card.rank);
            return BluffAction::Lead {
                rank: card.rank,
                slots,
            };
        }
        if view.final_play {
            return if self.below(2) == 0 {
                BluffAction::Challenge
            } else {
                BluffAction::Pass
            };
        }
        let Some(claim) = view.claim else {
            return BluffAction::Pass;
        };
        match by_rank.get(&claim) {
            Some(matching) if self.below(6) != 0 => {
                let mut slots = matching.clone();
                slots.truncate(self.max_play);
                BluffAction::Play {
                    slots: with_lie(self, slots, claim),
                }
            }
            _ => match self.below(10) {
                0..=2 => BluffAction::Challenge,
                3..=5 => match self.pick(&all) {
                    Some(lie) => BluffAction::Play { slots: vec![lie] },
                    None => BluffAction::Pass,
                },
                _ => BluffAction::Pass,
            },
        }
    }
}

/// What happened in a simulated game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameSummary {
    /// Winning seat.
    pub winner: Seat,
    /// Actions taken.
    pub moves: usize,
    /// Challenges resolved.
    pub challenges: usize,
    /// Rounds everyone passed (pile discarded unseen).
    pub passed_out: usize,
    /// Log entries at the end (all inputs, dealer reports included).
    pub entries: u64,
}

/// Plays a started Bluff game to the end, each seat choosing with `bot` from its own view
/// only. Fails if the game is not over after `max_moves` actions or if any step fails.
pub fn play(sim: &mut Sim, bot: &mut BluffBot, max_moves: usize) -> Result<GameSummary, SimError> {
    let (mut challenges, mut passed_out, mut moves) = (0, 0, 0);
    let mut last = view(sim, sim.sequencer())?;
    loop {
        if let Phase::Ended { .. } = sim.replica()?.room().phase() {
            break;
        }
        if moves == max_moves {
            return Err(SimError::Stuck(moves));
        }
        let turn = last.turn.ok_or(SimError::Decode("turn"))?;
        let action = bot.choose(&view(sim, turn)?);
        act(sim, turn, &action)?;
        moves += 1;
        let now = view(sim, sim.sequencer())?;
        if now.last_challenge != last.last_challenge {
            challenges += 1;
        }
        if now.discarded > last.discarded {
            passed_out += 1;
        }
        last = now;
    }
    Ok(GameSummary {
        winner: last.winner.ok_or(SimError::Decode("winner"))?,
        moves,
        challenges,
        passed_out,
        entries: sim.replica()?.log().len(),
    })
}
