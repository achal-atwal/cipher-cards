//! Seeded Seep players and a game driver for [`Sim`].

use cipher_cards_core::{Phase, Seat};
use cipher_cards_seep::{DealResult, SeepAction, SeepView};
use rand_chacha::rand_core::{Rng, SeedableRng};
use rand_chacha::ChaCha20Rng;

use crate::{Sim, SimError};

/// `seat`'s Seep view, from its own replica and private hand.
pub fn view(sim: &Sim, seat: Seat) -> Result<SeepView, SimError> {
    postcard::from_bytes(&sim.view(seat)?).map_err(|_| SimError::Decode("seep view"))
}

/// `seat`'s legal Seep actions.
pub fn legal_actions(sim: &Sim, seat: Seat) -> Result<Vec<SeepAction>, SimError> {
    sim.legal_actions(seat)?
        .iter()
        .map(|bytes| postcard::from_bytes(bytes).map_err(|_| SimError::Decode("seep action")))
        .collect()
}

/// `seat` takes a Seep action.
pub fn act(sim: &mut Sim, seat: Seat, action: &SeepAction) -> Result<(), SimError> {
    sim.act(seat, &action.to_bytes()?)
}

/// A seeded, deterministic Seep player choosing among the moves its own device offers:
/// usually a capture when there is one, otherwise any move.
#[derive(Debug)]
pub struct SeepBot {
    rng: ChaCha20Rng,
}

impl SeepBot {
    /// A bot drawing its choices from `seed`.
    pub fn new(seed: u64) -> Self {
        SeepBot {
            rng: ChaCha20Rng::seed_from_u64(seed),
        }
    }

    /// Uniform-ish in `0..n` (`n > 0`); the tiny modulo bias is irrelevant for a test bot.
    fn below(&mut self, n: usize) -> usize {
        (self.rng.next_u64() % n as u64) as usize
    }

    /// The bot's move among `legal` (non-empty).
    pub fn choose(&mut self, legal: &[SeepAction]) -> Option<SeepAction> {
        let captures: Vec<&SeepAction> = legal
            .iter()
            .filter(|a| matches!(a, SeepAction::Capture { .. }))
            .collect();
        if !captures.is_empty() && self.below(3) != 0 {
            return Some(captures[self.below(captures.len())].clone());
        }
        (!legal.is_empty()).then(|| legal[self.below(legal.len())].clone())
    }
}

/// What a simulated Seep game (a match of one or more deals) looked like.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeepSummary {
    /// Actions taken.
    pub moves: usize,
    /// Deals played to the end and scored, the last one included.
    pub deals: u32,
    /// Deals thrown in because the bidder held no card above 8.
    pub redeals: u32,
    /// Every scored deal's result, in order; the last one ended the game.
    pub results: Vec<DealResult>,
    /// Log entries at the end (all inputs, dealer reports included).
    pub entries: u64,
}

/// Plays a started Seep game (every deal of the match, redeals included) to the end, each seat choosing with `bot`
/// from its own legal moves only. `each` runs before every move. Fails if the game is not
/// over after `max_moves` actions or if any step fails.
pub fn play(
    sim: &mut Sim,
    bot: &mut SeepBot,
    max_moves: usize,
    mut each: impl FnMut(&Sim) -> Result<(), SimError>,
) -> Result<SeepSummary, SimError> {
    let mut moves = 0;
    let mut redeals = 0;
    let mut results = Vec::new();
    let mut hand = sim.replica()?.room().hand_number();
    loop {
        if let Phase::Ended { .. } = sim.replica()?.room().phase() {
            break;
        }
        if moves == max_moves {
            return Err(SimError::Stuck(moves));
        }
        each(sim)?;
        let turn = view(sim, sim.sequencer())?
            .turn
            .ok_or(SimError::Decode("turn"))?;
        let action = bot
            .choose(&legal_actions(sim, turn)?)
            .ok_or(SimError::Decode("legal actions"))?;
        act(sim, turn, &action)?;
        moves += 1;
        let now = sim.replica()?.room().hand_number();
        if now != hand {
            hand = now;
            let next = view(sim, sim.sequencer())?;
            match next.last_deal {
                Some(scored) if results.last() != Some(&scored) => results.push(scored),
                _ => redeals += 1,
            }
        }
    }
    let end = view(sim, sim.sequencer())?;
    results.push(end.result.ok_or(SimError::Decode("seep result"))?);
    Ok(SeepSummary {
        moves,
        deals: u32::try_from(results.len()).unwrap_or(u32::MAX),
        redeals,
        results,
        entries: sim.replica()?.log().len(),
    })
}
