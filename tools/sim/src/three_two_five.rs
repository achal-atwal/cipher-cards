//! Seeded 3-2-5 players and a match driver for [`Sim`].

use cipher_cards_core::{Card, Phase, Seat, Suit};
use cipher_cards_three_two_five::{MatchScore, Step, ThreeTwoFiveAction, ThreeTwoFiveView, TRICKS};
use rand_chacha::rand_core::{Rng, SeedableRng};
use rand_chacha::ChaCha20Rng;

use crate::{Sim, SimError};

/// `seat`'s 3-2-5 view, from its own replica and private hand.
pub fn view(sim: &Sim, seat: Seat) -> Result<ThreeTwoFiveView, SimError> {
    postcard::from_bytes(&sim.view(seat)?).map_err(|_| SimError::Decode("3-2-5 view"))
}

/// `seat`'s legal 3-2-5 actions.
pub fn legal_actions(sim: &Sim, seat: Seat) -> Result<Vec<ThreeTwoFiveAction>, SimError> {
    sim.legal_actions(seat)?
        .iter()
        .map(|bytes| postcard::from_bytes(bytes).map_err(|_| SimError::Decode("3-2-5 action")))
        .collect()
}

/// `seat` takes a 3-2-5 action.
pub fn act(sim: &mut Sim, seat: Seat, action: &ThreeTwoFiveAction) -> Result<(), SimError> {
    sim.act(seat, &action.to_bytes()?)
}

/// A seeded, deterministic 3-2-5 player choosing among the moves its own device offers.
/// Mostly sensible (name the longest suit, lead high, win cheaply or throw low), sometimes
/// any legal move.
#[derive(Debug)]
pub struct ThreeTwoFiveBot {
    rng: ChaCha20Rng,
}

impl ThreeTwoFiveBot {
    /// A bot drawing its choices from `seed`.
    pub fn new(seed: u64) -> Self {
        ThreeTwoFiveBot {
            rng: ChaCha20Rng::seed_from_u64(seed),
        }
    }

    /// Uniform-ish in `0..n` (`n > 0`); the tiny modulo bias is irrelevant for a test bot.
    fn below(&mut self, n: usize) -> usize {
        (self.rng.next_u64() % n as u64) as usize
    }

    /// The bot's move among `legal`, using only what `view` shows its seat.
    pub fn choose(
        &mut self,
        view: &ThreeTwoFiveView,
        legal: &[ThreeTwoFiveAction],
    ) -> Option<ThreeTwoFiveAction> {
        if legal.is_empty() {
            return None;
        }
        if self.below(5) == 0 {
            return Some(legal[self.below(legal.len())].clone());
        }
        match view.step {
            Step::Trump => {
                let longest = Suit::ALL
                    .into_iter()
                    .max_by_key(|&s| view.hand.values().filter(|c| c.suit == s).count())?;
                return Some(ThreeTwoFiveAction::Trump(longest));
            }
            Step::Pull => return Some(legal[self.below(legal.len())].clone()),
            _ => {}
        }
        let card = |a: &ThreeTwoFiveAction| match a {
            ThreeTwoFiveAction::Play(slot) | ThreeTwoFiveAction::Give(slot) => {
                view.hand.get(slot).copied()
            }
            _ => None,
        };
        if view.step == Step::Give {
            // The lowest card outside trump.
            return legal
                .iter()
                .min_by_key(|a| card(a).map(|c| (Some(c.suit) == view.trump, c.rank.value())))
                .cloned();
        }
        let strength = |c: Card| match c.suit {
            s if Some(s) == view.trump => 20 + c.rank.value(),
            s if Some(s) == view.led => c.rank.value(),
            _ => 0,
        };
        let value = |a: &ThreeTwoFiveAction| card(a).map_or(0, |c| c.rank.value());
        let pick = match view.trick.iter().map(|p| strength(p.card)).max() {
            None => legal.iter().max_by_key(|a| value(a)),
            Some(best) => legal
                .iter()
                .filter(|a| card(a).is_some_and(|c| strength(c) > best))
                .min_by_key(|a| card(a).map_or(0, strength))
                .or_else(|| legal.iter().min_by_key(|a| value(a))),
        };
        Some(pick.unwrap_or(&legal[0]).clone())
    }
}

/// What a simulated 3-2-5 match looked like.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreeTwoFiveSummary {
    /// The match at its end.
    pub score: MatchScore,
    /// Actions taken.
    pub moves: usize,
    /// Cards due to be pulled at the start of the deals.
    pub due: usize,
    /// Cards pulled (each followed by one given back).
    pub pulled: usize,
    /// Log entries at the end (all inputs, dealer reports included).
    pub entries: u64,
}

/// Plays a started 3-2-5 match to the end, each seat choosing with `bot` from its own legal
/// moves only. `each` runs before every move. Fails if the match is not over after
/// `max_moves` actions or if any step fails.
pub fn play(
    sim: &mut Sim,
    bot: &mut ThreeTwoFiveBot,
    max_moves: usize,
    mut each: impl FnMut(&Sim) -> Result<(), SimError>,
) -> Result<ThreeTwoFiveSummary, SimError> {
    let (mut moves, mut due, mut pulled) = (0, 0, 0);
    let cards = |v: &ThreeTwoFiveView| v.pulls.iter().map(|p| usize::from(p.cards)).sum::<usize>();
    let mut last = view(sim, sim.sequencer())?;
    due += cards(&last);
    loop {
        if let Phase::Ended { .. } = sim.replica()?.room().phase() {
            break;
        }
        if moves == max_moves {
            return Err(SimError::Stuck(moves));
        }
        each(sim)?;
        let seat = last.turn.ok_or(SimError::Decode("no seat may act"))?;
        let action = bot
            .choose(&view(sim, seat)?, &legal_actions(sim, seat)?)
            .ok_or(SimError::Decode("legal actions"))?;
        act(sim, seat, &action)?;
        moves += 1;
        pulled += usize::from(matches!(action, ThreeTwoFiveAction::Pull(_)));
        let now = view(sim, sim.sequencer())?;
        if now.score != last.score {
            due += cards(&now);
        }
        last = now;
    }
    let result = last.result.ok_or(SimError::Decode("3-2-5 result"))?;
    if result.tricks.values().sum::<u8>() != TRICKS || !result.bad_returns.is_empty() {
        return Err(SimError::Decode("3-2-5 tricks"));
    }
    Ok(ThreeTwoFiveSummary {
        score: result.after,
        moves,
        due,
        pulled,
        entries: sim.replica()?.log().len(),
    })
}
