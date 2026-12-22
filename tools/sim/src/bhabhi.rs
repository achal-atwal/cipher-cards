//! Seeded Bhabhi players and a game driver for [`Sim`].

use cipher_cards_bhabhi::{BhabhiAction, BhabhiView, Step, TrickEnd};
use cipher_cards_core::{Phase, Seat};
use rand_chacha::rand_core::{Rng, SeedableRng};
use rand_chacha::ChaCha20Rng;

use crate::{Sim, SimError};

/// `seat`'s Bhabhi view, from its own replica and private hand.
pub fn view(sim: &Sim, seat: Seat) -> Result<BhabhiView, SimError> {
    postcard::from_bytes(&sim.view(seat)?).map_err(|_| SimError::Decode("bhabhi view"))
}

/// `seat`'s legal Bhabhi actions.
pub fn legal_actions(sim: &Sim, seat: Seat) -> Result<Vec<BhabhiAction>, SimError> {
    sim.legal_actions(seat)?
        .iter()
        .map(|bytes| postcard::from_bytes(bytes).map_err(|_| SimError::Decode("bhabhi action")))
        .collect()
}

/// `seat` takes a Bhabhi action.
pub fn act(sim: &mut Sim, seat: Seat, action: &BhabhiAction) -> Result<(), SimError> {
    sim.act(seat, &action.to_bytes()?)
}

/// A seeded, deterministic Bhabhi player choosing among the moves its own device offers.
/// Mostly sensible (lead low, follow under the highest card, throw the highest card as a
/// thulla), sometimes any legal move.
#[derive(Debug)]
pub struct BhabhiBot {
    rng: ChaCha20Rng,
}

impl BhabhiBot {
    /// A bot drawing its choices from `seed`.
    pub fn new(seed: u64) -> Self {
        BhabhiBot {
            rng: ChaCha20Rng::seed_from_u64(seed),
        }
    }

    /// Uniform-ish in `0..n` (`n > 0`); the tiny modulo bias is irrelevant for a test bot.
    fn below(&mut self, n: usize) -> usize {
        (self.rng.next_u64() % n as u64) as usize
    }

    /// The bot's move among `legal`, using only what `view` shows its seat.
    pub fn choose(&mut self, view: &BhabhiView, legal: &[BhabhiAction]) -> Option<BhabhiAction> {
        if legal.is_empty() {
            return None;
        }
        let card = |a: &BhabhiAction| match a {
            BhabhiAction::Play(slot) => view.hand.get(slot).copied(),
            BhabhiAction::Draw(_) | BhabhiAction::Take => None,
        };
        let value = |a: &BhabhiAction| card(a).map_or(0, |c| c.rank.value());
        if legal.contains(&BhabhiAction::Take) && self.below(4) == 0 {
            return Some(BhabhiAction::Take);
        }
        let legal: Vec<BhabhiAction> = legal
            .iter()
            .filter(|a| **a != BhabhiAction::Take)
            .cloned()
            .collect();
        let legal = legal.as_slice();
        if self.below(5) == 0 {
            return Some(legal[self.below(legal.len())].clone());
        }
        let pick = match (view.step, view.led) {
            (Step::Lead, _) => legal.iter().min_by_key(|a| value(a)),
            (Step::Follow, Some(led)) => {
                let top = view
                    .trick
                    .iter()
                    .filter(|p| p.card.suit == led)
                    .map(|p| p.card.rank.value())
                    .max()
                    .unwrap_or(0);
                let follows = legal
                    .iter()
                    .filter(|a| card(a).is_some_and(|c| c.suit == led));
                follows
                    .clone()
                    .filter(|a| value(a) < top)
                    .max_by_key(|a| value(a))
                    .or_else(|| follows.min_by_key(|a| value(a)))
                    .or_else(|| legal.iter().max_by_key(|a| value(a)))
            }
            _ => None,
        };
        Some(pick.unwrap_or(&legal[self.below(legal.len())]).clone())
    }
}

/// What a simulated Bhabhi game looked like.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BhabhiSummary {
    /// The last player holding cards.
    pub loser: Seat,
    /// Seats that got away, in order.
    pub away: Vec<Seat>,
    /// Actions taken.
    pub moves: usize,
    /// Tricks finished.
    pub tricks: u16,
    /// Tricks stopped by a thulla and picked up.
    pub pickups: usize,
    /// Leads drawn from the next player's hand.
    pub draws: usize,
    /// Leads the dealers picked from the waste pile.
    pub waste_draws: usize,
    /// Whole hands taken (host option `take_hand`).
    pub takes: usize,
    /// Log entries at the end (all inputs, dealer reports included).
    pub entries: u64,
}

/// The seat that may act: the one the view names, or at the opening the first seat whose own
/// device offers the A♠.
fn mover(sim: &Sim, public: &BhabhiView) -> Result<Seat, SimError> {
    if let Some(turn) = public.turn {
        return Ok(turn);
    }
    for &seat in public.hand_sizes.keys() {
        if !legal_actions(sim, seat)?.is_empty() {
            return Ok(seat);
        }
    }
    Err(SimError::Decode("no seat may act"))
}

/// Plays a started Bhabhi game to the end, each seat choosing with `bot` from its own legal
/// moves only. `each` runs before every move. Fails if the game is not over after
/// `max_moves` actions or if any step fails.
pub fn play(
    sim: &mut Sim,
    bot: &mut BhabhiBot,
    max_moves: usize,
    mut each: impl FnMut(&Sim) -> Result<(), SimError>,
) -> Result<BhabhiSummary, SimError> {
    let (mut moves, mut pickups, mut draws, mut waste_draws, mut takes) = (0, 0, 0, 0, 0);
    let mut last = view(sim, sim.sequencer())?;
    loop {
        if let Phase::Ended { .. } = sim.replica()?.room().phase() {
            break;
        }
        if moves == max_moves {
            return Err(SimError::Stuck(moves));
        }
        each(sim)?;
        let seat = mover(sim, &last)?;
        let action = bot
            .choose(&view(sim, seat)?, &legal_actions(sim, seat)?)
            .ok_or(SimError::Decode("legal actions"))?;
        let drew = matches!(action, BhabhiAction::Draw(_));
        draws += usize::from(drew);
        takes += usize::from(action == BhabhiAction::Take);
        act(sim, seat, &action)?;
        moves += 1;
        let now = view(sim, sim.sequencer())?;
        waste_draws += usize::from(!drew && now.drawn_lead && now.trick.len() == 1);
        if now.tricks != last.tricks {
            if let Some(TrickEnd::PickedUp { .. }) = now.last_trick.as_ref().map(|t| t.end) {
                pickups += 1;
            }
        }
        last = now;
    }
    Ok(BhabhiSummary {
        loser: last.loser.ok_or(SimError::Decode("bhabhi loser"))?,
        away: last.away.clone(),
        moves,
        tricks: last.tricks,
        pickups,
        draws,
        waste_draws,
        takes,
        entries: sim.replica()?.log().len(),
    })
}
