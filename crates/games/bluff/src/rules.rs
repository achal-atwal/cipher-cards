//! The Bluff rules ([`Bluff`]), its options, actions, state and per-seat view.

use std::collections::{BTreeMap, BTreeSet};

use cipher_cards_core::{
    Card, CoinBalances, DealStep, DeckSpec, Effect, GameId, GameMeta, GameRules, PrivateHand, Rank,
    Revealed, RuleError, RuleSource, RulesPlugin, Seat, SeatSet, ShuffleRounds, SlotId, Transfer,
};
use serde::{Deserialize, Serialize};

/// Host options (requirements §4: deck count).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluffOptions {
    /// Number of 52-card packs shuffled together: 1 (52 cards) or 2 (104 cards).
    pub decks: u8,
}

impl Default for BluffOptions {
    fn default() -> Self {
        BluffOptions { decks: 1 }
    }
}

impl BluffOptions {
    /// Postcard encoding, as passed to [`GamePlugin::create`](cipher_cards_core::GamePlugin::create).
    pub fn to_bytes(&self) -> Result<Vec<u8>, RuleError> {
        postcard::to_allocvec(self).map_err(|_| RuleError::Encode("options"))
    }

    /// The deck these options select.
    pub fn deck(&self) -> Result<DeckSpec, RuleError> {
        match self.decks {
            1 => Ok(DeckSpec::SINGLE),
            2 => Ok(DeckSpec::DOUBLE),
            n => Err(RuleError::InvalidOptions(format!(
                "decks must be 1 or 2, got {n}"
            ))),
        }
    }
}

/// A Bluff move.
///
/// A play holds between one and "cards per rank in the deck" slots (4 with one pack, 8 with
/// two), all held by the player. [`GameRules::legal_actions`] lists only single-card
/// `Lead`/`Play` moves (listing every subset would be huge); a multi-card play is legal
/// exactly when each of its cards is legal on its own, the slots are distinct and the count
/// is within the limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BluffAction {
    /// Start a round: claim `rank` and play `slots` face down.
    Lead {
        /// Claimed rank for the whole round.
        rank: Rank,
        /// Cards played; they need not be of that rank.
        slots: Vec<SlotId>,
    },
    /// Follow: play `slots` face down, claiming the round's rank.
    Play {
        /// Cards played.
        slots: Vec<SlotId>,
    },
    /// Do not play; a seat that passed may not play again this round.
    Pass,
    /// Challenge the previous play: its cards are revealed and the loser takes the pile, the
    /// rest of it face down.
    Challenge,
}

impl BluffAction {
    /// Postcard encoding, as passed to [`GameInstance::apply`](cipher_cards_core::GameInstance::apply).
    pub fn to_bytes(&self) -> Result<Vec<u8>, RuleError> {
        postcard::to_allocvec(self).map_err(|_| RuleError::Encode("action"))
    }
}

/// How the last challenge went (public).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeOutcome {
    /// Seat that challenged.
    pub challenger: Seat,
    /// Seat whose play was challenged.
    pub challenged: Seat,
    /// Rank the round claimed.
    pub claim: Rank,
    /// The challenged play's cards.
    pub shown: BTreeMap<SlotId, Card>,
    /// Whether every shown card was of the claimed rank (then the challenger took the pile).
    pub truthful: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Play {
    seat: Seat,
    slots: Vec<SlotId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    /// This seat starts a round.
    Lead(Seat),
    /// This seat plays, passes or challenges.
    Turn(Seat),
    /// Waiting for the challenged play to be revealed; the seat challenged.
    Challenge(Seat),
    Over {
        winner: Seat,
    },
}

/// Public Bluff hand state. Which slots each seat holds is public; card values are known
/// only for revealed slots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluffState {
    deck: DeckSpec,
    seats: SeatSet,
    held: BTreeMap<Seat, BTreeSet<SlotId>>,
    known: BTreeMap<SlotId, Card>,
    claim: Option<Rank>,
    pile: Vec<Play>,
    passed: SeatSet,
    discarded: BTreeSet<SlotId>,
    last_challenge: Option<ChallengeOutcome>,
    phase: Phase,
}

/// What one seat sees.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluffView {
    /// The seat's own cards (dealt face down to it, or picked up after a challenge).
    pub hand: BTreeMap<SlotId, Card>,
    /// Cards held by each seat.
    pub hand_sizes: BTreeMap<Seat, u16>,
    /// Cards in each seat's hand that everyone has seen (shown in a challenge, then picked up).
    pub known_held: BTreeMap<Seat, BTreeMap<SlotId, Card>>,
    /// The round's claimed rank, once led.
    pub claim: Option<Rank>,
    /// Plays in the current round, oldest first: who played and how many cards.
    pub pile: Vec<(Seat, u16)>,
    /// Cards removed from play unseen (rounds everyone passed).
    pub discarded: u16,
    /// Seats that passed this round.
    pub passed: SeatSet,
    /// Seat to act, if any.
    pub turn: Option<Seat>,
    /// Whether the seat to act starts a new round.
    pub leading: bool,
    /// The previous player played its last card: the seat to act may only challenge or pass
    /// (passing accepts the play and that player wins).
    pub final_play: bool,
    /// The most recent challenge.
    pub last_challenge: Option<ChallengeOutcome>,
    /// Winner once the game is over.
    pub winner: Option<Seat>,
}

/// The Bluff rules (id `bluff`, 2–10 players, no coins, 52 or 104 cards).
#[derive(Clone, Copy, Debug, Default)]
pub struct Bluff;

impl Bluff {
    /// The rules wrapped as a [`GamePlugin`](cipher_cards_core::GamePlugin).
    pub fn plugin() -> RulesPlugin<Bluff> {
        RulesPlugin::new(Bluff)
    }

    /// Published rules this implementation follows (also in `docs/games/bluff.md`).
    pub fn sources() -> Result<Vec<RuleSource>, cipher_cards_core::MetaError> {
        Ok(vec![
            RuleSource::new(
                "pagat.com: I Doubt It (variant \"Bluff\")",
                "https://www.pagat.com/beating/doubt.html",
                "Base rules: the West Bengal \"Bluff\" variant. The lead names any rank and \
                 plays one or more cards; the others claim the same rank or pass, and a seat \
                 that passed may not play again that round; if everyone passes the pile is \
                 discarded unseen and the last player leads; after a challenge the winner of \
                 the challenge leads.",
            )?,
            RuleSource::new(
                "pagat.com: Cheat / I Doubt It",
                "https://www.pagat.com/beating/cheat.html",
                "Challenge outcome (any card not of the called rank makes the play a lie) and \
                 winning only once the last play survives a challenge.",
            )?,
            RuleSource::new(
                "Wikipedia: Cheat (game)",
                "https://en.wikipedia.org/wiki/Cheat_(game)",
                "Two packs (104 cards) as a host option.",
            )?,
        ])
    }
}

impl BluffState {
    fn hand(&self, seat: Seat) -> impl Iterator<Item = SlotId> + '_ {
        self.held.get(&seat).into_iter().flatten().copied()
    }

    fn hand_len(&self, seat: Seat) -> usize {
        self.held.get(&seat).map_or(0, BTreeSet::len)
    }

    /// Most cards in one play: the number of cards of each rank in the deck.
    fn max_play(&self) -> usize {
        usize::from(self.deck.card_count()) / Rank::ALL.len()
    }

    /// The next seat after `after`, in seat order, that has not passed and is not `last` (the
    /// player of the top play); `None` once everyone else has passed.
    fn next_turn(&self, after: Seat, last: Seat) -> Option<Seat> {
        let start = self.seats.next_after(after)?;
        self.seats
            .turn_order_from(start)
            .find(|&s| s != last && !self.passed.contains(s))
    }

    fn last_play(&self) -> Result<&Play, RuleError> {
        self.pile
            .last()
            .ok_or_else(|| RuleError::IllegalAction("no play to answer".into()))
    }

    /// The challenged play's cards not yet public.
    fn unknown_challenged_slots(&self) -> Vec<SlotId> {
        let mut slots: Vec<SlotId> = self
            .pile
            .last()
            .into_iter()
            .flat_map(|p| p.slots.iter().copied())
            .filter(|slot| !self.known.contains_key(slot))
            .collect();
        slots.sort();
        slots
    }

    fn check_slots(&self, seat: Seat, slots: &[SlotId]) -> Result<(), RuleError> {
        let distinct: BTreeSet<SlotId> = slots.iter().copied().collect();
        let held = self.held.get(&seat).ok_or(RuleError::UnknownSeat(seat))?;
        if slots.is_empty() || slots.len() > self.max_play() {
            return Err(RuleError::IllegalAction(format!(
                "play 1 to {} cards",
                self.max_play()
            )));
        }
        if distinct.len() != slots.len() || !distinct.is_subset(held) {
            return Err(RuleError::IllegalAction(
                "play distinct cards from your hand".into(),
            ));
        }
        Ok(())
    }

    fn play(&mut self, seat: Seat, slots: Vec<SlotId>) -> Vec<Effect> {
        if let Some(held) = self.held.get_mut(&seat) {
            for slot in &slots {
                held.remove(slot);
            }
        }
        self.pile.push(Play { seat, slots });
        match self.next_turn(seat, seat) {
            Some(next) => {
                self.phase = Phase::Turn(next);
                Vec::new()
            }
            None if self.hand_len(seat) == 0 => self.win(seat),
            None => {
                self.end_round(seat);
                Vec::new()
            }
        }
    }

    /// Everyone else passed: the pile leaves play unseen and `leader` starts a round.
    fn end_round(&mut self, leader: Seat) {
        self.discarded
            .extend(self.pile.drain(..).flat_map(|p| p.slots));
        self.new_round(leader);
    }

    fn new_round(&mut self, leader: Seat) {
        self.pile.clear();
        self.claim = None;
        self.passed = SeatSet::new();
        self.phase = Phase::Lead(leader);
    }

    fn win(&mut self, winner: Seat) -> Vec<Effect> {
        self.phase = Phase::Over { winner };
        vec![Effect::HandOver { game_over: true }]
    }

    /// Settles a challenge once the challenged play's cards are known. The loser takes the
    /// pile: each card still face down is handed over from the seat that played it.
    fn resolve(&mut self, challenger: Seat) -> Result<Vec<Effect>, RuleError> {
        let last = self.last_play()?.clone();
        let claim = self
            .claim
            .ok_or_else(|| RuleError::IllegalAction("no claim".into()))?;
        let shown = last
            .slots
            .iter()
            .map(|&slot| {
                let card = self.known.get(&slot).ok_or(RuleError::MissingCard(slot))?;
                Ok((slot, *card))
            })
            .collect::<Result<BTreeMap<_, _>, RuleError>>()?;
        let truthful = shown.values().all(|card| card.rank == claim);
        let (loser, leader) = if truthful {
            (challenger, last.seat)
        } else {
            (last.seat, challenger)
        };
        let handover: Vec<Transfer> = self
            .pile
            .iter()
            .filter(|p| p.seat != loser)
            .flat_map(|p| {
                p.slots
                    .iter()
                    .map(move |&slot| Transfer::new(slot, p.seat, loser))
            })
            .filter(|t| !self.known.contains_key(&t.slot))
            .collect();
        let pile: Vec<SlotId> = self.pile.iter().flat_map(|p| p.slots.clone()).collect();
        self.held.entry(loser).or_default().extend(pile);
        self.last_challenge = Some(ChallengeOutcome {
            challenger,
            challenged: last.seat,
            claim,
            shown,
            truthful,
        });
        self.new_round(leader);
        if self.hand_len(leader) == 0 {
            return Ok(self.win(leader));
        }
        if handover.is_empty() {
            Ok(Vec::new())
        } else {
            Ok(vec![Effect::Transfer(handover)])
        }
    }
}

impl GameRules for Bluff {
    type State = BluffState;
    type Action = BluffAction;
    type View = BluffView;
    type Options = BluffOptions;

    fn meta(&self) -> GameMeta {
        let meta = GameId::new("bluff").and_then(|id| {
            // No coins ride on hidden cards, so the 40-round floor is enough by default.
            Ok(GameMeta::new(id, "Bluff", 2, 10, false, DeckSpec::SINGLE)?
                .with_sources(Bluff::sources()?)
                .with_shuffle_rounds(ShuffleRounds::MIN))
        });
        match meta {
            Ok(meta) => meta,
            Err(err) => unreachable!("constant Bluff meta is valid: {err}"),
        }
    }

    fn new_hand(
        &self,
        opts: &BluffOptions,
        seats: &SeatSet,
        _coins: &CoinBalances,
    ) -> Result<BluffState, RuleError> {
        let deck = opts.deck()?;
        let first = seats.first().ok_or(RuleError::HandOver)?;
        let mut held: BTreeMap<Seat, BTreeSet<SlotId>> =
            seats.iter().map(|s| (s, BTreeSet::new())).collect();
        let order: Vec<Seat> = seats.iter().collect();
        for (slot, seat) in deck.slots().zip(order.iter().cycle()) {
            held.entry(*seat).or_default().insert(slot);
        }
        Ok(BluffState {
            deck,
            seats: seats.clone(),
            held,
            known: BTreeMap::new(),
            claim: None,
            pile: Vec::new(),
            passed: SeatSet::new(),
            discarded: BTreeSet::new(),
            last_challenge: None,
            phase: Phase::Lead(first),
        })
    }

    fn deck(&self, s: &BluffState) -> DeckSpec {
        s.deck
    }

    fn deal_plan(&self, s: &BluffState) -> Vec<DealStep> {
        let mut steps: Vec<DealStep> = s
            .held
            .iter()
            .flat_map(|(&seat, slots)| slots.iter().map(move |&slot| DealStep::private(slot, seat)))
            .collect();
        steps.sort_by_key(|step| step.slot);
        steps
    }

    fn legal_actions(&self, s: &BluffState, seat: Seat, _own: &PrivateHand) -> Vec<BluffAction> {
        match s.phase {
            Phase::Lead(lead) if lead == seat => s
                .hand(seat)
                .flat_map(|slot| {
                    Rank::ALL.into_iter().map(move |rank| BluffAction::Lead {
                        rank,
                        slots: vec![slot],
                    })
                })
                .collect(),
            Phase::Turn(turn) if turn == seat => {
                let final_play = s.pile.last().is_some_and(|last| s.hand_len(last.seat) == 0);
                let mut actions: Vec<BluffAction> = if final_play {
                    Vec::new()
                } else {
                    s.hand(seat)
                        .map(|slot| BluffAction::Play { slots: vec![slot] })
                        .collect()
                };
                actions.push(BluffAction::Pass);
                actions.push(BluffAction::Challenge);
                actions
            }
            _ => Vec::new(),
        }
    }

    fn apply(
        &self,
        s: &mut BluffState,
        seat: Seat,
        a: &BluffAction,
    ) -> Result<Vec<Effect>, RuleError> {
        if !s.seats.contains(seat) {
            return Err(RuleError::UnknownSeat(seat));
        }
        let illegal = || RuleError::IllegalAction(format!("{a:?}"));
        match (s.phase, a) {
            (Phase::Over { .. }, _) => Err(RuleError::HandOver),
            (Phase::Challenge(_), _) => Err(RuleError::IllegalAction(
                "waiting for the challenged cards".into(),
            )),
            (Phase::Lead(lead) | Phase::Turn(lead), _) if lead != seat => {
                Err(RuleError::NotYourTurn(seat))
            }
            (Phase::Lead(_), BluffAction::Lead { rank, slots }) => {
                s.check_slots(seat, slots)?;
                s.claim = Some(*rank);
                Ok(s.play(seat, slots.clone()))
            }
            (Phase::Turn(_), BluffAction::Play { slots }) => {
                let last = s.last_play()?.seat;
                if s.hand_len(last) == 0 {
                    return Err(RuleError::IllegalAction(
                        "the previous player went out: challenge or pass".into(),
                    ));
                }
                s.check_slots(seat, slots)?;
                Ok(s.play(seat, slots.clone()))
            }
            (Phase::Turn(_), BluffAction::Pass) => {
                let last = s.last_play()?.seat;
                if s.hand_len(last) == 0 {
                    return Ok(s.win(last));
                }
                s.passed.insert(seat);
                match s.next_turn(seat, last) {
                    Some(next) => s.phase = Phase::Turn(next),
                    None => s.end_round(last),
                }
                Ok(Vec::new())
            }
            (Phase::Turn(_), BluffAction::Challenge) => {
                s.last_play()?;
                s.phase = Phase::Challenge(seat);
                let unknown = s.unknown_challenged_slots();
                if unknown.is_empty() {
                    s.resolve(seat)
                } else {
                    Ok(vec![Effect::Reveal(unknown)])
                }
            }
            _ => Err(illegal()),
        }
    }

    fn on_reveal(&self, s: &mut BluffState, cards: &Revealed) -> Result<Vec<Effect>, RuleError> {
        let Phase::Challenge(challenger) = s.phase else {
            return Err(RuleError::UnexpectedReveal);
        };
        let expected = s.unknown_challenged_slots();
        if let Some(&missing) = expected.iter().find(|&&slot| !cards.contains(slot)) {
            return Err(RuleError::MissingCard(missing));
        }
        if cards.len() != expected.len() {
            return Err(RuleError::UnexpectedReveal);
        }
        s.known.extend(cards.iter());
        s.resolve(challenger)
    }

    fn view(&self, s: &BluffState, seat: Seat, own: &PrivateHand) -> BluffView {
        look(s, Some(seat), own)
    }

    fn public_view(&self, s: &BluffState) -> Option<BluffView> {
        Some(look(s, None, &PrivateHand::new()))
    }
}

/// What `seat` sees with its private cards `own`, or, for `None`, what an observer without
/// a seat sees: the same public state with no hand.
fn look(s: &BluffState, seat: Option<Seat>, own: &PrivateHand) -> BluffView {
    let size = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    let (turn, leading) = match s.phase {
        Phase::Lead(l) => (Some(l), true),
        Phase::Turn(t) => (Some(t), false),
        Phase::Challenge(_) | Phase::Over { .. } => (None, false),
    };
    BluffView {
        hand: seat
            .into_iter()
            .flat_map(|seat| s.hand(seat))
            .filter_map(|slot| {
                own.get(slot)
                    .or_else(|| s.known.get(&slot).copied())
                    .map(|card| (slot, card))
            })
            .collect(),
        hand_sizes: s.held.iter().map(|(&st, h)| (st, size(h.len()))).collect(),
        known_held: s
            .held
            .iter()
            .map(|(&st, h)| {
                let known = h
                    .iter()
                    .filter_map(|slot| s.known.get(slot).map(|&c| (*slot, c)))
                    .collect();
                (st, known)
            })
            .collect(),
        claim: s.claim,
        pile: s
            .pile
            .iter()
            .map(|p| (p.seat, size(p.slots.len())))
            .collect(),
        discarded: size(s.discarded.len()),
        passed: s.passed.clone(),
        turn,
        leading,
        final_play: matches!(s.phase, Phase::Turn(_))
            && s.pile.last().is_some_and(|p| s.hand_len(p.seat) == 0),
        last_challenge: s.last_challenge.clone(),
        winner: match s.phase {
            Phase::Over { winner } => Some(winner),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cipher_cards_core::{DealTarget, GamePlugin, Suit};

    /// Unshuffled deck: slot `i` holds the canonical card `i` (slot 0 = 2♣, slot 12 = A♣).
    fn card(slot: SlotId) -> Card {
        DeckSpec::DOUBLE.card_at(slot).unwrap()
    }

    fn reveal(slots: &[SlotId]) -> Revealed {
        slots.iter().map(|&s| (s, card(s))).collect()
    }

    fn own(s: &BluffState, seat: Seat) -> PrivateHand {
        s.hand(seat).map(|slot| (slot, card(slot))).collect()
    }

    fn hand(seats: u8, decks: u8) -> BluffState {
        Bluff
            .new_hand(
                &BluffOptions { decks },
                &SeatSet::first_n(seats),
                &CoinBalances::default(),
            )
            .unwrap()
    }

    fn lead(rank: Rank, slots: &[u16]) -> BluffAction {
        BluffAction::Lead {
            rank,
            slots: slots.iter().map(|&s| SlotId(s)).collect(),
        }
    }

    fn play(slots: &[u16]) -> BluffAction {
        BluffAction::Play {
            slots: slots.iter().map(|&s| SlotId(s)).collect(),
        }
    }

    #[test]
    fn meta_and_sources() {
        let meta = Bluff.meta();
        assert_eq!(meta.id().as_str(), "bluff");
        assert_eq!((meta.min_players(), meta.max_players()), (2, 10));
        assert!(!meta.uses_coins());
        assert_eq!(meta.shuffle_rounds(), ShuffleRounds::MIN);
        assert_eq!(meta.sources().len(), 3);
        assert!(meta
            .sources()
            .iter()
            .all(|s| s.url().starts_with("https://") && !s.note().is_empty()));
    }

    #[test]
    fn rules_doc_cites_every_source() {
        let doc = include_str!("../../../../docs/games/bluff.md");
        for source in Bluff.meta().sources() {
            assert!(
                doc.contains(&format!("[{}]({})", source.title(), source.url())),
                "docs/games/bluff.md does not link {}",
                source.url()
            );
        }
    }

    #[test]
    fn options_choose_the_deck() {
        assert_eq!(hand(3, 1).deck, DeckSpec::SINGLE);
        assert_eq!(hand(3, 2).deck, DeckSpec::DOUBLE);
        assert_eq!(hand(3, 2).max_play(), 8);
        assert!(matches!(
            Bluff.new_hand(
                &BluffOptions { decks: 3 },
                &SeatSet::first_n(2),
                &CoinBalances::default()
            ),
            Err(RuleError::InvalidOptions(_))
        ));
    }

    #[test]
    fn whole_deck_is_dealt_round_robin_face_down() {
        let s = hand(3, 1);
        let plan = Bluff.deal_plan(&s);
        assert_eq!(plan.len(), 52);
        for (i, step) in plan.iter().enumerate() {
            assert_eq!(step.slot, SlotId(i as u16));
            assert_eq!(step.to, DealTarget::Seat(Seat((i % 3) as u8)));
        }
        let sizes: Vec<usize> = (0..3).map(|i| s.hand_len(Seat(i))).collect();
        assert_eq!(sizes, [18, 17, 17]);
        assert_eq!(s.phase, Phase::Lead(Seat(0)));
    }

    #[test]
    fn legal_actions_and_turn_checks() {
        let mut s = hand(3, 1);
        let own0 = own(&s, Seat(0));
        let leads = Bluff.legal_actions(&s, Seat(0), &own0);
        assert_eq!(leads.len(), 18 * 13);
        assert!(Bluff
            .legal_actions(&s, Seat(1), &own(&s, Seat(1)))
            .is_empty());
        assert_eq!(
            Bluff.apply(&mut s, Seat(1), &lead(Rank::Two, &[1])),
            Err(RuleError::NotYourTurn(Seat(1)))
        );
        for bad in [
            lead(Rank::Two, &[]),
            lead(Rank::Two, &[0, 3, 6, 9, 12]),
            lead(Rank::Two, &[0, 0]),
            lead(Rank::Two, &[1]),
            BluffAction::Pass,
            play(&[0]),
        ] {
            assert!(matches!(
                Bluff.apply(&mut s, Seat(0), &bad),
                Err(RuleError::IllegalAction(_))
            ));
        }
        Bluff
            .apply(&mut s, Seat(0), &lead(Rank::Two, &[0, 3]))
            .unwrap();
        let follow = Bluff.legal_actions(&s, Seat(1), &own(&s, Seat(1)));
        assert_eq!(follow.len(), 17 + 2);
        assert!(follow.contains(&BluffAction::Challenge));
        assert!(follow.contains(&BluffAction::Pass));
        assert!(matches!(
            Bluff.apply(&mut s, Seat(1), &lead(Rank::Two, &[1])),
            Err(RuleError::IllegalAction(_))
        ));
    }

    #[test]
    fn everyone_passing_discards_the_pile_unseen() {
        let mut s = hand(3, 1);
        Bluff
            .apply(&mut s, Seat(0), &lead(Rank::Two, &[0]))
            .unwrap();
        Bluff.apply(&mut s, Seat(1), &play(&[1])).unwrap();
        Bluff.apply(&mut s, Seat(2), &BluffAction::Pass).unwrap();
        // Seat 0 follows again; seat 1 (the last player) is skipped once others pass.
        Bluff.apply(&mut s, Seat(0), &BluffAction::Pass).unwrap();
        assert_eq!(s.phase, Phase::Lead(Seat(1)));
        assert_eq!(s.discarded, [SlotId(0), SlotId(1)].into_iter().collect());
        assert!(s.known.is_empty() && s.pile.is_empty() && s.claim.is_none());
        // A seat that passed is skipped for the rest of the round.
        Bluff
            .apply(&mut s, Seat(1), &lead(Rank::Five, &[4]))
            .unwrap();
        Bluff.apply(&mut s, Seat(2), &BluffAction::Pass).unwrap();
        Bluff.apply(&mut s, Seat(0), &play(&[3])).unwrap();
        assert_eq!(s.phase, Phase::Turn(Seat(1)));
        Bluff.apply(&mut s, Seat(1), &BluffAction::Pass).unwrap();
        assert_eq!(s.phase, Phase::Lead(Seat(0)));
    }

    #[test]
    fn a_caught_lie_gives_the_liar_the_pile() {
        let mut s = hand(2, 1);
        // Seat 0 leads 2♣ (slot 0) truthfully, seat 1 plays 3♣ (slot 1) claiming twos.
        Bluff
            .apply(&mut s, Seat(0), &lead(Rank::Two, &[0]))
            .unwrap();
        Bluff.apply(&mut s, Seat(1), &play(&[1])).unwrap();
        let effects = Bluff
            .apply(&mut s, Seat(0), &BluffAction::Challenge)
            .unwrap();
        // Only the challenged play is revealed.
        assert_eq!(effects, [Effect::Reveal(vec![SlotId(1)])]);
        // Actions wait for the reveal; a wrong or extra reveal is rejected.
        assert!(Bluff.apply(&mut s, Seat(1), &BluffAction::Pass).is_err());
        let mut copy = s.clone();
        assert_eq!(
            Bluff.on_reveal(&mut copy, &reveal(&[SlotId(0)])),
            Err(RuleError::MissingCard(SlotId(1)))
        );
        assert_eq!(
            Bluff.on_reveal(&mut copy, &reveal(&[SlotId(0), SlotId(1)])),
            Err(RuleError::UnexpectedReveal)
        );
        // The liar takes the rest of the pile face down from the seat that played it.
        assert_eq!(
            Bluff.on_reveal(&mut s, &reveal(&[SlotId(1)])),
            Ok(vec![Effect::Transfer(vec![Transfer::new(
                SlotId(0),
                Seat(0),
                Seat(1)
            )])])
        );
        let outcome = s.last_challenge.clone().unwrap();
        assert!(!outcome.truthful);
        assert_eq!((outcome.challenger, outcome.challenged), (Seat(0), Seat(1)));
        assert_eq!(outcome.shown.keys().collect::<Vec<_>>(), [&SlotId(1)]);
        assert_eq!(s.hand_len(Seat(1)), 27);
        assert_eq!(s.phase, Phase::Lead(Seat(0)));
        // Only the shown card is public; the handed-over one stays hidden from seat 0 and
        // reaches seat 1 privately (here its `own`).
        assert!(!s.known.contains_key(&SlotId(0)));
        let v = Bluff.view(&s, Seat(1), &own(&s, Seat(1)));
        assert_eq!(v.hand.len(), 27);
        assert_eq!(
            v.known_held[&Seat(1)].keys().collect::<Vec<_>>(),
            [&SlotId(1)]
        );
        assert_eq!(v.hand_sizes[&Seat(0)], 25);
        // Seat 0's view does not show seat 1's private cards.
        let v0 = Bluff.view(&s, Seat(0), &own(&s, Seat(0)));
        assert_eq!(v0.hand.len(), 25);
        assert!(v0.hand.keys().all(|slot| slot.index() % 2 == 0));
    }

    #[test]
    fn observers_see_every_seats_public_state_and_no_hand() {
        let mut s = hand(3, 1);
        // Seat 0 leads 2♣ as a two; seat 1 calls it, so the card is public and picked up.
        Bluff
            .apply(&mut s, Seat(0), &lead(Rank::Two, &[0]))
            .unwrap();
        Bluff
            .apply(&mut s, Seat(1), &BluffAction::Challenge)
            .unwrap();
        Bluff.on_reveal(&mut s, &reveal(&[SlotId(0)])).unwrap();
        Bluff
            .apply(&mut s, Seat(0), &lead(Rank::Three, &[3]))
            .unwrap();
        let public = Bluff.public_view(&s).unwrap();
        assert!(public.hand.is_empty());
        assert_eq!(public.known_held[&Seat(1)].len(), 1);
        assert!(public.last_challenge.is_some());
        // Exactly each seat's view without its hand: nothing private is added.
        for seat in (0..3).map(Seat) {
            let mut v = Bluff.view(&s, seat, &own(&s, seat));
            assert!(!v.hand.is_empty());
            v.hand.clear();
            assert_eq!(v, public);
        }
        let opts = BluffOptions { decks: 1 }.to_bytes().unwrap();
        let mut game = Bluff::plugin().create(&opts).unwrap();
        game.new_hand(&SeatSet::first_n(3), &CoinBalances::default())
            .unwrap();
        let bytes = game.public_view().unwrap().unwrap();
        let decoded: BluffView = postcard::from_bytes(&bytes).unwrap();
        assert!(decoded.hand.is_empty());
        assert_eq!(decoded.hand_sizes.len(), 3);
    }

    #[test]
    fn a_false_challenge_gives_the_challenger_the_pile() {
        let mut s = hand(2, 1);
        // Seat 0 leads 2♣ claiming twos; seat 1 challenges wrongly.
        Bluff
            .apply(&mut s, Seat(0), &lead(Rank::Two, &[0]))
            .unwrap();
        Bluff
            .apply(&mut s, Seat(1), &BluffAction::Challenge)
            .unwrap();
        Bluff.on_reveal(&mut s, &reveal(&[SlotId(0)])).unwrap();
        assert!(s.last_challenge.as_ref().unwrap().truthful);
        assert_eq!(s.hand_len(Seat(1)), 27);
        assert_eq!(s.phase, Phase::Lead(Seat(0)));
        // Seat 1 later plays the now-public 2♣ claiming kings and seat 0 challenges: nothing
        // needs revealing, and the lie hands seat 0's hidden lead card to seat 1.
        Bluff
            .apply(&mut s, Seat(0), &lead(Rank::King, &[2]))
            .unwrap();
        Bluff.apply(&mut s, Seat(1), &play(&[0])).unwrap();
        let mut copy = s.clone();
        assert_eq!(
            Bluff.apply(&mut copy, Seat(0), &BluffAction::Challenge),
            Ok(vec![Effect::Transfer(vec![Transfer::new(
                SlotId(2),
                Seat(0),
                Seat(1)
            )])])
        );
        assert_eq!(card(SlotId(2)), Card::new(Rank::Four, Suit::Clubs));
        assert!(!copy.known.contains_key(&SlotId(2)));
        // A pile of only the loser's own cards needs no hand-over.
        Bluff.apply(&mut s, Seat(0), &BluffAction::Pass).unwrap();
        Bluff
            .apply(&mut s, Seat(1), &lead(Rank::Two, &[1]))
            .unwrap();
        assert_eq!(
            Bluff.apply(&mut s, Seat(0), &BluffAction::Challenge),
            Ok(vec![Effect::Reveal(vec![SlotId(1)])])
        );
        assert_eq!(Bluff.on_reveal(&mut s, &reveal(&[SlotId(1)])), Ok(vec![]));
        assert_eq!(s.last_challenge.as_ref().map(|c| c.truthful), Some(false));
    }

    #[test]
    fn going_out_wins_once_the_last_play_stands() {
        let mut s = hand(3, 1);
        s.held.insert(Seat(0), [SlotId(0)].into_iter().collect());
        Bluff
            .apply(&mut s, Seat(0), &lead(Rank::Two, &[0]))
            .unwrap();
        let own1 = own(&s, Seat(1));
        assert_eq!(
            Bluff.legal_actions(&s, Seat(1), &own1),
            [BluffAction::Pass, BluffAction::Challenge]
        );
        assert!(Bluff.view(&s, Seat(1), &own1).final_play);
        assert!(Bluff.apply(&mut s.clone(), Seat(1), &play(&[1])).is_err());
        // Passing accepts the play.
        let mut accepted = s.clone();
        assert_eq!(
            Bluff.apply(&mut accepted, Seat(1), &BluffAction::Pass),
            Ok(vec![Effect::HandOver { game_over: true }])
        );
        assert_eq!(accepted.phase, Phase::Over { winner: Seat(0) });
        assert_eq!(
            Bluff.apply(&mut accepted, Seat(2), &BluffAction::Pass),
            Err(RuleError::HandOver)
        );
        // A failed challenge also lets the play stand.
        Bluff
            .apply(&mut s, Seat(1), &BluffAction::Challenge)
            .unwrap();
        assert_eq!(
            Bluff.on_reveal(&mut s, &reveal(&[SlotId(0)])),
            Ok(vec![Effect::HandOver { game_over: true }])
        );
        assert_eq!(
            Bluff.view(&s, Seat(2), &PrivateHand::new()).winner,
            Some(Seat(0))
        );

        // A caught last play does not win: the liar picks up and play goes on.
        let mut s = hand(3, 1);
        s.held.insert(Seat(0), [SlotId(3)].into_iter().collect());
        Bluff
            .apply(&mut s, Seat(0), &lead(Rank::Two, &[3]))
            .unwrap();
        Bluff
            .apply(&mut s, Seat(1), &BluffAction::Challenge)
            .unwrap();
        assert_eq!(Bluff.on_reveal(&mut s, &reveal(&[SlotId(3)])), Ok(vec![]));
        assert_eq!(s.hand_len(Seat(0)), 1);
        assert_eq!(s.phase, Phase::Lead(Seat(1)));
    }

    #[test]
    fn plugin_round_trip_and_deterministic_state() {
        let plugin = Bluff::plugin();
        let opts = BluffOptions { decks: 2 }.to_bytes().unwrap();
        let run = || {
            let mut game = plugin.create(&opts).unwrap();
            game.new_hand(&SeatSet::first_n(4), &CoinBalances::default())
                .unwrap();
            assert_eq!(game.deck().unwrap(), DeckSpec::DOUBLE);
            game.apply(Seat(0), &lead(Rank::Ace, &[0, 4, 8]).to_bytes().unwrap())
                .unwrap();
            game.apply(Seat(1), &BluffAction::Challenge.to_bytes().unwrap())
                .unwrap();
            game.on_reveal(&reveal(&[SlotId(0), SlotId(4), SlotId(8)]))
                .unwrap();
            game.state().unwrap()
        };
        assert_eq!(run(), run());
    }
}
